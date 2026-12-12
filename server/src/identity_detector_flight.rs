//! Authoritative flight and contact handoff for the 3111020 detector.
//!
//! The recovered `emit_3111020` row names force 150, range 150, zero gravity,
//! and a three-second flight limit. This server privately treats force 150 as
//! a straight-line speed of 150 units/s. The shared room scene sweeps a centre
//! line rather than the row's configured volume. A world or vehicle contact
//! can create a detector; range, expiry, and an identified active ultimate
//! shield cannot. No original dynamic sample establishes the shield surface,
//! a visible attached model, or whether a detector follows a moving vehicle.
//!
//! `DetectorImpact` supplies the real contact and target to the room. Creating
//! a `DetectorEntity` does not itself attach a client model or follow a tank;
//! the room must retain the target and its local contact point if it chooses
//! the private moving-vehicle rule. The room also owns detector routing and
//! the existing nearest-visible-enemy policy.

use std::fmt;
use std::time::{Duration, Instant};

use crate::arena::combat::{
    CombatCatalog, CombatRequest, EquippedWeapon, skill_emitter::SkillEmitter,
};
use crate::arena::{ArenaMember, BOT_TICK_SECONDS, SCENE_PHYSICS_HZ};
use crate::arena_infinite::ArenaFrame;
use crate::arena_messages::{self, EmitterDestroyReason};
use crate::identity_instruments::{DETECTOR_LIFETIME, DetectorEntity};
use crate::munitions::{
    Bounds, MunitionEngine, MunitionError, MunitionEvent, MunitionId, MunitionKind, MunitionOrigin,
    MunitionSpec, OutOfRange, SceneSweep, SweepHit, SweepTarget, Vec3,
};
use crate::trial_messages::BlueprintBlock;

pub(crate) const WEAPON_TYPE: u32 = 3_111_020;
const PRIVATE_SPEED: f32 = 150.0;
const FLIGHT_RANGE: f32 = 150.0;
const FLIGHT_LIFETIME: f64 = 3.0;

pub(crate) fn manages(weapon_type: u32) -> bool {
    weapon_type == WEAPON_TYPE
}

#[derive(Debug)]
pub(crate) enum DetectorLaunchError {
    WrongWeapon,
    InvalidEmitter,
    Flight(MunitionError),
}

impl fmt::Display for DetectorLaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongWeapon => f.write_str("not a 3111020 detector weapon"),
            Self::InvalidEmitter => f.write_str("detector muzzle or emitter action is unavailable"),
            Self::Flight(error) => write!(f, "detector flight: {error}"),
        }
    }
}

impl std::error::Error for DetectorLaunchError {}

impl From<MunitionError> for DetectorLaunchError {
    fn from(error: MunitionError) -> Self {
        Self::Flight(error)
    }
}

/// Prepare before spending ammunition. The room owns the returned flight only
/// after the same 3041 has received its normal success result.
pub(crate) fn prepare(
    catalog: &CombatCatalog,
    member: &ArenaMember,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    request: &CombatRequest,
    team: u32,
    now: Instant,
) -> Result<(DetectorProjectile, [Vec<u8>; 2]), DetectorLaunchError> {
    if block.block_type != WEAPON_TYPE || !manages(weapon.weapon_type_id) {
        return Err(DetectorLaunchError::WrongWeapon);
    }
    let (emitter, frames) =
        SkillEmitter::prepare_with_speed(catalog, member, block, weapon, request, PRIVATE_SPEED)
            .ok_or(DetectorLaunchError::InvalidEmitter)?;
    let mut engine = MunitionEngine::new(BOT_TICK_SECONDS)?;
    let origin = MunitionOrigin {
        owner: emitter.owner,
        team,
        weapon: u64::from(emitter.weapon_type),
        block: emitter.block,
    };
    let spec = MunitionSpec {
        kind: MunitionKind::LineProjectile,
        speed: PRIVATE_SPEED,
        // The room applies its exact range and lifetime boundaries before a
        // complete fixed step can hit something beyond either boundary.
        friendly_fire: true,
        ..MunitionSpec::NONE
    };
    let (id, _) = engine.fire(origin, spec, emitter.pose.pos, emitter.direction, None)?;
    Ok((
        DetectorProjectile {
            start: emitter.pose.pos,
            position: emitter.pose.pos,
            direction: emitter.direction,
            emitter,
            engine,
            id,
            created: frames[0].clone(),
            launched_at: now,
            last_tick: now,
            age: 0.0,
            carry: 0.0,
        },
        frames,
    ))
}

pub(crate) struct DetectorProjectile {
    emitter: SkillEmitter,
    engine: MunitionEngine,
    id: MunitionId,
    created: Vec<u8>,
    start: Vec3,
    position: Vec3,
    direction: Vec3,
    launched_at: Instant,
    last_tick: Instant,
    age: f64,
    carry: f64,
}

/// A detected contact is a server-side point, not proof of a client model.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DetectorImpact {
    pub detector_guid: u64,
    pub owner: u64,
    pub block_guid: u64,
    pub weapon_type: u32,
    pub skin_type: u32,
    pub position: Vec3,
    pub normal: Vec3,
    pub incoming: Vec3,
    pub target: Option<SweepTarget>,
    pub at: Instant,
}

impl DetectorImpact {
    /// Adapt to the currently installed wall-clock `DetectorEntity` API.
    /// Its expiry is three seconds after contact, not three seconds after a
    /// late room tick. A detector already expired before this tick is omitted.
    pub(crate) fn to_detector(self, now: Instant, unix_now: f64) -> Option<DetectorEntity> {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        if elapsed >= DETECTOR_LIFETIME {
            return None;
        }
        let mut detector = DetectorEntity::new(
            self.detector_guid,
            self.owner,
            self.block_guid,
            self.weapon_type,
            self.skin_type,
            self.position,
            unix_now - elapsed,
        );
        detector.set_expiry_instant(self.at + Duration::from_secs_f64(DETECTOR_LIFETIME));
        Some(detector)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum DetectorFlightIssue {
    NonMonotonicTime(u64),
    SceneUnavailable(u64),
    EngineStopped(u64),
}

#[derive(Default)]
pub(crate) struct DetectorRoomTick {
    pub frames: Vec<ArenaFrame>,
    pub impacts: Vec<DetectorImpact>,
    pub issues: Vec<DetectorFlightIssue>,
}

#[derive(Default)]
pub(crate) struct RoomDetectorFlights {
    flights: Vec<DetectorProjectile>,
}

impl RoomDetectorFlights {
    pub(crate) fn push(&mut self, projectile: DetectorProjectile) {
        self.flights.push(projectile);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.flights.is_empty()
    }

    pub(crate) fn owners(&self) -> impl Iterator<Item = u64> + '_ {
        self.flights.iter().map(|flight| flight.emitter.owner)
    }

    /// Replay after the entering member has received the source vehicle.
    pub(crate) fn entry_frames(&self) -> Vec<Vec<u8>> {
        self.flights
            .iter()
            .flat_map(|flight| {
                [
                    flight.created.clone(),
                    arena_messages::physics_full(flight.emitter.guid, &flight.emitter.pose),
                ]
            })
            .collect()
    }

    /// The scene factory must exclude the supplied owner and include the
    /// current room geometry and vehicles. `is_ultimate_shield` classifies
    /// only a real vehicle-block contact, never the target's equipment alone.
    pub(crate) fn tick<F, S, C>(
        &mut self,
        now: Instant,
        mut scene_for_owner: F,
        mut is_ultimate_shield: C,
    ) -> DetectorRoomTick
    where
        F: FnMut(u64) -> Option<S>,
        S: SceneSweep,
        C: FnMut(SweepTarget) -> bool,
    {
        let mut out = DetectorRoomTick::default();
        for mut flight in std::mem::take(&mut self.flights) {
            let guid = flight.emitter.guid;
            let Some(elapsed) = now.checked_duration_since(flight.last_tick) else {
                out.issues.push(DetectorFlightIssue::NonMonotonicTime(guid));
                self.flights.push(flight);
                continue;
            };
            let Some(scene) = scene_for_owner(flight.emitter.owner) else {
                out.issues.push(DetectorFlightIssue::SceneUnavailable(guid));
                out.frames
                    .push(deleted(&flight, EmitterDestroyReason::Removed));
                continue;
            };
            flight.last_tick = now;
            let update = flight.advance(elapsed, &scene);
            if update.moved || update.end.is_some() {
                flight.emitter.pose.frame_cnt = flight.emitter.pose.frame_cnt.wrapping_add(1);
                flight.emitter.pose.pos = update.position;
                flight.emitter.pose.velocity = update.velocity;
                out.frames.push(ArenaFrame {
                    to: None,
                    body: arena_messages::physics_full(guid, &flight.emitter.pose),
                });
            }
            match update.end {
                None => self.flights.push(flight),
                Some(FlightEnd::Contact {
                    position,
                    normal,
                    target,
                    age,
                }) => {
                    if !target.is_some_and(&mut is_ultimate_shield) {
                        out.impacts.push(DetectorImpact {
                            detector_guid: crate::arena_skills::next_placed_guid(),
                            owner: flight.emitter.owner,
                            block_guid: flight.emitter.block,
                            weapon_type: flight.emitter.weapon_type,
                            skin_type: flight.emitter.skin,
                            position,
                            normal,
                            incoming: flight.direction,
                            target,
                            at: flight.launched_at + Duration::from_secs_f64(age),
                        });
                    }
                    out.frames.push(deleted(&flight, EmitterDestroyReason::Hit));
                }
                Some(FlightEnd::EngineStopped) => {
                    out.issues.push(DetectorFlightIssue::EngineStopped(guid));
                    out.frames
                        .push(deleted(&flight, EmitterDestroyReason::Removed));
                }
                Some(FlightEnd::Range | FlightEnd::Expired | FlightEnd::OutsideScene) => {
                    out.frames
                        .push(deleted(&flight, EmitterDestroyReason::Removed));
                }
            }
        }
        out
    }

    /// Remove already-created emitters when the room ends or a life leaves.
    pub(crate) fn cancel_owner(&mut self, owner: u64) -> Vec<ArenaFrame> {
        let mut frames = Vec::new();
        self.flights.retain(|flight| {
            if flight.emitter.owner == owner {
                frames.push(deleted(flight, EmitterDestroyReason::Removed));
                false
            } else {
                true
            }
        });
        frames
    }

    pub(crate) fn cancel_all(&mut self) -> Vec<ArenaFrame> {
        std::mem::take(&mut self.flights)
            .into_iter()
            .map(|flight| deleted(&flight, EmitterDestroyReason::Removed))
            .collect()
    }
}

fn deleted(flight: &DetectorProjectile, reason: EmitterDestroyReason) -> ArenaFrame {
    ArenaFrame {
        to: None,
        body: arena_messages::delete_emitter(
            flight.emitter.guid,
            flight.emitter.weapon_type,
            reason,
        ),
    }
}

enum FlightEnd {
    Contact {
        position: Vec3,
        normal: Vec3,
        target: Option<SweepTarget>,
        age: f64,
    },
    Range,
    Expired,
    OutsideScene,
    EngineStopped,
}

struct FlightUpdate {
    position: Vec3,
    velocity: Vec3,
    moved: bool,
    end: Option<FlightEnd>,
}

/// Limit the existing scene sweep before asking it for a hit. The munition
/// engine otherwise checks its range after the full segment's collision.
struct LimitedScene<'a> {
    scene: &'a dyn SceneSweep,
    range_left: f32,
    bounds: Option<Bounds>,
}

impl SceneSweep for LimitedScene<'_> {
    fn sweep(&self, from: Vec3, to: Vec3) -> Option<SweepHit> {
        let delta: Vec3 = std::array::from_fn(|axis| to[axis] - from[axis]);
        let distance = delta.iter().map(|value| value * value).sum::<f32>().sqrt();
        if distance <= f32::EPSILON {
            return None;
        }
        let mut fraction = (self.range_left / distance).clamp(0.0, 1.0);
        if let Some(bounds) = self.bounds {
            for axis in 0..3 {
                let end = from[axis] + delta[axis] * fraction;
                if end < bounds.min[axis] {
                    fraction = fraction.min((bounds.min[axis] - from[axis]) / delta[axis]);
                } else if end > bounds.max[axis] {
                    fraction = fraction.min((bounds.max[axis] - from[axis]) / delta[axis]);
                }
            }
        }
        let end = std::array::from_fn(|axis| from[axis] + delta[axis] * fraction.clamp(0.0, 1.0));
        self.scene.sweep(from, end)
    }

    fn bounds(&self) -> Option<Bounds> {
        self.bounds
    }
}

impl DetectorProjectile {
    fn advance(&mut self, elapsed: Duration, scene: &dyn SceneSweep) -> FlightUpdate {
        let mut end = None;
        let mut moved = false;
        let mut velocity = self.emitter.pose.velocity;
        self.carry += elapsed.as_secs_f64();
        let step = 1.0 / f64::from(SCENE_PHYSICS_HZ);
        while self.carry + 1e-9 >= step {
            self.carry -= step;
            let bounds = scene.bounds();
            if bounds.is_some_and(|bounds| !bounds.contains(self.position)) {
                end = Some(FlightEnd::OutsideScene);
                break;
            }
            let distance = (0..3)
                .map(|axis| (self.position[axis] - self.start[axis]) * self.direction[axis])
                .sum::<f32>();
            let query = LimitedScene {
                scene,
                range_left: (FLIGHT_RANGE - distance).max(0.0),
                bounds,
            };
            let start = self.position;
            for event in self.engine.step(&query) {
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
                        self.position = point;
                        end = Some(FlightEnd::Contact {
                            position: point,
                            normal,
                            target,
                            age: self.age + step * fraction,
                        });
                        break;
                    }
                    MunitionEvent::OutOfRange {
                        point,
                        reason: OutOfRange::OutsideBounds,
                        ..
                    } => {
                        self.position = clip_to_bounds(start, point, bounds);
                        end = Some(FlightEnd::OutsideScene);
                        break;
                    }
                    MunitionEvent::OutOfRange { .. } => {
                        end = Some(FlightEnd::Range);
                        break;
                    }
                    MunitionEvent::Expired { point, .. } => {
                        self.position = point;
                        end = Some(FlightEnd::Expired);
                        break;
                    }
                    _ => {}
                }
            }
            moved = true;
            if end.is_some() {
                break;
            }
            let Some(snapshot) = self
                .engine
                .snapshots()
                .find(|snapshot| snapshot.id == self.id)
            else {
                end = Some(FlightEnd::EngineStopped);
                break;
            };
            self.position = snapshot.position;
            velocity = snapshot.velocity;
            self.age += step;
            if self.age + 1e-9 >= f64::from(FLIGHT_RANGE / PRIVATE_SPEED) {
                self.position = std::array::from_fn(|axis| {
                    self.start[axis] + self.direction[axis] * FLIGHT_RANGE
                });
                end = Some(FlightEnd::Range);
                break;
            }
            if self.age + 1e-9 >= FLIGHT_LIFETIME {
                end = Some(FlightEnd::Expired);
                break;
            }
        }
        if end.is_some() {
            velocity = [0.0; 3];
        }
        FlightUpdate {
            position: self.position,
            velocity,
            moved,
            end,
        }
    }
}

fn clip_to_bounds(from: Vec3, to: Vec3, bounds: Option<Bounds>) -> Vec3 {
    let Some(bounds) = bounds else {
        return to;
    };
    let mut fraction = 1.0_f32;
    for axis in 0..3 {
        let delta = to[axis] - from[axis];
        if to[axis] < bounds.min[axis] {
            fraction = fraction.min((bounds.min[axis] - from[axis]) / delta);
        } else if to[axis] > bounds.max[axis] {
            fraction = fraction.min((bounds.max[axis] - from[axis]) / delta);
        }
    }
    std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * fraction.clamp(0.0, 1.0))
}
