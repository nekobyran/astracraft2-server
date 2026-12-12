//! 3704020 lock selection and server-side contact tracking.
//!
//! The native client performs `emit_3704020` and `sfx_370402003`. Its real
//! Game1033 records must keep flowing through the existing Game1038 relay;
//! this module never emits another copy. The archived 306 emits have target 0
//! and share sessions, so neither field identifies a unique target or shot.
//!
//! A selected target is a live hostile vehicle with clear scene sight. The
//! server ranks visible vehicles in the forward hemisphere by alignment with
//! the supplied aim direction and requires 0.2 s continuous observation.
//! Ranking and server observation are private rules. The lock row also has
//! `delay_lock_time=1.5`; its timing
//! semantics are not established and it is not added to the 0.2 s here.
//!
//! The client's 3040 uses `fake_aim_mode=1`, not the animated model socket.
//! Collision tracking starts at that reported fake socket and uses the actual
//! report's force direction at private speed 1,000. The original force field
//! and its observed 10,000-magnitude vector do not establish projectile speed.
//! The shared engine sweeps a centre line, not the row's size-10 sphere. No
//! HP, splash radius or interception of other projectiles is inferred.

use std::time::{Duration, Instant};

use crate::arena::combat::bomb_plane_flight::{alive, hostile, known_step};
use crate::arena::combat::{
    ActionRecord, BarrelSnapshot, SkillState, grid_position_key, unpack_message,
};
use crate::arena::{ArenaRoom, Participation, volley};
use crate::arena_geometry::KnownBounds;
use crate::client_gameplay::ClientSnapshot;
use crate::munitions::{
    Bounds, MunitionEngine, MunitionError, MunitionEvent, MunitionId, MunitionKind, MunitionOrigin,
    MunitionSpec, OutOfRange, SceneSweep, SweepHit, SweepTarget, Vec3,
};
use crate::trial_messages::BlueprintBlock;

pub(crate) const WEAPON_TYPE: u32 = 3_704_020;
pub(crate) const LOCK_RANGE: f32 = 1_000.0;
pub(crate) const MIN_LOCK_TIME: Duration = Duration::from_millis(200);
pub(crate) const TABLE_DELAY_LOCK_TIME: Duration = Duration::from_millis(1_500);
pub(crate) const OBSERVED_MEDIAN_SHOT_INTERVAL: Duration = Duration::from_millis(80);
pub(crate) const PRIVATE_SPEED: f32 = 1_000.0;
pub(crate) const LIFETIME: Duration = Duration::from_secs(10);

/// A real vehicle snapshot, not a target identity inferred from Game1038.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AirDefenceTarget {
    pub guid: u64,
    pub position: Vec3,
    pub velocity: Vec3,
}

#[derive(Default)]
pub(crate) struct AirDefenceLock {
    candidate: Option<(u64, Instant)>,
}

fn unit(value: Vec3) -> Option<Vec3> {
    let length = value.iter().map(|axis| axis * axis).sum::<f32>().sqrt();
    (length.is_finite() && length > 1e-4).then(|| value.map(|axis| axis / length))
}

fn eligible_snapshot(
    room: &ArenaRoom,
    owner: u64,
    guid: u64,
    now: Instant,
) -> Option<ClientSnapshot> {
    if owner == guid
        || guid == 0
        || !alive(room, guid)
        || room.has_spec_perm_at(owner, crate::combat_status::COMBAT_SPEC_LOCK_BAN, now)
        || room.has_spec_perm_at(guid, crate::combat_status::COMBAT_SPEC_LOCK_FREE, now)
        || room.has_spec_perm_at(guid, crate::combat_status::COMBAT_SPEC_INVISIBLE, now)
    {
        return None;
    }
    if let Some(member) = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == guid)
    {
        if !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || member.protected_until.is_some_and(|until| now < until)
            || !member.health.values().any(|block| block.hp > 0)
            || !hostile(room, owner, guid, false, now)
        {
            return None;
        }
        return Some(member.snapshot);
    }
    let actor = room.bots.actor(guid)?;
    if !actor.is_alive()
        || room.bots.is_protected(guid)
        || room
            .bots
            .health(guid)
            .is_none_or(|health| !health.values().any(|block| block.hp > 0))
        || !hostile(room, owner, guid, true, now)
    {
        return None;
    }
    Some(actor.snapshot())
}

fn candidate(
    room: &ArenaRoom,
    owner: u64,
    guid: u64,
    origin: Vec3,
    aim: Vec3,
    scene: &dyn SceneSweep,
    bounds: Bounds,
    now: Instant,
) -> Option<(AirDefenceTarget, f32, f32)> {
    let snapshot = eligible_snapshot(room, owner, guid, now)?;
    let position = snapshot.pos;
    if !bounds.contains(position)
        || !position
            .iter()
            .chain(snapshot.velocity.iter())
            .all(|value| value.is_finite())
    {
        return None;
    }
    let delta = std::array::from_fn(|axis| position[axis] - origin[axis]);
    let distance_sq = delta.iter().map(|axis| axis * axis).sum::<f32>();
    if !distance_sq.is_finite() || distance_sq > LOCK_RANGE * LOCK_RANGE {
        return None;
    }
    let direction = unit(delta)?;
    let alignment = (0..3).map(|axis| aim[axis] * direction[axis]).sum::<f32>();
    if alignment <= 0.0
        || scene
            .sweep(origin, position)
            .is_some_and(|hit| hit.target.is_none_or(|target| target.player != guid))
    {
        return None;
    }
    Some((
        AirDefenceTarget {
            guid,
            position,
            velocity: snapshot.velocity,
        },
        alignment,
        distance_sq,
    ))
}

impl AirDefenceLock {
    /// The scene must include the live colliders and exclude the firing tank.
    /// A missing scene or lost target resets the continuous observation.
    pub(crate) fn observe(
        &mut self,
        room: &ArenaRoom,
        owner: u64,
        origin: Vec3,
        direction: Vec3,
        scene: &dyn SceneSweep,
        now: Instant,
    ) -> Option<AirDefenceTarget> {
        let Some(aim) = unit(direction) else {
            self.clear();
            return None;
        };
        let Some(bounds) = scene.bounds().filter(|bounds| bounds.contains(origin)) else {
            self.clear();
            return None;
        };
        let mut best: Option<(AirDefenceTarget, f32, f32)> = None;
        let mut consider = |guid| {
            let Some(next) = candidate(room, owner, guid, origin, aim, scene, bounds, now) else {
                return;
            };
            let better = best.is_none_or(|old| {
                next.1
                    .total_cmp(&old.1)
                    .then_with(|| old.2.total_cmp(&next.2))
                    .then_with(|| old.0.guid.cmp(&next.0.guid))
                    .is_gt()
            });
            if better {
                best = Some(next);
            }
        };
        for member in room.members.values() {
            consider(member.player.id.get() as u64);
        }
        for guid in room.bots.guids() {
            consider(guid);
        }
        self.observe_candidate(best.map(|entry| entry.0), now)
    }

    fn observe_candidate(
        &mut self,
        target: Option<AirDefenceTarget>,
        now: Instant,
    ) -> Option<AirDefenceTarget> {
        let Some(target) = target else {
            self.clear();
            return None;
        };
        if self
            .candidate
            .is_none_or(|(guid, since)| guid != target.guid || now < since)
        {
            self.candidate = Some((target.guid, now));
        }
        let (_, since) = self.candidate.expect("candidate just selected");
        (now.saturating_duration_since(since) >= MIN_LOCK_TIME).then_some(target)
    }

    pub(crate) fn clear(&mut self) {
        self.candidate = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AirDefenceContactKind {
    WorldOrHull,
    OrdinaryShield,
    UltimateShield,
}

/// Action names only. The combat catalog resolves the ordinary shield value;
/// `damage_3704020` carries no recovered HP damage.
pub(crate) fn contact_actions(kind: AirDefenceContactKind) -> &'static [&'static str] {
    match kind {
        AirDefenceContactKind::WorldOrHull => terminal_actions(),
        AirDefenceContactKind::OrdinaryShield => &[
            "attr_subshield_3704020",
            "sfx_560",
            "destroy_server_emitter",
            "sfx_901002",
            "crosshair_anim",
        ],
        AirDefenceContactKind::UltimateShield => &[
            "sfx_370402002",
            "sound_370402001",
            "sfx_330701001",
            "destroy_server_emitter",
            "crosshair_anim",
        ],
    }
}

pub(crate) fn terminal_actions() -> &'static [&'static str] {
    &[
        "sfx_370402002",
        "sound_370402001",
        "damage_3704020",
        "overlap_3704020",
        "destroy_server_emitter",
    ]
}

pub(crate) fn shot_spec() -> MunitionSpec {
    MunitionSpec {
        kind: MunitionKind::LineProjectile,
        speed: PRIVATE_SPEED,
        max_range: LOCK_RANGE,
        lifetime: LIFETIME.as_secs_f32(),
        // Any vehicle can block a shot. The room independently decides whether
        // the contact is hostile before changing a shield or any other state.
        friendly_fire: true,
        ..MunitionSpec::NONE
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum AirDefenceError {
    WrongWeapon,
    SkillNotActive,
    InvalidAction,
    InvalidBarrel,
    InvalidForce,
    SceneUnavailable,
    Munition(MunitionError),
}

impl From<MunitionError> for AirDefenceError {
    fn from(error: MunitionError) -> Self {
        Self::Munition(error)
    }
}

fn field<'a>(value: &'a rmpv::Value, name: &str) -> Option<&'a rmpv::Value> {
    value
        .as_map()?
        .iter()
        .find_map(|(key, value)| (key.as_str() == Some(name)).then_some(value))
}

fn packed_vector(value: &rmpv::Value) -> Option<Vec3> {
    if field(value, "custom_packb_type")?.as_str()? != "vector" {
        return None;
    }
    let components = field(value, "value")?.as_array()?;
    if components.len() != 3 {
        return None;
    }
    let mut result = [0.0; 3];
    for (axis, value) in components.iter().enumerate() {
        let number = value
            .as_f64()
            .or_else(|| value.as_i64().map(|n| n as f64))
            .or_else(|| value.as_u64().map(|n| n as f64))? as f32;
        if !number.is_finite() {
            return None;
        }
        result[axis] = number;
    }
    Some(result)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AirDefenceEnd {
    Contact {
        position: Vec3,
        normal: Vec3,
        target: Option<SweepTarget>,
    },
    Range {
        position: Vec3,
    },
    Expired {
        position: Vec3,
    },
    OutsideScene {
        position: Vec3,
    },
    Cancelled {
        position: Vec3,
    },
}

pub(crate) struct AirDefenceTick {
    pub position: Vec3,
    pub velocity: Vec3,
    pub finished: bool,
    pub end: Option<AirDefenceEnd>,
}

pub(crate) struct AirDefenceFlight {
    engine: MunitionEngine,
    id: MunitionId,
    position: Vec3,
    velocity: Vec3,
    travelled: f64,
    age: f64,
    carry: f64,
    finished: bool,
}

/// Present only the known segment to the existing scene sweep.
struct LimitedScene<'a> {
    scene: &'a dyn SceneSweep,
    bounds: Bounds,
    end: Vec3,
}

impl SceneSweep for LimitedScene<'_> {
    fn sweep(&self, from: Vec3, _to: Vec3) -> Option<SweepHit> {
        self.scene.sweep(from, self.end)
    }

    fn bounds(&self) -> Option<Bounds> {
        Some(self.bounds)
    }
}

impl AirDefenceFlight {
    /// Accept one real client-performed emit after the shared skill/fuel gate.
    /// The action itself remains owned by the existing 1033-to-1038 relay.
    pub(crate) fn from_action(
        origin: MunitionOrigin,
        block: &BlueprintBlock,
        owner_pose: ClientSnapshot,
        barrels: &BarrelSnapshot,
        skill: &SkillState,
        action: &ActionRecord,
        scene: &dyn SceneSweep,
    ) -> Result<Self, AirDefenceError> {
        if origin.weapon != u64::from(WEAPON_TYPE)
            || block.block_type != WEAPON_TYPE
            || origin.block != block.id
        {
            return Err(AirDefenceError::WrongWeapon);
        }
        if !skill.is_consuming_fuel() {
            return Err(AirDefenceError::SkillNotActive);
        }
        if action.action_type != b"emit_3704020"
            || action.attacker != origin.owner
            || action.block_guid != block.id
        {
            return Err(AirDefenceError::InvalidAction);
        }
        let extra =
            unpack_message(&action.extra_args).map_err(|_| AirDefenceError::InvalidAction)?;
        let data = unpack_message(&action.data).map_err(|_| AirDefenceError::InvalidAction)?;
        let hash = grid_position_key(
            <[i16; 3]>::try_from(block.position.as_slice())
                .map_err(|_| AirDefenceError::InvalidBarrel)?,
        );
        if field(&extra, "block_type").and_then(rmpv::Value::as_u64) != Some(u64::from(WEAPON_TYPE))
            || field(&extra, "weapon_type").and_then(rmpv::Value::as_u64)
                != Some(u64::from(WEAPON_TYPE))
            || field(&extra, "weapon_hash").and_then(rmpv::Value::as_u64) != Some(u64::from(hash))
        {
            return Err(AirDefenceError::InvalidAction);
        }
        let index = field(&extra, "barrel_idx")
            .and_then(rmpv::Value::as_u64)
            .filter(|index| *index < 4)
            .ok_or(AirDefenceError::InvalidBarrel)? as usize;
        let position = *barrels
            .positions
            .get(index)
            .ok_or(AirDefenceError::InvalidBarrel)?;
        let mount = volley::block_world_position(owner_pose, hash);
        let offset_sq = (0..3)
            .map(|axis| (position[axis] - mount[axis]).powi(2))
            .sum::<f32>();
        // Reuse the existing emitter's private fake-socket tolerance.
        if !offset_sq.is_finite() || offset_sq > 50.0_f32.powi(2) {
            return Err(AirDefenceError::InvalidBarrel);
        }
        let force = field(&data, "force")
            .and_then(packed_vector)
            .and_then(unit)
            .ok_or(AirDefenceError::InvalidForce)?;
        Self::new_admitted(origin, position, force, scene)
    }

    fn new_admitted(
        origin: MunitionOrigin,
        position: Vec3,
        direction: Vec3,
        scene: &dyn SceneSweep,
    ) -> Result<Self, AirDefenceError> {
        if scene
            .bounds()
            .is_none_or(|bounds| !bounds.contains(position))
        {
            return Err(AirDefenceError::SceneUnavailable);
        }
        let mut engine = MunitionEngine::new(crate::arena::BOT_TICK_SECONDS)?;
        // This wrapper clips each sweep to the range/domain boundary before
        // the engine can report a farther contact. It also enforces expiry on
        // the room clock, rather than relying on accumulated f32 tick time.
        let mut engine_spec = shot_spec();
        engine_spec.max_range = 0.0;
        engine_spec.lifetime = 0.0;
        let (id, _) = engine.fire(origin, engine_spec, position, direction, None)?;
        let velocity = engine
            .snapshots()
            .find(|snapshot| snapshot.id == id)
            .expect("new air defence shot is live")
            .velocity;
        Ok(Self {
            engine,
            id,
            position,
            velocity,
            travelled: 0.0,
            age: 0.0,
            carry: 0.0,
            finished: false,
        })
    }

    /// Sweep only the elapsed fixed steps, terminating on the first contact.
    pub(crate) fn advance(&mut self, elapsed: Duration, scene: &dyn SceneSweep) -> AirDefenceTick {
        let mut end = None;
        let step = 1.0 / f64::from(crate::arena::SCENE_PHYSICS_HZ);
        self.carry += elapsed.as_secs_f64();
        while !self.finished && self.carry + 1e-9 >= step {
            self.carry -= step;
            let Some(bounds) = scene.bounds() else {
                end = Some(AirDefenceEnd::OutsideScene {
                    position: self.position,
                });
                break;
            };
            let Some(direction) = unit(self.velocity) else {
                end = Some(AirDefenceEnd::OutsideScene {
                    position: self.position,
                });
                break;
            };
            let wanted = PRIVATE_SPEED * self.engine.fixed_dt();
            let Some((scene_distance, exits_scene)) = known_step(
                KnownBounds {
                    min: bounds.min,
                    max: bounds.max,
                },
                self.position,
                direction,
                wanted,
            ) else {
                end = Some(AirDefenceEnd::OutsideScene {
                    position: self.position,
                });
                break;
            };
            let remaining = (f64::from(LOCK_RANGE) - self.travelled).max(0.0) as f32;
            let distance = scene_distance.min(remaining);
            let start = self.position;
            let clipped = std::array::from_fn(|axis| start[axis] + direction[axis] * distance);
            let query = LimitedScene {
                scene,
                bounds,
                end: clipped,
            };
            let mut engine_outside = false;
            for event in self.engine.step(&query) {
                match event {
                    MunitionEvent::Collision {
                        point,
                        normal,
                        target,
                        ..
                    } => {
                        self.position = point;
                        end = Some(AirDefenceEnd::Contact {
                            position: point,
                            normal,
                            target,
                        });
                        break;
                    }
                    MunitionEvent::OutOfRange {
                        reason: OutOfRange::OutsideBounds,
                        ..
                    } => {
                        engine_outside = true;
                    }
                    _ => {}
                }
            }
            if end.is_some() {
                break;
            }
            self.position = clipped;
            self.travelled += f64::from(distance);
            self.age += step;
            if exits_scene && scene_distance <= remaining {
                end = Some(AirDefenceEnd::OutsideScene { position: clipped });
            } else if remaining <= wanted {
                end = Some(AirDefenceEnd::Range { position: clipped });
            } else if engine_outside {
                end = Some(AirDefenceEnd::OutsideScene { position: clipped });
            } else if self.age + 1e-9 >= LIFETIME.as_secs_f64() {
                end = Some(AirDefenceEnd::Expired { position: clipped });
            }
            if end.is_some() {
                break;
            }
            if let Some(snapshot) = self
                .engine
                .snapshots()
                .find(|snapshot| snapshot.id == self.id)
            {
                self.position = snapshot.position;
                self.velocity = snapshot.velocity;
            }
        }
        if end.is_some() {
            self.finished = true;
            self.velocity = [0.0; 3];
        }
        AirDefenceTick {
            position: self.position,
            velocity: self.velocity,
            finished: self.finished,
            end,
        }
    }

    pub(crate) fn cancel(&mut self) -> Option<AirDefenceEnd> {
        if self.finished {
            return None;
        }
        self.engine
            .detonate(self.id)
            .expect("unfinished air defence shot is live");
        self.finished = true;
        self.velocity = [0.0; 3];
        Some(AirDefenceEnd::Cancelled {
            position: self.position,
        })
    }
}


