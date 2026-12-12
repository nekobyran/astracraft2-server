//! Room-owned 3604020 bombardment candidate.
//!
//! The client `component_skill_bombardment` sends `predict_pos` and
//! `predict_time`. Its `para_curve.tick_each` builds them from the equipped
//! block, gravity, and the tank's inherited velocity, sampling every 0.1 s.
//! `share_func.MathEncoder` serializes the position as a tagged JSON vector.
//! The static emitter supplies gravity 600, radius 1, effect time 1.7 s and
//! life 15 s. Its force and the skill's muzzle velocity are both zero.
//!
//! Private reconstruction choices are to interpret prediction time as seconds,
//! use the room's latest pose and velocity with the block grid anchor, allow
//! 30 scene units and 0.25 s for prediction/pose differences, and treat the
//! effect window as beginning 1.7 s after launch. An earlier contact remains
//! immobile until that boundary. The drag field's runtime meaning is not
//! recovered, so no drag or forward launch velocity is invented. The client
//! range check uses its known `TANK_LEN_SCALE=10` conversion.
//!
//! The damage and overlap rows contain no HP amount or area radius, and no
//! shield-damage value is established. This module produces no HP or shield
//! settlement. Static and builder geometry and live vehicle boxes use the
//! existing Parry 0.31.1 shape casts, Apache-2.0:
//! <https://github.com/dimforge/parry/blob/v0.31.1/src/query/shape_cast/shape_cast.rs>.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use parry3d_f64::math::{Pose, Rotation, Vector};
use parry3d_f64::query::{Ray, ShapeCastOptions, ShapeCastStatus, cast_shapes};
use parry3d_f64::shape::{Ball, Cuboid, Shape};

use super::{
    ActionRecord, CombatCatalog, CombatRequest, EquippedWeapon, bomb_plane_flight::known_step,
    grid_position_key, raycast, skill_emitter::SkillEmitter,
};
use crate::arena::volley;
use crate::arena::{ArenaMember, ArenaRoom};
use crate::arena_geometry::{ArenaGeometry, RaySample};
use crate::arena_skills::{PlacedKind, PlacedSkills};
use crate::client_gameplay::ClientSnapshot;
use crate::munitions::{SweepTarget, Vec3};
use crate::munitions_scene::TankColliders;
use crate::trial_messages::BlueprintBlock;
use crate::{arena_messages, fields};

const WEAPON: u32 = 3_604_020;
const CLIENT_SCALE: f32 = 10.0;
const PREDICTION_STEP: f32 = 0.1;
const POSITION_TOLERANCE: f32 = 30.0;
const TIME_TOLERANCE: f32 = 0.25;
const FLIGHT_STEP: f64 = 1.0 / 30.0;

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    block_type == WEAPON && weapon_type == WEAPON
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BombardmentError {
    Unsupported,
    MissingPrediction,
    InvalidPrediction,
    InvalidSource,
    MissingEmitterData,
    OutsideScene,
    UnknownBuilder,
    CollisionQuery,
    NonMonotonicTime,
    Encoding,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BombardmentContact {
    Scene,
    Builder(u64),
    Tank(SweepTarget),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BombardmentImpact {
    /// Sphere centre when the contact was first detected.
    pub position: Vec3,
    /// The normal is absent if the scene query did not establish it.
    pub normal: Option<Vec3>,
    pub contact: BombardmentContact,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BombardmentEnd {
    Impact(BombardmentImpact),
    Expired { position: Vec3 },
    OutOfRange { position: Vec3 },
    Cancelled { position: Vec3 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BombardmentEvent {
    Immobilised(BombardmentImpact),
    Ended(BombardmentEnd),
}

pub(crate) struct BombardmentTick {
    pub pose: ClientSnapshot,
    pub finished: bool,
    pub events: Vec<BombardmentEvent>,
}

#[derive(Clone, Copy)]
enum Phase {
    Flying,
    Immobilised(BombardmentImpact),
    Finished,
}

pub(crate) struct BombardmentProjectile {
    pub emitter: SkillEmitter,
    prediction: Vec3,
    gravity: f32,
    radius: f32,
    range: f32,
    effect_time: f64,
    lifetime: f64,
    origin: Vec3,
    age: f64,
    last_tick: Instant,
    phase: Phase,
}

fn vector(value: &serde_json::Value) -> Option<Vec3> {
    let object = value.as_object()?;
    if object.get("custom_json_type")?.as_str()? != "vector" {
        return None;
    }
    let values = object.get("value")?.as_array()?;
    if values.len() != 3 {
        return None;
    }
    let result = [
        values[0].as_f64()? as f32,
        values[1].as_f64()? as f32,
        values[2].as_f64()? as f32,
    ];
    result.iter().all(|axis| axis.is_finite()).then_some(result)
}

fn inherited_velocity(snapshot: ClientSnapshot) -> Option<Vec3> {
    if !snapshot.velocity.iter().all(|value| value.is_finite()) {
        return None;
    }
    let [x, y, z, w] = snapshot.rotation.map(f64::from);
    let length = (x * x + y * y + z * z + w * w).sqrt();
    if !length.is_finite() || length <= f64::from(f32::EPSILON) {
        return None;
    }
    let rotation = Rotation::from_xyzw(x / length, y / length, z / length, w / length);
    let right = rotation * Vector::X;
    let velocity = Vector::new(
        f64::from(snapshot.velocity[0]),
        f64::from(snapshot.velocity[1]),
        f64::from(snapshot.velocity[2]),
    );
    // The recovered [0, 1, 1] scale removes only the tank's right component.
    let inherited = velocity - right * velocity.dot(right);
    Some([inherited.x as f32, inherited.y as f32, inherited.z as f32])
}

fn ballistic(origin: Vec3, velocity: Vec3, gravity: f32, time: f32) -> Vec3 {
    [
        origin[0] + velocity[0] * time,
        origin[1] + velocity[1] * time - 0.5 * gravity * time * time,
        origin[2] + velocity[2] * time,
    ]
}

fn builders(
    room: &ArenaRoom,
    placements: Option<&PlacedSkills>,
) -> BTreeMap<u64, (u8, Vec3, [f32; 4])> {
    let mut blocks = BTreeMap::new();
    if let Some(session) = &room.party_build {
        for block in session.iter() {
            blocks.insert(block.guid, (block.block_type, block.coord, block.rotation));
        }
    }
    if let Some(placements) = placements {
        for item in placements.iter() {
            if let PlacedKind::BuildBlock { block_type } = item.kind {
                blocks.insert(item.guid, (block_type, item.pos, item.rot));
            }
        }
    }
    blocks
}

fn segment(from: Vec3, to: Vec3) -> Option<(Vec3, f32)> {
    let delta: Vec3 = std::array::from_fn(|axis| to[axis] - from[axis]);
    let distance = delta.iter().map(|axis| axis * axis).sum::<f32>().sqrt();
    (distance.is_finite() && distance > f32::EPSILON)
        .then(|| (delta.map(|axis| axis / distance), distance))
}

fn static_contact(
    room: &ArenaRoom,
    geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    from: Vec3,
    to: Vec3,
) -> Result<Option<(f32, Vec3)>, BombardmentError> {
    let Some((direction, distance)) = segment(from, to) else {
        return Ok(None);
    };
    let (allowed, exits) = known_step(geometry.known_bounds(), from, direction, distance)
        .ok_or(BombardmentError::OutsideScene)?;
    let mut best = match geometry.raycast(from, direction, allowed) {
        RaySample::Hit { distance, point } => Some((distance, point)),
        RaySample::Clear => None,
        RaySample::OutsideDomain => return Err(BombardmentError::OutsideScene),
    };
    let ray = Ray::new(
        Vector::new(f64::from(from[0]), f64::from(from[1]), f64::from(from[2])),
        Vector::new(
            f64::from(direction[0]),
            f64::from(direction[1]),
            f64::from(direction[2]),
        ),
    );
    for (_, (kind, pos, rotation)) in builders(room, placements) {
        let (pose, shape) = crate::arena_builder_visibility::builder_shape(
            room.map_scene_id(),
            kind,
            pos,
            rotation,
        )
        .ok_or(BombardmentError::UnknownBuilder)?;
        if let Some(hit) = shape.cast_ray(&pose, &ray, f64::from(allowed), true) {
            let hit = hit as f32;
            if best.is_none_or(|(distance, _)| hit < distance) {
                best = Some((
                    hit,
                    std::array::from_fn(|axis| from[axis] + direction[axis] * hit),
                ));
            }
        }
    }
    if best.is_none() && exits {
        return Err(BombardmentError::OutsideScene);
    }
    Ok(best)
}

fn check_prediction(
    room: &ArenaRoom,
    geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    origin: Vec3,
    velocity: Vec3,
    gravity: f32,
    prediction: Vec3,
    predicted_time: f32,
) -> Result<(), BombardmentError> {
    let limit = predicted_time + TIME_TOLERANCE;
    let mut previous = origin;
    let mut time = 0.0_f32;
    while time < limit {
        let next_time = (time + PREDICTION_STEP).min(limit);
        let next = ballistic(origin, velocity, gravity, next_time);
        if let Some((distance, hit)) = static_contact(room, geometry, placements, previous, next)? {
            let length = segment(previous, next).map_or(0.0, |(_, distance)| distance);
            let contact_time = time + (next_time - time) * (distance / length).clamp(0.0, 1.0);
            let offset = (0..3)
                .map(|axis| (hit[axis] - prediction[axis]).powi(2))
                .sum::<f32>();
            if (contact_time - predicted_time).abs() <= TIME_TOLERANCE
                && offset <= POSITION_TOLERANCE * POSITION_TOLERANCE
            {
                return Ok(());
            }
            return Err(BombardmentError::InvalidPrediction);
        }
        previous = next;
        time = next_time;
    }
    Err(BombardmentError::InvalidPrediction)
}

/// Prepare before consuming the normal 3041 cooldown. The caller commits the
/// returned projectile and its frames only after the shared skill accepts it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare(
    catalog: &CombatCatalog,
    room: &ArenaRoom,
    member: &ArenaMember,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    request: &CombatRequest,
    geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    now: Instant,
) -> Result<(BombardmentProjectile, [Vec<u8>; 2]), BombardmentError> {
    if !manages(block.block_type, weapon.weapon_type_id)
        || weapon.config.skill_type.as_deref() != Some("skill_bombardment")
        || weapon.block_guid != block.id
        || weapon.config.muzzle_velocity != Some(0.0)
    {
        return Err(BombardmentError::Unsupported);
    }
    let CombatRequest::Skill {
        tank_guid,
        block_guid,
        extra_kwargs,
    } = request
    else {
        return Err(BombardmentError::Unsupported);
    };
    let owner = member.player.id.get() as u64;
    if *tank_guid != owner || *block_guid != block.id || owner == 0 {
        return Err(BombardmentError::InvalidSource);
    }
    let prediction = extra_kwargs
        .get("predict_pos")
        .and_then(vector)
        .ok_or(BombardmentError::MissingPrediction)?;
    let predicted_time = extra_kwargs
        .get("predict_time")
        .and_then(serde_json::Value::as_f64)
        .map(|value| value as f32)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or(BombardmentError::MissingPrediction)?;
    let action = catalog
        .actions
        .get("emit_3604020")
        .ok_or(BombardmentError::MissingEmitterData)?;
    if action.get("template").and_then(serde_json::Value::as_str) != Some("emit")
        || action
            .get("client_perform")
            .and_then(serde_json::Value::as_u64)
            != Some(0)
        || action.get("force").and_then(serde_json::Value::as_f64) != Some(0.0)
        || action
            .get("geom")
            .and_then(|v| v.get("type"))
            .and_then(serde_json::Value::as_u64)
            != Some(0)
    {
        return Err(BombardmentError::MissingEmitterData);
    }
    let positive = |key: &str| {
        action
            .get(key)
            .and_then(serde_json::Value::as_f64)
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    let gravity = positive("custom_gravity").ok_or(BombardmentError::MissingEmitterData)?;
    let lifetime = positive("lasting_time").ok_or(BombardmentError::MissingEmitterData)?;
    let effect_time = positive("effect_time").ok_or(BombardmentError::MissingEmitterData)?;
    let radius = action
        .get("geom")
        .and_then(|v| v.get("size"))
        .and_then(serde_json::Value::as_array)
        .and_then(|v| v.first())
        .and_then(serde_json::Value::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or(BombardmentError::MissingEmitterData)?;
    let range = weapon
        .config
        .max_distance
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v * CLIENT_SCALE)
        .ok_or(BombardmentError::MissingEmitterData)?;
    if predicted_time > lifetime || effect_time > lifetime {
        return Err(BombardmentError::InvalidPrediction);
    }
    let grid = <[i16; 3]>::try_from(block.position.as_slice())
        .map_err(|_| BombardmentError::InvalidSource)?;
    let origin = volley::block_world_position(member.snapshot, grid_position_key(grid));
    let velocity = inherited_velocity(member.snapshot).ok_or(BombardmentError::InvalidSource)?;
    let dx = prediction[0] - origin[0];
    let dz = prediction[2] - origin[2];
    if !origin.iter().all(|v| v.is_finite())
        || !range.is_finite()
        || dx * dx + dz * dz > range * range
    {
        return Err(BombardmentError::InvalidPrediction);
    }
    check_prediction(
        room,
        geometry,
        placements,
        origin,
        velocity,
        gravity,
        prediction,
        predicted_time,
    )?;
    let guid = crate::world::next_entity_guid();
    let skin = crate::arena_skills::block_skin_type(&member.plan, block.id);
    let direction = [0.0, -1.0, 0.0];
    let pose = ClientSnapshot {
        frame_cnt: member.snapshot.frame_cnt,
        pos: origin,
        rotation: volley::player_emitter_rotation(direction),
        velocity,
        angular_velocity: [0.0; 3],
        grounded: 0,
        in_contact: 0,
    };
    let extra = volley::player_emitter_extra(
        extra_kwargs
            .get("button_aggregate")
            .and_then(serde_json::Value::as_bool),
    );
    let create = arena_messages::create_emitter(&arena_messages::EmitterCreate {
        guid,
        owner_id: owner,
        weapon_id: block.id,
        weapon_type: weapon.weapon_type_id,
        skin_type: skin,
        action_type_id: b"emit_3604020",
        combat_type: -1,
        pos: origin,
        rot: pose.rotation,
        extra_args: &extra,
    })
    .map_err(|_| BombardmentError::Encoding)?;
    let emitter = SkillEmitter {
        guid,
        owner,
        block: block.id,
        weapon_type: weapon.weapon_type_id,
        skin,
        direction,
        pose,
    };
    Ok((
        BombardmentProjectile {
            emitter,
            prediction,
            gravity,
            radius,
            range,
            effect_time: f64::from(effect_time),
            lifetime: f64::from(lifetime),
            origin,
            age: 0.0,
            last_tick: now,
            phase: Phase::Flying,
        },
        [create, arena_messages::physics_full(guid, &pose)],
    ))
}

fn cast_ball(
    shape: &dyn Shape,
    shape_pose: &Pose,
    origin: Vec3,
    direction: Vec3,
    distance: f32,
    radius: f32,
) -> Result<Option<(f32, Option<Vec3>)>, BombardmentError> {
    let origin = origin.map(f64::from);
    let direction = direction.map(f64::from);
    let hit = cast_shapes(
        shape_pose,
        Vector::ZERO,
        shape,
        &Pose::translation(origin[0], origin[1], origin[2]),
        Vector::new(direction[0], direction[1], direction[2]),
        &Ball::new(f64::from(radius)),
        ShapeCastOptions {
            max_time_of_impact: f64::from(distance),
            stop_at_penetration: true,
            compute_impact_geometry_on_penetration: true,
            ..ShapeCastOptions::default()
        },
    )
    .map_err(|_| BombardmentError::CollisionQuery)?;
    let Some(hit) = hit else {
        return Ok(None);
    };
    if matches!(
        hit.status,
        ShapeCastStatus::Failed | ShapeCastStatus::OutOfIterations
    ) || !hit.time_of_impact.is_finite()
    {
        return Err(BombardmentError::CollisionQuery);
    }
    let normal = shape_pose.rotation * hit.normal1;
    let normal = crate::arena_geometry::checked_ray_normal([
        normal.x as f32,
        normal.y as f32,
        normal.z as f32,
    ]);
    Ok(Some((hit.time_of_impact as f32, normal)))
}

#[allow(clippy::too_many_arguments)]
fn sweep_ball(
    room: &ArenaRoom,
    geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    tanks: &[TankColliders],
    owner: u64,
    from: Vec3,
    to: Vec3,
    radius: f32,
) -> Result<Option<(f32, BombardmentImpact)>, BombardmentError> {
    let Some((direction, distance)) = segment(from, to) else {
        return Ok(None);
    };
    let (allowed, exits) = known_step(geometry.known_bounds(), from, direction, distance)
        .ok_or(BombardmentError::OutsideScene)?;
    let scene_distance = geometry
        .sphere_cast_distance(from, direction, allowed, radius)
        .ok_or(BombardmentError::CollisionQuery)?;
    let mut best = if scene_distance < allowed {
        let (_, normal) = geometry.raycast_with_normal(from, direction, allowed + radius);
        Some((scene_distance, BombardmentContact::Scene, normal))
    } else {
        None
    };
    for (guid, (kind, pos, rotation)) in builders(room, placements) {
        let (pose, shape) = crate::arena_builder_visibility::builder_shape(
            room.map_scene_id(),
            kind,
            pos,
            rotation,
        )
        .ok_or(BombardmentError::UnknownBuilder)?;
        if let Some((at, normal)) = cast_ball(shape, &pose, from, direction, allowed, radius)?
            && best.as_ref().is_none_or(|(old, _, _)| at < *old)
        {
            best = Some((at, BombardmentContact::Builder(guid), normal));
        }
    }
    for tank in tanks.iter().filter(|tank| tank.player != owner) {
        let [x, y, z, w] = tank.rotation.map(f64::from);
        let length = (x * x + y * y + z * z + w * w).sqrt();
        if !length.is_finite() {
            return Err(BombardmentError::CollisionQuery);
        }
        let rotation = if length <= f64::from(f32::EPSILON) {
            Rotation::IDENTITY
        } else {
            Rotation::from_xyzw(x / length, y / length, z / length, w / length)
        };
        for block in &tank.blocks {
            let [x, y, z] = block.center.map(f64::from);
            let [hx, hy, hz] = block.half_extents.map(f64::from);
            let pose = Pose::from_parts(Vector::new(x, y, z), rotation);
            let shape = Cuboid::new(Vector::new(hx, hy, hz));
            if let Some((at, normal)) = cast_ball(&shape, &pose, from, direction, allowed, radius)?
                && best.as_ref().is_none_or(|(old, _, _)| at < *old)
            {
                best = Some((
                    at,
                    BombardmentContact::Tank(SweepTarget {
                        player: tank.player,
                        team: tank.team,
                        block: block.block,
                    }),
                    normal,
                ));
            }
        }
    }
    if let Some((at, contact, normal)) = best {
        return Ok(Some((
            at / distance,
            BombardmentImpact {
                position: std::array::from_fn(|axis| from[axis] + direction[axis] * at),
                normal,
                contact,
            },
        )));
    }
    if exits {
        return Err(BombardmentError::OutsideScene);
    }
    Ok(None)
}

impl BombardmentProjectile {
    /// Advance the one admitted emitter with the current room collider
    /// snapshot. On a query error the caller removes it with `cancel()`.
    pub(crate) fn advance(
        &mut self,
        room: &ArenaRoom,
        geometry: &ArenaGeometry,
        placements: Option<&PlacedSkills>,
        tanks: &[TankColliders],
        now: Instant,
    ) -> Result<BombardmentTick, BombardmentError> {
        let elapsed = now
            .checked_duration_since(self.last_tick)
            .ok_or(BombardmentError::NonMonotonicTime)?;
        self.last_tick = now;
        let mut remaining = elapsed
            .as_secs_f64()
            .min((self.lifetime - self.age).max(0.0));
        let mut events = Vec::new();
        while remaining > 1e-9 && !matches!(self.phase, Phase::Finished) {
            match self.phase {
                Phase::Flying => {
                    let step = remaining.min(FLIGHT_STEP);
                    let from = self.emitter.pose.pos;
                    let velocity = self.emitter.pose.velocity;
                    let to = ballistic(from, velocity, self.gravity, step as f32);
                    if let Some((fraction, impact)) = sweep_ball(
                        room,
                        geometry,
                        placements,
                        tanks,
                        self.emitter.owner,
                        from,
                        to,
                        self.radius,
                    )? {
                        let used = step * f64::from(fraction.clamp(0.0, 1.0));
                        self.age += used;
                        remaining -= used;
                        self.emitter.pose.pos = impact.position;
                        self.emitter.pose.velocity = [0.0; 3];
                        if self.age + 1e-6 < self.effect_time {
                            self.phase = Phase::Immobilised(impact);
                            events.push(BombardmentEvent::Immobilised(impact));
                        } else {
                            self.phase = Phase::Finished;
                            events.push(BombardmentEvent::Ended(BombardmentEnd::Impact(impact)));
                        }
                        continue;
                    }
                    self.emitter.pose.pos = to;
                    self.emitter.pose.velocity[1] -= self.gravity * step as f32;
                    self.age += step;
                    remaining -= step;
                    let dx = to[0] - self.origin[0];
                    let dz = to[2] - self.origin[2];
                    if dx * dx + dz * dz > self.range * self.range {
                        self.phase = Phase::Finished;
                        events.push(BombardmentEvent::Ended(BombardmentEnd::OutOfRange {
                            position: to,
                        }));
                    }
                }
                Phase::Immobilised(impact) => {
                    let used = remaining.min((self.effect_time - self.age).max(0.0));
                    self.age += used;
                    remaining -= used;
                    if self.age + 1e-6 >= self.effect_time {
                        self.phase = Phase::Finished;
                        events.push(BombardmentEvent::Ended(BombardmentEnd::Impact(impact)));
                    }
                }
                Phase::Finished => break,
            }
        }
        if self.age + 1e-6 >= self.lifetime && !matches!(self.phase, Phase::Finished) {
            self.phase = Phase::Finished;
            self.emitter.pose.velocity = [0.0; 3];
            events.push(BombardmentEvent::Ended(BombardmentEnd::Expired {
                position: self.emitter.pose.pos,
            }));
        }
        if !events.is_empty() || elapsed > Duration::ZERO {
            self.emitter.pose.frame_cnt = self.emitter.pose.frame_cnt.wrapping_add(1);
        }
        Ok(BombardmentTick {
            pose: self.emitter.pose,
            finished: matches!(self.phase, Phase::Finished),
            events,
        })
    }

    pub(crate) fn cancel(&mut self) -> Option<BombardmentEvent> {
        if matches!(self.phase, Phase::Finished) {
            return None;
        }
        self.phase = Phase::Finished;
        self.emitter.pose.velocity = [0.0; 3];
        Some(BombardmentEvent::Ended(BombardmentEnd::Cancelled {
            position: self.emitter.pose.pos,
        }))
    }

    /// Build the existing 1038 presentation and 510 cleanup for one event.
    /// No overlap, HP, shield damage, or second projectile is inferred.
    pub(crate) fn event_frames(
        &self,
        event: BombardmentEvent,
    ) -> Result<Vec<Vec<u8>>, fields::FieldError> {
        let (position, normal, target, effect, sound, reason) = match event {
            BombardmentEvent::Immobilised(_) => (
                self.prediction,
                Some([0.0, 1.0, 0.0]),
                0,
                Some("sfx_360401002"),
                false,
                None,
            ),
            BombardmentEvent::Ended(BombardmentEnd::Impact(impact)) => {
                let point = impact.normal.map_or(impact.position, |normal| {
                    std::array::from_fn(|axis| impact.position[axis] - normal[axis] * self.radius)
                });
                let target = match impact.contact {
                    BombardmentContact::Scene => 0,
                    BombardmentContact::Builder(guid) => guid,
                    BombardmentContact::Tank(target) => target.player,
                };
                (
                    point,
                    impact.normal,
                    target,
                    Some("sfx_360401003"),
                    true,
                    Some(arena_messages::EmitterDestroyReason::Hit),
                )
            }
            BombardmentEvent::Ended(BombardmentEnd::Expired { position }) => (
                position,
                None,
                0,
                None,
                true,
                Some(arena_messages::EmitterDestroyReason::Removed),
            ),
            BombardmentEvent::Ended(BombardmentEnd::OutOfRange { position })
            | BombardmentEvent::Ended(BombardmentEnd::Cancelled { position }) => (
                position,
                None,
                0,
                None,
                false,
                Some(arena_messages::EmitterDestroyReason::Removed),
            ),
        };
        let point = raycast::vector(position);
        let mut extra = vec![
            ("hit_pos".into(), point.clone()),
            ("predict_pos".into(), raycast::vector(self.prediction)),
            ("skin_type".into(), self.emitter.skin.into()),
            ("weapon_type".into(), self.emitter.weapon_type.into()),
        ];
        let mut data = vec![
            ("pos".into(), point),
            ("skin_type".into(), self.emitter.skin.into()),
        ];
        if let Some(normal) = normal {
            extra.push(("hit_normal".into(), raycast::vector(normal)));
            data.push(("dir".into(), raycast::vector(normal)));
        }
        let mut record = ActionRecord {
            action_type: Vec::new(),
            attacker: self.emitter.owner,
            block_guid: self.emitter.block,
            emit_guid: self.emitter.guid,
            target,
            session: raycast::session(),
            extra_args: raycast::pack(extra),
            data: raycast::pack(data),
        };
        let mut frames = Vec::new();
        if let Some(effect) = effect.filter(|_| normal.is_some()) {
            record.action_type = effect.as_bytes().to_vec();
            frames.push(arena_messages::combat_action(&record)?);
        }
        if sound {
            record.action_type = b"sound_360402002".to_vec();
            frames.push(arena_messages::combat_action(&record)?);
        }
        if let Some(reason) = reason {
            frames.push(arena_messages::delete_emitter(
                self.emitter.guid,
                self.emitter.weapon_type,
                reason,
            ));
        }
        Ok(frames)
    }
}


