//! Room-owned flight for the 3604010 locked-target weapon.
//!
//! `emit_3604010` supplies a four-second life, a 50,000-unit emitter range,
//! and a one-second effect-time boundary. Its `force = 350` is not a proven
//! flight speed. This server chooses speed 350 and a PI-radian/second turn
//! rate, reusing the existing fixed-step missile and centre-line scene sweep.
//! The table's size-15/15/50 cuboid is not represented by that sweep.
//!
//! The native lock table allows one target, a 1,000-unit range, and at least
//! 0.1 seconds of locking. The server has no lock-start event with which to
//! verify that duration. Losing eligibility or line of sight
//! permanently stops steering, and the projectile continues straight. Both
//! that choice and the absence of any HP damage are separate from the static
//! hit actions returned below.

use std::time::{Duration, Instant};

use crate::arena::combat::bomb_plane_flight::{alive, hostile};
use crate::arena::{ArenaRoom, Participation};
use crate::munitions::{
    Bounds, MunitionEngine, MunitionError, MunitionEvent, MunitionId, MunitionKind, MunitionOrigin,
    MunitionSpec, OutOfRange, SceneSweep, SweepHit, SweepTarget, Vec3,
};

pub(crate) const WEAPON_TYPE: u32 = 3_604_010;
pub(crate) const LOCK_RANGE: f32 = 1_000.0;
pub(crate) const MIN_LOCK_TIME: Duration = Duration::from_millis(100);
pub(crate) const EFFECT_TIME: Duration = Duration::from_secs(1);
pub(crate) const LIFETIME: Duration = Duration::from_secs(4);
pub(crate) const PRIVATE_SPEED: f32 = 350.0;
pub(crate) const PRIVATE_TURN_RATE: f32 = std::f32::consts::PI;

/// The caller classifies an actual first contact using the live block state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuideContactKind {
    WorldOrHull,
    OrdinaryShield,
    UltimateShield,
}

/// Recovered hit actions. Shield attributes are resolved by the combat
/// catalog from their exact action names, not from a generic HP fallback.
pub(crate) fn contact_actions(kind: GuideContactKind, time: Duration) -> &'static [&'static str] {
    match (kind, time < EFFECT_TIME) {
        (GuideContactKind::WorldOrHull, true) => &[
            "sfx_360402002",
            "damage_3604020_1",
            "overlap_3604021",
            "sound_360401002",
            "destroy_server_emitter",
        ],
        (GuideContactKind::WorldOrHull, false) => &[
            "sfx_360402001",
            "damage_3604020_0",
            "overlap_3604020",
            "sound_360401002",
            "destroy_server_emitter",
        ],
        (GuideContactKind::OrdinaryShield, true) => &[
            "attr_subshield_3604010_0",
            "sfx_560",
            "destroy_server_emitter",
            "sfx_901002",
            "crosshair_anim",
        ],
        (GuideContactKind::OrdinaryShield, false) => &[
            "attr_subshield_3604010",
            "sfx_560",
            "destroy_server_emitter",
            "sfx_901002",
            "crosshair_anim",
        ],
        (GuideContactKind::UltimateShield, _) => {
            &["sfx_330701001", "crosshair_anim", "destroy_server_emitter"]
        }
    }
}

pub(crate) fn timeout_actions() -> &'static [&'static str] {
    &[
        "sfx_360402001",
        "damage_3604020_0",
        "overlap_3604020",
        "sound_360401002",
        "destroy_server_emitter",
    ]
}

pub(crate) fn guide_spec() -> MunitionSpec {
    MunitionSpec {
        kind: MunitionKind::Missile,
        speed: PRIVATE_SPEED,
        turn_rate: PRIVATE_TURN_RATE,
        max_range: 50_000.0,
        lifetime: LIFETIME.as_secs_f32(),
        // Any vehicle can intercept the projectile. Damage eligibility is
        // checked separately against the room's current combat rules.
        friendly_fire: true,
        ..MunitionSpec::NONE
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum GuideError {
    WrongWeapon,
    InvalidTargetList,
    InvalidTarget,
    OutsideLockRange,
    Obstructed,
    SceneUnavailable,
    Munition(MunitionError),
}

impl From<MunitionError> for GuideError {
    fn from(error: MunitionError) -> Self {
        Self::Munition(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum GuideEnd {
    Contact {
        position: Vec3,
        normal: Vec3,
        target: Option<SweepTarget>,
        flight_time: Duration,
    },
    Expired {
        position: Vec3,
    },
    Range {
        position: Vec3,
    },
    OutsideScene {
        position: Vec3,
    },
    Cancelled {
        position: Vec3,
    },
}

pub(crate) struct GuideTick {
    pub position: Vec3,
    pub velocity: Vec3,
    pub tracking: bool,
    pub finished: bool,
    /// Set once on the tick that ends the flight.
    pub end: Option<GuideEnd>,
}

pub(crate) struct GuideFlight {
    engine: MunitionEngine,
    id: MunitionId,
    origin: MunitionOrigin,
    target: u64,
    position: Vec3,
    velocity: Vec3,
    carry: f64,
    age: f64,
    tracking: bool,
    finished: bool,
}

/// Resolve the real, currently legal target, without inventing a target pose.
fn target_position(room: &ArenaRoom, owner: u64, target: u64, now: Instant) -> Option<Vec3> {
    if owner == target
        || target == 0
        || room.has_spec_perm_at(owner, crate::combat_status::COMBAT_SPEC_LOCK_BAN, now)
        || room.has_spec_perm_at(target, crate::combat_status::COMBAT_SPEC_LOCK_FREE, now)
        || room.has_spec_perm_at(target, crate::combat_status::COMBAT_SPEC_INVISIBLE, now)
        || !alive(room, target)
    {
        return None;
    }
    if let Some(member) = room
        .members
        .values()
        .find(|m| m.player.id.get() as u64 == target)
    {
        if !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || member.protected_until.is_some_and(|until| now < until)
            || !member.health.values().any(|block| block.hp > 0)
            || !hostile(room, owner, target, false, now)
        {
            return None;
        }
        return member
            .snapshot
            .pos
            .iter()
            .all(|value| value.is_finite())
            .then_some(member.snapshot.pos);
    }
    let actor = room.bots.actor(target)?;
    if !actor.is_alive()
        || room.bots.is_protected(target)
        || !hostile(room, owner, target, true, now)
    {
        return None;
    }
    let position = actor.snapshot().pos;
    position
        .iter()
        .all(|value| value.is_finite())
        .then_some(position)
}

/// The first obstacle may be the target itself. The caller's scene must
/// exclude the firing tank and include current room colliders.
fn visible(scene: &dyn SceneSweep, from: Vec3, target: u64, to: Vec3) -> bool {
    scene
        .sweep(from, to)
        .is_none_or(|hit| hit.target.is_some_and(|contact| contact.player == target))
}

/// Clip a step to the known domain before asking the shared sweep for hits.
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
    let fraction = fraction.clamp(0.0, 1.0);
    std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * fraction)
}

struct GuideScene<'a> {
    scene: &'a dyn SceneSweep,
    bounds: Bounds,
    target: u64,
    target_position: Option<Vec3>,
}

impl SceneSweep for GuideScene<'_> {
    fn sweep(&self, from: Vec3, to: Vec3) -> Option<SweepHit> {
        self.scene
            .sweep(from, clip_to_bounds(self.bounds, from, to))
    }

    fn bounds(&self) -> Option<Bounds> {
        Some(self.bounds)
    }

    fn target_position(&self, player: u64) -> Option<Vec3> {
        (player == self.target)
            .then_some(self.target_position)
            .flatten()
    }
}

impl GuideFlight {
    /// The room has already accepted this weapon's skill and ammunition.
    /// `position` and `direction` are the selected actual barrel pose.
    pub(crate) fn new(
        room: &ArenaRoom,
        origin: MunitionOrigin,
        position: Vec3,
        direction: Vec3,
        targets: &[u64],
        now: Instant,
        scene: &dyn SceneSweep,
    ) -> Result<Self, GuideError> {
        if origin.weapon != u64::from(WEAPON_TYPE) {
            return Err(GuideError::WrongWeapon);
        }
        let &[target] = targets else {
            return Err(GuideError::InvalidTargetList);
        };
        let target_pos =
            target_position(room, origin.owner, target, now).ok_or(GuideError::InvalidTarget)?;
        Self::new_admitted(origin, position, direction, target, target_pos, scene)
    }

    fn new_admitted(
        origin: MunitionOrigin,
        position: Vec3,
        direction: Vec3,
        target: u64,
        target_pos: Vec3,
        scene: &dyn SceneSweep,
    ) -> Result<Self, GuideError> {
        let bounds = scene.bounds().ok_or(GuideError::SceneUnavailable)?;
        if !bounds.contains(position) || !bounds.contains(target_pos) {
            return Err(GuideError::SceneUnavailable);
        }
        let distance_sq = (0..3)
            .map(|axis| (target_pos[axis] - position[axis]).powi(2))
            .sum::<f32>();
        if !distance_sq.is_finite() || distance_sq <= 0.0 || distance_sq > LOCK_RANGE.powi(2) {
            return Err(GuideError::OutsideLockRange);
        }
        if !visible(scene, position, target, target_pos) {
            return Err(GuideError::Obstructed);
        }
        let mut engine = MunitionEngine::new(crate::arena::BOT_TICK_SECONDS)?;
        let (id, _) = engine.fire(origin, guide_spec(), position, direction, Some(target))?;
        let velocity = engine
            .snapshots()
            .find(|snapshot| snapshot.id == id)
            .expect("new guided projectile is live")
            .velocity;
        Ok(Self {
            engine,
            id,
            origin,
            target,
            position,
            velocity,
            carry: 0.0,
            age: 0.0,
            tracking: true,
            finished: false,
        })
    }

    pub(crate) fn lose_target(&mut self) {
        self.tracking = false;
    }

    /// Re-evaluate the same target from current room state on each fixed step.
    pub(crate) fn advance(
        &mut self,
        elapsed: Duration,
        now: Instant,
        room: &ArenaRoom,
        scene: &dyn SceneSweep,
    ) -> GuideTick {
        let owner = self.origin.owner;
        let target = self.target;
        self.advance_with(elapsed, scene, || target_position(room, owner, target, now))
    }

    fn advance_with(
        &mut self,
        elapsed: Duration,
        scene: &dyn SceneSweep,
        get_target: impl Fn() -> Option<Vec3>,
    ) -> GuideTick {
        let mut end = None;
        self.carry += elapsed.as_secs_f64();
        // The engine uses an f32 physics step. Keep wall-clock accumulation in
        // exact room-frequency units so four seconds is not rounded into an
        // additional tick by that f32 representation.
        let step = 1.0 / f64::from(crate::arena::SCENE_PHYSICS_HZ);
        while !self.finished && self.carry + 1e-9 >= step {
            self.carry -= step;
            let Some(bounds) = scene
                .bounds()
                .filter(|bounds| bounds.contains(self.position))
            else {
                end = Some(GuideEnd::OutsideScene {
                    position: self.position,
                });
                break;
            };
            let target_pos = if self.tracking {
                get_target().filter(|position| {
                    bounds.contains(*position)
                        && visible(scene, self.position, self.target, *position)
                })
            } else {
                None
            };
            if target_pos.is_none() {
                self.tracking = false;
            }
            let query = GuideScene {
                scene,
                bounds,
                target: self.target,
                target_position: target_pos,
            };
            let start = self.position;
            let events = self.engine.step(&query);
            for event in events {
                match event {
                    MunitionEvent::Collision {
                        point,
                        normal,
                        target,
                        ..
                    } => {
                        let distance = (0..3)
                            .map(|axis| (point[axis] - start[axis]).powi(2))
                            .sum::<f32>()
                            .sqrt();
                        let fraction = (f64::from(distance) / (f64::from(PRIVATE_SPEED) * step))
                            .clamp(0.0, 1.0);
                        self.age += step * fraction;
                        self.position = point;
                        end = Some(GuideEnd::Contact {
                            position: point,
                            normal,
                            target,
                            flight_time: Duration::from_secs_f64(self.age),
                        });
                        break;
                    }
                    MunitionEvent::OutOfRange { point, reason, .. } => {
                        self.position = clip_to_bounds(bounds, start, point);
                        end = Some(match reason {
                            OutOfRange::MaxRange => GuideEnd::Range {
                                position: self.position,
                            },
                            OutOfRange::OutsideBounds => GuideEnd::OutsideScene {
                                position: self.position,
                            },
                        });
                        break;
                    }
                    MunitionEvent::Expired { point, .. } => {
                        self.position = point;
                        end = Some(GuideEnd::Expired { position: point });
                        break;
                    }
                    _ => {}
                }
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
            self.age += step;
            if self.age + 1e-9 >= LIFETIME.as_secs_f64() {
                end = Some(GuideEnd::Expired {
                    position: self.position,
                });
                break;
            }
        }
        if end.is_some() {
            self.finished = true;
            self.velocity = [0.0; 3];
        }
        GuideTick {
            position: self.position,
            velocity: self.velocity,
            tracking: self.tracking,
            finished: self.finished,
            end,
        }
    }

    /// Remove this flight without creating a collision or damage event.
    pub(crate) fn cancel(&mut self) -> Option<GuideEnd> {
        if self.finished {
            return None;
        }
        self.engine
            .detonate(self.id)
            .expect("unfinished guided projectile is live");
        self.finished = true;
        self.velocity = [0.0; 3];
        Some(GuideEnd::Cancelled {
            position: self.position,
        })
    }
}


