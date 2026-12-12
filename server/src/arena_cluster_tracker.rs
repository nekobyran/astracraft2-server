//! Reconstructed 3104020 target-guided emitters.
//!
//! No original launch or hit trace is available. The private rule creates one
//! emitter per admitted target, flies at 100 units/s and turns at PI rad/s.
//! These are not claims about native projectile count, speed or steering.
//! The static lock limit is ten targets, not evidence of ten projectiles.
//!
//! The table gives a sphere of size 5, a 10 s emitter life, a 50,000-unit
//! range, and a 100-unit *detached-block* impulse. Its effect_time is zero
//! but its native boundary semantics are unknown. This implementation chooses
//! the effect-contact branch on a real contact. There is no inferred HP,
//! shield damage, explosion, carrier, split, or vehicle force.
//!
//! Collision uses the project's existing Parry-backed shape casts, as used
//! by the EMP projectile. Parry is Apache-2.0:
//! <https://github.com/dimforge/parry/blob/v0.31.1/src/query/shape_cast/shape_cast.rs>.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use parry3d_f64::math::{Pose, Rotation, Vector};
use parry3d_f64::query::{ShapeCastOptions, ShapeCastStatus, cast_shapes};
use parry3d_f64::shape::{Ball, Cuboid, Shape};

use crate::arena::combat::{
    CombatCatalog, CombatRequest, EquipmentControl,
    bomb_plane_flight::{alive, hostile, known_step},
    skill_emitter::SkillEmitter,
};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_geometry::ArenaGeometry;
use crate::arena_skills::{PlacedKind, PlacedSkills};
use crate::munitions::{
    Bounds, MunitionEngine, MunitionError, MunitionEvent, MunitionId, MunitionKind, MunitionOrigin,
    MunitionSpec, OutOfRange, SceneSweep, SweepHit, SweepTarget, Vec3,
};
use crate::munitions_scene::TankColliders;

pub(crate) const WEAPON_TYPE: u32 = 3_104_020;
pub(crate) const SHOWROOM_TYPE: u32 = 3_104_021;
pub(crate) const VARIANT_SKILL: u32 = 3_104_022;
pub(crate) const TARGET_LIMIT: usize = 10;
pub(crate) const LOCK_RANGE: f32 = 1_000.0;
pub(crate) const MIN_LOCK_TIME: Duration = Duration::from_millis(2_500);
pub(crate) const PROJECTILE_RADIUS: f32 = 5.0;
pub(crate) const PRIVATE_SPEED: f32 = 100.0;
pub(crate) const PRIVATE_TURN_RATE: f32 = std::f32::consts::PI;
pub(crate) const LIFETIME: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClusterKind {
    Normal,
    /// Physical 3104021 in block_shop. Its borrowed action is private policy.
    Showroom,
    /// Skill-only replacement for the real physical block in pk_battle.
    ModeVariant,
    Unsupported,
}

pub(crate) fn classify(block_type: u32, weapon_type: u32) -> ClusterKind {
    match (block_type, weapon_type) {
        (WEAPON_TYPE, WEAPON_TYPE) => ClusterKind::Normal,
        (SHOWROOM_TYPE, SHOWROOM_TYPE) => ClusterKind::Showroom,
        (WEAPON_TYPE, VARIANT_SKILL) => ClusterKind::ModeVariant,
        _ => ClusterKind::Unsupported,
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum ClusterError {
    Unsupported,
    UnsupportedVariant,
    InvalidOwner,
    InvalidBarrel,
    InvalidTargetList,
    InvalidTarget(u64),
    OutOfRange(u64),
    Obstructed(u64),
    SceneUnavailable,
    CollisionQuery,
    InvalidTargetPose,
    Munition(MunitionError),
}

impl From<MunitionError> for ClusterError {
    fn from(value: MunitionError) -> Self {
        Self::Munition(value)
    }
}

pub(crate) fn selected_targets(extra: &serde_json::Value) -> Result<Vec<u64>, ClusterError> {
    let list = extra
        .get("target_list")
        .and_then(serde_json::Value::as_array)
        .filter(|items| !items.is_empty() && items.len() <= TARGET_LIMIT)
        .ok_or(ClusterError::InvalidTargetList)?;
    let mut targets = Vec::with_capacity(list.len());
    for item in list {
        let target = item
            .as_u64()
            .filter(|id| *id != 0)
            .ok_or(ClusterError::InvalidTargetList)?;
        if targets.contains(&target) {
            return Err(ClusterError::InvalidTargetList);
        }
        targets.push(target);
    }
    Ok(targets)
}

fn target_position<F>(
    room: &ArenaRoom,
    owner: u64,
    target: u64,
    now: Instant,
    online: &F,
) -> Option<Vec3>
where
    F: Fn(MemberId) -> bool,
{
    if room.has_spec_perm_at(owner, crate::combat_status::COMBAT_SPEC_LOCK_BAN, now)
        || room.has_spec_perm_at(target, crate::combat_status::COMBAT_SPEC_LOCK_FREE, now)
        || room.has_spec_perm_at(target, crate::combat_status::COMBAT_SPEC_INVISIBLE, now)
    {
        return None;
    }
    hostile_position(room, owner, target, now, online)
}

fn hostile_position<F>(
    room: &ArenaRoom,
    owner: u64,
    target: u64,
    now: Instant,
    online: &F,
) -> Option<Vec3>
where
    F: Fn(MemberId) -> bool,
{
    if target == 0 || owner == target || !alive(room, target) {
        return None;
    }
    let position = if let Some((&ticket, member)) = room
        .members
        .iter()
        .find(|(_, member)| member.player.id.get() as u64 == target)
    {
        if !online(ticket)
            || !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || member.protected_until.is_some_and(|until| now < until)
            || !member.health.values().any(|block| block.hp > 0)
            || !hostile(room, owner, target, false, now)
        {
            return None;
        }
        member.snapshot.pos
    } else {
        let actor = room.bots.actor(target)?;
        if !actor.is_alive()
            || room.bots.is_protected(target)
            || !hostile(room, owner, target, true, now)
        {
            return None;
        }
        actor.snapshot().pos
    };
    position
        .iter()
        .all(|value| value.is_finite())
        .then_some(position)
}

/// Prepared only. The caller publishes and stores these emitters only after
/// the same 3041 succeeds its existing equipment, resource and cadence gate.
pub(crate) struct ClusterLaunch {
    pub(crate) flight: ClusterFlight,
    pub(crate) frames: [Vec<u8>; 2],
}

pub(crate) fn prepare<F>(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    request: &CombatRequest,
    scene: &ClusterScene<'_>,
    now: Instant,
    online: F,
) -> Result<Vec<ClusterLaunch>, ClusterError>
where
    F: Fn(MemberId) -> bool,
{
    let CombatRequest::Skill {
        tank_guid,
        block_guid,
        extra_kwargs,
    } = request
    else {
        return Err(ClusterError::Unsupported);
    };
    let targets = selected_targets(extra_kwargs)?;
    let member = room
        .members
        .get(&ticket)
        .ok_or(ClusterError::InvalidOwner)?;
    let owner = member.player.id.get() as u64;
    if scene.owner != owner
        || owner != *tank_guid
        || !online(ticket)
        || !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || !alive(room, owner)
    {
        return Err(ClusterError::InvalidOwner);
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == *block_guid)
        .ok_or(ClusterError::Unsupported)?;
    let weapon = catalog
        .weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            EquipmentControl::Player,
        )
        .ok_or(ClusterError::Unsupported)?;
    let kind = classify(block.block_type, weapon.weapon_type_id);
    match kind {
        ClusterKind::Normal => {}
        ClusterKind::Showroom if room.match_type() == 402 => {}
        ClusterKind::ModeVariant if matches!(room.match_type(), 1200..=1202) => {}
        ClusterKind::ModeVariant => return Err(ClusterError::UnsupportedVariant),
        ClusterKind::Showroom | ClusterKind::Unsupported => return Err(ClusterError::Unsupported),
    }
    if weapon.config.component() != Some("skill_tracker")
        || !member
            .health
            .values()
            .any(|health| health.block_guid == block.id && health.hp > 0)
    {
        return Err(ClusterError::InvalidOwner);
    }
    let barrel = member
        .barrels
        .get(block_guid)
        .ok_or(ClusterError::InvalidBarrel)?;
    if extra_kwargs.get("select_barrel").is_some_and(|value| {
        value.as_i64() != Some(i64::from(barrel.selected))
    }) {
        return Err(ClusterError::InvalidBarrel);
    }
    // The native cluster row has two barrels and -1 selects no particular
    // index. Preserve the old one-barrel private input, but reject any other
    // count and never let an explicit index disagree with its snapshot.
    let count = barrel.positions.len();
    if !matches!(count, 1 | 2) || barrel.directions.len() != count {
        return Err(ClusterError::InvalidBarrel);
    }
    let indices: Vec<usize> = match barrel.selected {
        -1 => (0..count).collect(),
        index => {
            let index = usize::try_from(index).map_err(|_| ClusterError::InvalidBarrel)?;
            if index >= count {
                return Err(ClusterError::InvalidBarrel);
            }
            vec![index]
        }
    };
    let bounds = scene.bounds().ok_or(ClusterError::SceneUnavailable)?;
    let mut selected_targets = Vec::with_capacity(targets.len());
    for target in targets {
        let to = target_position(room, owner, target, now, &online)
            .ok_or(ClusterError::InvalidTarget(target))?;
        if !bounds.contains(to) {
            return Err(ClusterError::SceneUnavailable);
        }
        let mut valid_pose = false;
        let mut inside_scene = false;
        let mut within_range = false;
        let mut best: Option<(usize, f32)> = None;
        for &index in &indices {
            let Some((position, direction)) = SkillEmitter::barrel_pose(member, block, index) else {
                continue;
            };
            valid_pose = true;
            if !bounds.contains(position) {
                continue;
            }
            inside_scene = true;
            let delta: [f32; 3] = std::array::from_fn(|i| to[i] - position[i]);
            let distance_sq = delta.iter().map(|value| value * value).sum::<f32>();
            if !distance_sq.is_finite() || distance_sq <= 0.0 || distance_sq > LOCK_RANGE.powi(2) {
                continue;
            }
            within_range = true;
            let obstruction = scene.sweep(position, to);
            if let Some(issue) = scene.issue.get() {
                return Err(issue.into());
            }
            if obstruction.is_some_and(|hit| hit.target.is_none_or(|hit| hit.player != target)) {
                continue;
            }
            let distance = distance_sq.sqrt();
            let alignment = (0..3).map(|i| direction[i] * delta[i] / distance).sum::<f32>();
            if best.is_none_or(|(_, score)| alignment > score) {
                best = Some((index, alignment));
            }
        }
        let Some((selected, _)) = best else {
            return Err(if !valid_pose {
                ClusterError::InvalidBarrel
            } else if !inside_scene {
                ClusterError::SceneUnavailable
            } else if !within_range {
                ClusterError::OutOfRange(target)
            } else {
                ClusterError::Obstructed(target)
            });
        };
        selected_targets.push((target, selected));
    }
    let team = u32::from(room.combat_teams.get(&owner).copied().unwrap_or(0));
    let action = if matches!(kind, ClusterKind::Showroom | ClusterKind::ModeVariant) {
        // Neither variant has a recovered emitter action row. This family
        // action is private compatibility, not an original link. Preserve
        // the real weapon identifier in Game1042 and Game510.
        "emit_3104020"
    } else {
        catalog.emitter_action_id_for(&weapon.config).ok_or(ClusterError::Unsupported)?
    };
    let mut launches = Vec::with_capacity(selected_targets.len());
    for (target, selected) in selected_targets {
        let launch = SkillEmitter::prepare_from_barrel(
            catalog, member, block, &weapon, request, (action, PRIVATE_SPEED), selected,
        );
        let (emitter, frames) = launch.ok_or(ClusterError::InvalidBarrel)?;
        launches.push(ClusterLaunch {
            flight: ClusterFlight::new_admitted(emitter, team, target)?,
            frames,
        });
    }
    Ok(launches)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClusterSceneIssue {
    UnknownScene,
    CollisionQuery,
    InvalidTargetPose,
}

impl From<ClusterSceneIssue> for ClusterError {
    fn from(value: ClusterSceneIssue) -> Self {
        match value {
            ClusterSceneIssue::UnknownScene => Self::SceneUnavailable,
            ClusterSceneIssue::CollisionQuery => Self::CollisionQuery,
            ClusterSceneIssue::InvalidTargetPose => Self::InvalidTargetPose,
        }
    }
}

/// First contact against current map, known builder geometry and tank blocks.
/// This shape sweep excludes the launcher's own vehicle.
pub(crate) struct ClusterScene<'a> {
    geometry: &'a ArenaGeometry,
    tanks: &'a [TankColliders],
    owner: u64,
    builders: Vec<(Pose, &'static dyn Shape)>,
    issue: Cell<Option<ClusterSceneIssue>>,
}

impl<'a> ClusterScene<'a> {
    pub(crate) fn new(
        room: &ArenaRoom,
        geometry: &'a ArenaGeometry,
        tanks: &'a [TankColliders],
        owner: u64,
        placements: Option<&PlacedSkills>,
    ) -> Self {
        let mut blocks = BTreeMap::new();
        if let Some(party) = &room.party_build {
            for block in party.iter() {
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
        let builders = blocks
            .into_values()
            .filter_map(|(kind, pos, rot)| {
                crate::arena_builder_visibility::builder_shape(room.map_scene_id(), kind, pos, rot)
            })
            .collect();
        Self {
            geometry,
            tanks,
            owner,
            builders,
            issue: Cell::new(None),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ClusterEnd {
    Contact {
        position: Vec3,
        normal: Vec3,
        target: Option<SweepTarget>,
    },
    Expired {
        position: Vec3,
    },
    OutOfRange {
        position: Vec3,
        reason: OutOfRange,
    },
    Cancelled {
        position: Vec3,
    },
}

pub(crate) struct ClusterTick {
    pub(crate) position: Vec3,
    pub(crate) velocity: Vec3,
    pub(crate) tracking: bool,
    /// Present exactly once. The caller sends Game110 before Game510.
    pub(crate) end: Option<ClusterEnd>,
}

pub(crate) struct ClusterFlight {
    pub(crate) emitter: SkillEmitter,
    pub(crate) selected_target: u64,
    engine: MunitionEngine,
    id: MunitionId,
    position: Vec3,
    velocity: Vec3,
    carry: f64,
    age: f64,
    tracking: bool,
    finished: bool,
}

/// The action list is static-table data selected by a private contact rule.
/// drop_impulse applies only if a separate real damage event detaches a block.
pub(crate) struct ClusterActions {
    pub(crate) attacker: u64,
    pub(crate) block: u64,
    pub(crate) emitter: u64,
    pub(crate) selected_target: u64,
    pub(crate) contact_target: Option<SweepTarget>,
    pub(crate) names: &'static [&'static str],
    pub(crate) drop_impulse: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClusterShield {
    None,
    Ordinary,
    Ultimate,
}

fn cast_ball(
    shape_pose: &Pose,
    shape: &dyn Shape,
    projectile_pose: &Pose,
    velocity: Vector,
    ball: &Ball,
    distance: f32,
) -> Result<Option<f32>, ClusterSceneIssue> {
    match cast_shapes(
        shape_pose,
        Vector::ZERO,
        shape,
        projectile_pose,
        velocity,
        ball,
        ShapeCastOptions {
            max_time_of_impact: f64::from(distance),
            stop_at_penetration: true,
            ..ShapeCastOptions::default()
        },
    ) {
        Ok(Some(hit))
            if matches!(
                hit.status,
                ShapeCastStatus::Failed | ShapeCastStatus::OutOfIterations
            ) =>
        {
            Err(ClusterSceneIssue::CollisionQuery)
        }
        Ok(Some(hit)) if hit.time_of_impact.is_finite() && hit.time_of_impact >= 0.0 => {
            Ok(Some(hit.time_of_impact as f32))
        }
        Ok(None) => Ok(None),
        _ => Err(ClusterSceneIssue::CollisionQuery),
    }
}

impl SceneSweep for ClusterScene<'_> {
    fn bounds(&self) -> Option<Bounds> {
        let bounds = self.geometry.known_bounds();
        Some(Bounds {
            min: bounds.min,
            max: bounds.max,
        })
    }

    fn sweep(&self, from: Vec3, to: Vec3) -> Option<SweepHit> {
        if self.issue.get().is_some() {
            return None;
        }
        let delta: Vec3 = std::array::from_fn(|i| to[i] - from[i]);
        let distance = delta.iter().map(|v| v * v).sum::<f32>().sqrt();
        if !distance.is_finite() {
            self.issue.set(Some(ClusterSceneIssue::CollisionQuery));
            return None;
        }
        if distance <= f32::EPSILON {
            return None;
        }
        let direction = delta.map(|v| v / distance);
        let Some((allowed, _)) =
            known_step(self.geometry.known_bounds(), from, direction, distance)
        else {
            self.issue.set(Some(ClusterSceneIssue::UnknownScene));
            return None;
        };
        let Some(world) =
            self.geometry
                .sphere_cast_distance(from, direction, allowed, PROJECTILE_RADIUS)
        else {
            self.issue.set(Some(ClusterSceneIssue::UnknownScene));
            return None;
        };
        let mut best: Option<(f32, Option<SweepTarget>)> =
            (world < allowed).then_some((world, None));
        let projectile =
            Pose::translation(f64::from(from[0]), f64::from(from[1]), f64::from(from[2]));
        let velocity = Vector::new(
            f64::from(direction[0]),
            f64::from(direction[1]),
            f64::from(direction[2]),
        );
        let ball = Ball::new(f64::from(PROJECTILE_RADIUS));
        for (pose, shape) in &self.builders {
            match cast_ball(pose, *shape, &projectile, velocity, &ball, allowed) {
                Ok(Some(at)) if best.as_ref().is_none_or(|(old, _)| at < *old) => {
                    best = Some((at, None))
                }
                Ok(_) => {}
                Err(issue) => {
                    self.issue.set(Some(issue));
                    return None;
                }
            }
        }
        for tank in self.tanks.iter().filter(|tank| tank.player != self.owner) {
            let [x, y, z, w] = tank.rotation.map(f64::from);
            let norm = (x * x + y * y + z * z + w * w).sqrt();
            if !norm.is_finite() {
                self.issue.set(Some(ClusterSceneIssue::InvalidTargetPose));
                return None;
            }
            let rotation = if norm <= f64::from(f32::EPSILON) {
                Rotation::IDENTITY
            } else {
                Rotation::from_xyzw(x / norm, y / norm, z / norm, w / norm)
            };
            for block in &tank.blocks {
                let [x, y, z] = block.center.map(f64::from);
                let [hx, hy, hz] = block.half_extents.map(f64::from);
                let pose = Pose::from_parts(Vector::new(x, y, z), rotation);
                let shape = Cuboid::new(Vector::new(hx, hy, hz));
                match cast_ball(&pose, &shape, &projectile, velocity, &ball, allowed) {
                    Ok(Some(at)) if best.as_ref().is_none_or(|(old, _)| at < *old) => {
                        best = Some((
                            at,
                            Some(SweepTarget {
                                player: tank.player,
                                team: tank.team,
                                block: block.block,
                            }),
                        ));
                    }
                    Ok(_) => {}
                    Err(issue) => {
                        self.issue.set(Some(issue));
                        return None;
                    }
                }
            }
        }
        best.map(|(at, target)| SweepHit {
            distance: at,
            point: std::array::from_fn(|i| from[i] + direction[i] * at),
            // The room geometry supplies distance, not a surface normal.
            normal: direction.map(|v| -v),
            target,
        })
    }
}

fn clip_to_bounds(bounds: Bounds, from: Vec3, to: Vec3) -> Vec3 {
    if bounds.contains(to) {
        return to;
    }
    let mut fraction = 1.0_f32;
    for axis in 0..3 {
        let delta = to[axis] - from[axis];
        if to[axis] < bounds.min[axis] {
            fraction = fraction.min((bounds.min[axis] - from[axis]) / delta);
        } else if to[axis] > bounds.max[axis] {
            fraction = fraction.min((bounds.max[axis] - from[axis]) / delta);
        }
    }
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * fraction.clamp(0.0, 1.0))
}

struct FlightScene<'a> {
    scene: &'a dyn SceneSweep,
    bounds: Bounds,
    target: u64,
    target_position: Option<Vec3>,
}

impl SceneSweep for FlightScene<'_> {
    fn bounds(&self) -> Option<Bounds> {
        Some(self.bounds)
    }
    fn sweep(&self, from: Vec3, to: Vec3) -> Option<SweepHit> {
        self.scene
            .sweep(from, clip_to_bounds(self.bounds, from, to))
    }
    fn target_position(&self, target: u64) -> Option<Vec3> {
        (target == self.target)
            .then_some(self.target_position)
            .flatten()
    }
}

impl ClusterFlight {
    fn new_admitted(emitter: SkillEmitter, team: u32, target: u64) -> Result<Self, ClusterError> {
        let mut engine = MunitionEngine::new(crate::arena::BOT_TICK_SECONDS)?;
        let spec = MunitionSpec {
            kind: MunitionKind::Missile,
            speed: PRIVATE_SPEED,
            turn_rate: PRIVATE_TURN_RATE,
            max_range: 50_000.0,
            friendly_fire: true,
            // Lifetime is clamped separately to avoid a late terminal step.
            ..MunitionSpec::NONE
        };
        let origin = MunitionOrigin {
            owner: emitter.owner,
            team,
            weapon: u64::from(emitter.weapon_type),
            block: emitter.block,
        };
        let (id, _) = engine.fire(
            origin,
            spec,
            emitter.pose.pos,
            emitter.direction,
            Some(target),
        )?;
        let position = emitter.pose.pos;
        let velocity = emitter.direction.map(|v| v * PRIVATE_SPEED);
        Ok(Self {
            emitter,
            selected_target: target,
            engine,
            id,
            position,
            velocity,
            carry: 0.0,
            age: 0.0,
            tracking: true,
            finished: false,
        })
    }

    /// The caller supplies elapsed room time, fresh colliders and current
    /// session eligibility on every tick. A lost lock is not reacquired.
    pub(crate) fn advance<F>(
        &mut self,
        elapsed: Duration,
        room: &ArenaRoom,
        scene: &ClusterScene<'_>,
        now: Instant,
        online: F,
    ) -> Result<ClusterTick, ClusterError>
    where
        F: Fn(MemberId) -> bool,
    {
        let owner = self.emitter.owner;
        if scene.owner != owner {
            return Err(ClusterError::InvalidOwner);
        }
        let target = self.selected_target;
        let tick = self.advance_with(elapsed, scene, || {
            target_position(room, owner, target, now, &online)
        });
        if let Some(issue) = scene.issue.get() {
            self.finished = true;
            return Err(issue.into());
        }
        Ok(tick)
    }

    fn advance_with(
        &mut self,
        elapsed: Duration,
        scene: &dyn SceneSweep,
        get_target: impl Fn() -> Option<Vec3>,
    ) -> ClusterTick {
        let mut end = None;
        self.carry += elapsed.as_secs_f64();
        let step = 1.0 / f64::from(crate::arena::SCENE_PHYSICS_HZ);
        while !self.finished && self.carry + 1e-9 >= step {
            self.carry -= step;
            let Some(bounds) = scene
                .bounds()
                .filter(|bounds| bounds.contains(self.position))
            else {
                end = Some(ClusterEnd::OutOfRange {
                    position: self.position,
                    reason: OutOfRange::OutsideBounds,
                });
                break;
            };
            let target_pos = if self.tracking {
                get_target().filter(|position| {
                    bounds.contains(*position)
                        && scene.sweep(self.position, *position).is_none_or(|hit| {
                            hit.target
                                .is_some_and(|hit| hit.player == self.selected_target)
                        })
                })
            } else {
                None
            };
            if target_pos.is_none() {
                self.tracking = false;
            }
            let query = FlightScene {
                scene,
                bounds,
                target: self.selected_target,
                target_position: target_pos,
            };
            let start = self.position;
            for event in self.engine.step(&query) {
                end = match event {
                    MunitionEvent::Collision {
                        point,
                        normal,
                        target,
                        ..
                    } => {
                        self.position = point;
                        let delta: Vec3 = std::array::from_fn(|i| point[i] - start[i]);
                        let norm = delta.iter().map(|v| v * v).sum::<f32>().sqrt();
                        if norm > f32::EPSILON && norm.is_finite() {
                            self.emitter.direction = delta.map(|v| v / norm);
                        }
                        Some(ClusterEnd::Contact {
                            position: point,
                            normal,
                            target,
                        })
                    }
                    MunitionEvent::OutOfRange { point, reason, .. } => {
                        self.position = clip_to_bounds(bounds, start, point);
                        Some(ClusterEnd::OutOfRange {
                            position: self.position,
                            reason,
                        })
                    }
                    MunitionEvent::Expired { point, .. } => {
                        self.position = point;
                        Some(ClusterEnd::Expired { position: point })
                    }
                    _ => None,
                };
                if end.is_some() {
                    break;
                }
            }
            if end.is_some() {
                break;
            }
            if let Some(snapshot) = self.engine.snapshots().find(|shot| shot.id == self.id) {
                self.position = snapshot.position;
                self.velocity = snapshot.velocity;
                let norm = self.velocity.iter().map(|v| v * v).sum::<f32>().sqrt();
                if norm > f32::EPSILON && norm.is_finite() {
                    self.emitter.direction = self.velocity.map(|v| v / norm);
                }
            }
            self.age += step;
            if self.age + 1e-9 >= LIFETIME.as_secs_f64() {
                end = Some(ClusterEnd::Expired {
                    position: self.position,
                });
                break;
            }
        }
        if end.is_some() {
            self.finished = true;
            self.velocity = [0.0; 3];
        }
        self.emitter.pose.pos = self.position;
        self.emitter.pose.velocity = self.velocity;
        self.emitter.pose.rotation =
            crate::arena::volley::player_emitter_rotation(self.emitter.direction);
        ClusterTick {
            position: self.position,
            velocity: self.velocity,
            tracking: self.tracking,
            end,
        }
    }

    pub(crate) fn cancel(&mut self) -> Option<ClusterEnd> {
        if self.finished {
            return None;
        }
        self.finished = true;
        self.velocity = [0.0; 3];
        self.emitter.pose.velocity = self.velocity;
        Some(ClusterEnd::Cancelled {
            position: self.position,
        })
    }

    /// Enemy and live-block status are rechecked at actual contact. The
    /// caller supplies shield classification from its current shield state.
    pub(crate) fn impact_actions<F>(
        &self,
        room: &ArenaRoom,
        target: Option<SweepTarget>,
        shield: ClusterShield,
        now: Instant,
        online: F,
    ) -> ClusterActions
    where
        F: Fn(MemberId) -> bool,
    {
        let enemy = target.is_some_and(|hit| {
            let valid_target =
                hostile_position(room, self.emitter.owner, hit.player, now, &online).is_some();
            let Ok(hash) = u32::try_from(hit.block) else {
                return false;
            };
            let valid_block = if let Some(member) = room
                .members
                .values()
                .find(|member| member.player.id.get() as u64 == hit.player)
            {
                member.health.get(&hash).is_some_and(|block| block.hp > 0)
            } else {
                room.bots
                    .health(hit.player)
                    .and_then(|health| health.get(&hash))
                    .is_some_and(|block| block.hp > 0)
            };
            valid_target && valid_block
        });
        self.contact_actions(
            target,
            enemy,
            if enemy { shield } else { ClusterShield::None },
        )
    }

    fn contact_actions(
        &self,
        target: Option<SweepTarget>,
        enemy: bool,
        shield: ClusterShield,
    ) -> ClusterActions {
        let names: &'static [&'static str] = if shield == ClusterShield::Ultimate {
            &[
                "sfx_310402003",
                "sound_310402",
                "sfx_330701001",
                "destroy_server_emitter",
                "crosshair_anim",
            ]
        } else if shield == ClusterShield::Ordinary {
            &[
                "sfx_310402003",
                "sound_310402",
                "overlap_3104020",
                "damage_3104020",
                "destroy_server_emitter",
                "sfx_901002",
                "crosshair_anim",
            ]
        } else if enemy {
            &[
                "sfx_310402003",
                "sound_310402",
                "overlap_3104020",
                "damage_3104020",
                "destroy_server_emitter",
            ]
        } else {
            &[
                "sfx_310402003",
                "sound_310402",
                "overlap_3104020",
                "destroy_server_emitter",
            ]
        };
        ClusterActions {
            attacker: self.emitter.owner,
            block: self.emitter.block,
            emitter: self.emitter.guid,
            selected_target: self.selected_target,
            contact_target: target,
            names,
            drop_impulse: (enemy && shield != ClusterShield::Ultimate).then_some(100.0),
        }
    }

    /// Encode presentation records only. The caller handles emitter removal;
    /// the detached-block impulse is metadata, not a vehicle force or HP hit.
    pub(crate) fn impact_frames(
        &self,
        actions: &ClusterActions,
        position: Vec3,
        session: u32,
    ) -> Result<Vec<Vec<u8>>, crate::fields::FieldError> {
        let vector = |values: Vec3| {
            rmpv::Value::Map(vec![
                ("custom_packb_type".into(), "vector".into()),
                (
                    "value".into(),
                    rmpv::Value::Array(
                        values
                            .into_iter()
                            .map(|value| f64::from(value).into())
                            .collect(),
                    ),
                ),
            ])
        };
        let pack = |fields| {
            let mut data = Vec::new();
            rmpv::encode::write_value(&mut data, &rmpv::Value::Map(fields))
                .expect("encoding MsgPack into a Vec cannot fail");
            data
        };
        let point = vector(position);
        let direction = vector(self.emitter.direction.map(|value| -value));
        let mut frames = Vec::new();
        for name in actions.names.iter().copied().filter(|name| {
            matches!(
                *name,
                "sfx_310402003"
                    | "sound_310402"
                    | "sfx_901002"
                    | "sfx_330701001"
                    | "crosshair_anim"
            )
        }) {
            let record = crate::arena::combat::ActionRecord {
                action_type: name.as_bytes().to_vec(),
                attacker: actions.attacker,
                block_guid: actions.block,
                emit_guid: actions.emitter,
                target: actions.contact_target.map_or(0, |hit| hit.player),
                session,
                extra_args: pack(vec![
                    ("hit_pos".into(), point.clone()),
                    ("skin_type".into(), self.emitter.skin.into()),
                ]),
                data: pack(vec![
                    ("pos".into(), point.clone()),
                    ("dir".into(), direction.clone()),
                    ("skin_type".into(), self.emitter.skin.into()),
                ]),
            };
            frames.push(crate::arena_messages::combat_action(&record)?);
        }
        Ok(frames)
    }
}


