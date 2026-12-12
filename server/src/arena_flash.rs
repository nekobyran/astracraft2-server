//! Server-side 3511020 flash projectile and room-independent target selection.
//!
//! The catalog specifies speed 250, gravity 3000, travelled limit 500, and a
//! ten-second emitter life. Ordinary contact names `persist_3511020`; timeout
//! and range name sound, flash, search, and destroy. The catalog does not prove
//! how `persist` reaches the search action or how `addbuff_3511020` is invoked.
//!
//! Private rules keep a contacted emitter still for 0.5 seconds, then flash;
//! targets must be within 50 scene units and have unobstructed scene sight.
//! Facing direction and health damage are not inferred. Flight reuses the
//! existing fixed-step `MunitionEngine` and caller-supplied `SceneSweep`; that
//! sweep is a centre-line approximation, not the recovered size-6 collider.

use std::time::Duration;

use crate::arena_geometry::ArenaGeometry;
use crate::munitions::{
    Bounds, MunitionEngine, MunitionError, MunitionEvent, MunitionId, MunitionKind, MunitionOrigin,
    MunitionSpec, OutOfRange, SceneSweep, SweepTarget, Vec3,
};

pub(crate) const FLASH_BUFF_TYPE: u32 = 3_511_020;
pub(crate) const FLASH_BUFF_SECONDS: f32 = 4.0;
pub(crate) const FLASH_SPEC_PERMISSIONS: &[u8] = &[crate::combat_status::COMBAT_SPEC_LOCK_BAN];
pub(crate) const PRIVATE_FLASH_RADIUS: f32 = 50.0;
const PRIVATE_CONTACT_FUSE_SECONDS: f64 = 0.5;

pub(crate) fn flash_spec() -> MunitionSpec {
    MunitionSpec {
        kind: MunitionKind::MortarArc,
        speed: 250.0,
        gravity: 3000.0,
        max_range: 500.0,
        lifetime: 10.0,
        // Contact with any other tank matters even when it is not an enemy;
        // this flight module does not settle damage or select buff recipients.
        friendly_fire: true,
        ..MunitionSpec::NONE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlashDetonation {
    ContactFuse,
    Range,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FlashEvent {
    /// Contact enters the private persistent phase, not an immediate flash.
    Contact {
        position: Vec3,
        normal: Option<Vec3>,
        target: Option<SweepTarget>,
    },
    Detonated {
        position: Vec3,
        normal: Option<Vec3>,
        reason: FlashDetonation,
    },
    /// The recovered ultimate-shield branch destroys without a flash search.
    UltimateShield {
        position: Vec3,
        normal: Option<Vec3>,
        target: SweepTarget,
    },
    /// No point beyond the supplied scene domain is treated as a contact.
    OutsideScene { position: Vec3 },
}

pub(crate) struct FlashTick {
    pub(crate) position: Vec3,
    pub(crate) velocity: Vec3,
    pub(crate) finished: bool,
    pub(crate) events: Vec<FlashEvent>,
}

#[derive(Clone, Copy)]
enum Phase {
    Flying,
    Persisting {
        remaining: f64,
        normal: Option<Vec3>,
    },
    Finished,
}

pub(crate) struct FlashFlight {
    engine: MunitionEngine,
    id: MunitionId,
    position: Vec3,
    velocity: Vec3,
    travelled: f32,
    age: f64,
    carry: f64,
    phase: Phase,
}

/// The first domain boundary on a segment, if the next point leaves it.
fn domain_exit(bounds: Option<Bounds>, from: Vec3, to: Vec3) -> Option<Vec3> {
    let bounds = bounds?;
    if !bounds.contains(from) {
        return Some(from);
    }
    if bounds.contains(to) {
        return None;
    }
    let mut ratio = 1.0_f32;
    for axis in 0..3 {
        let delta = to[axis] - from[axis];
        if to[axis] < bounds.min[axis] {
            ratio = ratio.min((bounds.min[axis] - from[axis]) / delta);
        } else if to[axis] > bounds.max[axis] {
            ratio = ratio.min((bounds.max[axis] - from[axis]) / delta);
        }
    }
    Some(std::array::from_fn(|axis| {
        from[axis] + (to[axis] - from[axis]) * ratio
    }))
}

impl FlashFlight {
    /// The caller supplies an admitted emitter and the actual barrel pose.
    pub(crate) fn new(
        origin: MunitionOrigin,
        position: Vec3,
        direction: Vec3,
    ) -> Result<Self, MunitionError> {
        let mut engine = MunitionEngine::new(crate::arena::BOT_TICK_SECONDS)?;
        let (id, _) = engine.fire(origin, flash_spec(), position, direction, None)?;
        let velocity = engine
            .snapshots()
            .find(|snapshot| snapshot.id == id)
            .expect("new flash emitter is live")
            .velocity;
        Ok(Self {
            engine,
            id,
            position,
            velocity,
            travelled: 0.0,
            age: 0.0,
            carry: 0.0,
            phase: Phase::Flying,
        })
    }

    fn detonate(
        &mut self,
        reason: FlashDetonation,
        normal: Option<Vec3>,
        events: &mut Vec<FlashEvent>,
    ) {
        self.velocity = [0.0; 3];
        self.phase = Phase::Finished;
        events.push(FlashEvent::Detonated {
            position: self.position,
            normal,
            reason,
        });
    }

    /// Advance against a scene that already excludes the emitter's owner.
    /// The room supplies ultimate-shield classification for the actual hit.
    pub(crate) fn advance(
        &mut self,
        elapsed: Duration,
        scene: &dyn SceneSweep,
        is_ultimate_shield: impl Fn(SweepTarget) -> bool,
    ) -> FlashTick {
        let mut events = Vec::new();
        let step = f64::from(self.engine.fixed_dt());
        self.carry += elapsed.as_secs_f64();
        while self.carry + 1e-6 >= step && !matches!(self.phase, Phase::Finished) {
            self.carry -= step;
            self.age += step;
            match self.phase {
                Phase::Flying => self.advance_flying(scene, &is_ultimate_shield, &mut events),
                Phase::Persisting { remaining, normal } => {
                    let remaining = remaining - step;
                    if remaining <= 1e-6 {
                        self.detonate(FlashDetonation::ContactFuse, normal, &mut events);
                    } else {
                        self.phase = Phase::Persisting { remaining, normal };
                    }
                }
                Phase::Finished => break,
            }
            if self.age + 1e-6 >= f64::from(flash_spec().lifetime)
                && !matches!(self.phase, Phase::Finished)
            {
                let normal = match self.phase {
                    Phase::Persisting { normal, .. } => normal,
                    _ => None,
                };
                self.detonate(FlashDetonation::Expired, normal, &mut events);
            }
        }
        FlashTick {
            position: self.position,
            velocity: self.velocity,
            finished: matches!(self.phase, Phase::Finished),
            events,
        }
    }

    fn advance_flying(
        &mut self,
        scene: &dyn SceneSweep,
        is_ultimate_shield: &impl Fn(SweepTarget) -> bool,
        output: &mut Vec<FlashEvent>,
    ) {
        let start = self.position;
        let mut collision = None;
        let mut terminal = None;
        for event in self.engine.step(scene) {
            match event {
                MunitionEvent::Collision {
                    point,
                    normal,
                    target,
                    ..
                } => {
                    collision = Some((point, Some(normal), target));
                    break;
                }
                MunitionEvent::Landed { point, .. } => {
                    collision = Some((point, None, None));
                    break;
                }
                MunitionEvent::OutOfRange { point, reason, .. } => {
                    terminal = Some((point, Some(reason)));
                    break;
                }
                MunitionEvent::Expired { point, .. } => {
                    terminal = Some((point, None));
                    break;
                }
                _ => {}
            }
        }
        let snapshot = self
            .engine
            .snapshots()
            .find(|snapshot| snapshot.id == self.id);
        let endpoint = collision
            .map(|(point, _, _)| point)
            .or_else(|| terminal.map(|(point, _)| point))
            .or_else(|| snapshot.map(|snapshot| snapshot.position))
            .expect("flash flight has a live snapshot or terminal event");
        let outside = domain_exit(scene.bounds(), start, endpoint);
        let end = outside.unwrap_or(endpoint);
        let distance = (0..3)
            .map(|axis| (end[axis] - start[axis]).powi(2))
            .sum::<f32>()
            .sqrt();
        let remaining = (flash_spec().max_range - self.travelled).max(0.0);
        if distance > remaining || (distance >= remaining && collision.is_none()) {
            let ratio = if distance > 0.0 {
                remaining / distance
            } else {
                0.0
            };
            self.position =
                std::array::from_fn(|axis| start[axis] + (end[axis] - start[axis]) * ratio);
            self.detonate(FlashDetonation::Range, None, output);
            return;
        }
        self.position = end;
        self.travelled += distance;
        if outside.is_some() {
            self.velocity = [0.0; 3];
            self.phase = Phase::Finished;
            output.push(FlashEvent::OutsideScene { position: end });
            return;
        }
        if let Some((position, normal, target)) = collision {
            self.velocity = [0.0; 3];
            if let Some(target) = target.filter(|target| is_ultimate_shield(*target)) {
                self.phase = Phase::Finished;
                output.push(FlashEvent::UltimateShield {
                    position,
                    normal,
                    target,
                });
            } else {
                self.phase = Phase::Persisting {
                    remaining: PRIVATE_CONTACT_FUSE_SECONDS,
                    normal,
                };
                output.push(FlashEvent::Contact {
                    position,
                    normal,
                    target,
                });
            }
        } else if let Some((_, reason)) = terminal {
            match reason {
                Some(OutOfRange::MaxRange) => self.detonate(FlashDetonation::Range, None, output),
                Some(OutOfRange::OutsideBounds) => {
                    self.velocity = [0.0; 3];
                    self.phase = Phase::Finished;
                    output.push(FlashEvent::OutsideScene { position: end });
                }
                None => self.detonate(FlashDetonation::Expired, None, output),
            }
        } else if let Some(snapshot) = snapshot {
            self.velocity = snapshot.velocity;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FlashTarget {
    pub(crate) guid: u64,
    pub(crate) position: Vec3,
    /// The room has already checked alive state and combat permissions.
    pub(crate) eligible: bool,
}

/// Private 50-unit radius and scene line of sight; no unverified facing test.
pub(crate) fn select_flash_targets(
    center: Vec3,
    contact_normal: Option<Vec3>,
    source: u64,
    candidates: &[FlashTarget],
    geometry: &ArenaGeometry,
) -> Vec<u64> {
    // Offset only along a returned contact normal to avoid a self-hit against
    // the wall/floor triangle on which the projectile is resting.
    let sight_origin = contact_normal.map_or(center, |normal| {
        std::array::from_fn(|axis| center[axis] + normal[axis] * 0.1)
    });
    candidates
        .iter()
        .filter(|candidate| candidate.eligible && candidate.guid != source)
        .filter(|candidate| {
            let distance_sq = (0..3)
                .map(|axis| (candidate.position[axis] - center[axis]).powi(2))
                .sum::<f32>();
            distance_sq <= PRIVATE_FLASH_RADIUS.powi(2)
                && geometry.line_of_sight(sight_origin, candidate.position) == Some(true)
        })
        .map(|candidate| candidate.guid)
        .collect()
}


