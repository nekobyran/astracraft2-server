//! Server-authoritative munition simulation.
//!
//! This module is deliberately independent of `identity`/`arena`: it owns no
//! sockets, no player state and no product file. The integrator supplies a
//! [`SceneSweep`] implementation (the arena geometry already offers the same
//! segment/visibility query) and applies the emitted damage itself.
//!
//! Contract:
//!
//! - Every munition carries one [`MunitionOrigin`]: owner, team, weapon id and
//!   firing block id.
//! - Damage, speed, gravity, range, lifetime, blast radius, arming and guidance
//!   values come from the caller's [`MunitionSpec`]. This module never invents a
//!   damage number.
//! - Time advances in fixed steps only ([`MunitionEngine::step`]); `advance`
//!   subdivides wall-clock input into the same fixed steps.
//! - A munition settles exactly once: it leaves the live set on the step that
//!   produces its terminal event, so a repeated tick or a repeated client
//!   explosion report cannot settle it twice.
//!
                                                                                //! types); numerics are big-endian and `string`/`bytes` use the native ULEB128
//! length prefix, matching `fields.rs`. Values that the schema cannot express
//! (non-finite floats, empty action names, a zero emitter id) return
//! [`MunitionWireError`] instead of being fabricated.

use std::fmt;

/// Native coordinates are `float32` triples throughout the game protocol.
pub type Vec3 = [f32; 3];

pub type MunitionId = u64;

/// Game1020 `c_player_projectile_fire`.
pub const GAME_PROJECTILE_FIRE: u16 = 1020;
/// Game1037 `c_missile_fire`.
pub const GAME_MISSILE_FIRE: u16 = 1037;
/// Game349 `c_mine_explode`.
pub const GAME_MINE_EXPLODE: u16 = 349;
/// Game2176 `c_bomb_drone_explode`.
pub const GAME_BOMB_DRONE_EXPLODE: u16 = 2176;

const EPSILON: f32 = 1.0e-6;

#[inline]
fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale(a: Vec3, factor: f32) -> Vec3 {
    [a[0] * factor, a[1] * factor, a[2] * factor]
}

#[inline]
fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn length(a: Vec3) -> f32 {
    dot(a, a).sqrt()
}

fn normalized(a: Vec3) -> Option<Vec3> {
    let len = length(a);
    (len > EPSILON && len.is_finite()).then(|| scale(a, 1.0 / len))
}

fn finite(a: Vec3) -> bool {
    a.iter().all(|value| value.is_finite())
}

#[inline]
fn lerp(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    add(a, scale(sub(b, a), t))
}

/// Rotate `v` around a unit `axis` by `angle` (Rodrigues).
fn rotate(v: Vec3, axis: Vec3, angle: f32) -> Vec3 {
    let (sin, cos) = angle.sin_cos();
    add(
        add(scale(v, cos), scale(cross(axis, v), sin)),
        scale(axis, dot(axis, v) * (1.0 - cos)),
    )
}

/// Turn `current` towards `desired` by at most `max_turn` radians.
fn steer(current: Vec3, desired: Vec3, max_turn: f32) -> Vec3 {
    let angle = dot(current, desired).clamp(-1.0, 1.0).acos();
    if angle <= max_turn {
        return desired;
    }
    let axis = cross(current, desired);
    let axis = match normalized(axis) {
        Some(axis) => axis,
        // Exactly opposite headings have no unique plane; pick a stable one.
        None => {
            let fallback = if current[0].abs() < 0.9 {
                [1.0, 0.0, 0.0]
            } else {
                [0.0, 1.0, 0.0]
            };
            normalized(cross(current, fallback)).unwrap_or([0.0, 1.0, 0.0])
        }
    };
    rotate(current, axis, max_turn)
}

/// Owner/weapon/block/team attribution shared by every munition and event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MunitionOrigin {
    /// Player who fired (Game1020 `player_id`, Game1037 `player_id`).
    pub owner: u64,
    /// Team of the owner; used for friendly-fire filtering.
    pub team: u32,
    /// Weapon/skill id (base block type or `weapon_id`).
    pub weapon: u64,
    /// GUID of the firing block (Game1020 `weapon_id`, Game349/2176 `emitter_id`).
    pub block: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MunitionKind {
    /// Straight, gravity-free projectile (Game1020 emit body).
    LineProjectile,
    /// Gravity arc / mortar (`travel_barrel_*` style ballistic shot).
    MortarArc,
    /// Grenade with the arena's per-step velocity damping and shooter-relative range.
    Grenade,
    /// Static deployable that arms after a delay and triggers on proximity.
    Mine,
    /// Powered munition that steers towards a locked target (Game1037).
    Missile,
    /// Carrier that splits into bomblets at a fuse time.
    ClusterBomb,
    /// Deployed drone that detonates on arrival (Game2176).
    BombDrone,
}

impl MunitionKind {
    /// Kinds that translate through space; mines do not.
    pub fn moves(self) -> bool {
        !matches!(self, Self::Mine)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LineProjectile => "line_projectile",
            Self::MortarArc => "mortar_arc",
            Self::Grenade => "grenade",
            Self::Mine => "mine",
            Self::Missile => "missile",
            Self::ClusterBomb => "cluster_bomb",
            Self::BombDrone => "bomb_drone",
        }
    }
}

impl fmt::Display for MunitionKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Everything the engine needs to know about one shot, supplied by the caller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MunitionSpec {
    pub kind: MunitionKind,
    /// Damage per hit / per detonation, from the weapon configuration.
    pub damage: f32,
    pub speed: f32,
    /// Downward acceleration; `0.0` keeps the trajectory straight.
    pub gravity: f32,
    /// Maximum travelled distance; `0.0` disables the range limit.
    pub max_range: f32,
    /// Maximum lifetime; `0.0` disables expiry.
    pub lifetime: f32,
    /// Splash radius reported with `Exploded`; `0.0` means a direct hit only.
    pub blast_radius: f32,
    /// Mine arming delay.
    pub arm_delay: f32,
    /// Mine proximity trigger radius.
    pub trigger_radius: f32,
    /// Missile turn rate in radians per second; `0.0` flies straight.
    pub turn_rate: f32,
    /// Powered-body thrust and drag from the recovered `emit` row.
    pub thrust: f32,
    pub drag: f32,
    /// Powered-body mass; thrust is divided by it.
    pub mass: f32,
    /// Bomblet count for `ClusterBomb`.
    pub cluster_count: u32,
    /// Fuse time at which `ClusterBomb` splits.
    pub cluster_fuse: f32,
    /// Lateral bomblet spread, in native units.
    pub cluster_spread: f32,
    /// Whether this munition may damage its own team.
    pub friendly_fire: bool,
}

impl MunitionSpec {
    /// All-zero spec; callers override the fields their weapon actually has.
    pub const NONE: Self = Self {
        kind: MunitionKind::LineProjectile,
        damage: 0.0,
        speed: 0.0,
        gravity: 0.0,
        max_range: 0.0,
        lifetime: 0.0,
        blast_radius: 0.0,
        arm_delay: 0.0,
        trigger_radius: 0.0,
        turn_rate: 0.0,
        thrust: 0.0,
        drag: 0.0,
        mass: 0.0,
        cluster_count: 0,
        cluster_fuse: 0.0,
        cluster_spread: 0.0,
        friendly_fire: false,
    };
}

impl Default for MunitionSpec {
    fn default() -> Self {
        Self::NONE
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MunitionError {
    InvalidFixedStep(f32),
    InvalidDamage(f32),
    NonFinite(&'static str),
    NegativeConfig(&'static str),
    NonPositiveSpeed(f32),
    InvalidClusterCount,
    InvalidClusterFuse,
    InvalidAim,
    InvalidPosition,
}

impl fmt::Display for MunitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFixedStep(value) => {
                write!(formatter, "fixed step must be positive, got {value}")
            }
            Self::InvalidDamage(value) => {
                write!(
                    formatter,
                    "damage must be finite and non-negative, got {value}"
                )
            }
            Self::NonFinite(field) => write!(formatter, "{field} must be finite"),
            Self::NegativeConfig(field) => write!(formatter, "{field} must be non-negative"),
            Self::NonPositiveSpeed(value) => {
                write!(
                    formatter,
                    "moving munitions need a positive speed, got {value}"
                )
            }
            Self::InvalidClusterCount => {
                formatter.write_str("cluster munitions need at least one bomblet")
            }
            Self::InvalidClusterFuse => {
                formatter.write_str("cluster munitions need a positive fuse time")
            }
            Self::InvalidAim => formatter.write_str("aim direction is degenerate"),
            Self::InvalidPosition => formatter.write_str("spawn position must be finite"),
        }
    }
}

impl std::error::Error for MunitionError {}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub min: Vec3,
    pub max: Vec3,
}

impl Bounds {
    pub fn contains(&self, point: Vec3) -> bool {
        (0..3).all(|axis| point[axis] >= self.min[axis] && point[axis] <= self.max[axis])
    }
}

/// Identity of what a sweep segment reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SweepTarget {
    pub player: u64,
    pub team: u32,
    pub block: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SweepHit {
    /// Distance from the segment start.
    pub distance: f32,
    pub point: Vec3,
    pub normal: Vec3,
    /// `None` means static world geometry rather than a tank block.
    pub target: Option<SweepTarget>,
}

/// The scene queries the engine needs. `ArenaGeometry::line_of_sight` already
/// answers the same question for the arena; only the hit payload differs.
pub trait SceneSweep {
    /// First blocking hit along `from -> to`.
    fn sweep(&self, from: Vec3, to: Vec3) -> Option<SweepHit>;

    /// Highest solid surface below `at`, if the scene models ground.
    fn ground_height(&self, _at: Vec3) -> Option<f32> {
        None
    }

    /// Playable bounds; `None` disables the out-of-bounds check.
    fn bounds(&self) -> Option<Bounds> {
        None
    }

    /// Current position of a live target, used by homing missiles.
    fn target_position(&self, _player: u64) -> Option<Vec3> {
        None
    }

    /// Position of the firing tank even when the sweep ignores its hull.
    fn shooter_position(&self, player: u64) -> Option<Vec3> {
        self.target_position(player)
    }

    /// Nearest target within `radius`, used by armed mines. Return the nearest
    /// identity regardless of team: the engine filters friendly targets and
    /// keeps the mine armed.
    fn target_within(&self, _at: Vec3, _radius: f32) -> Option<SweepTarget> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutOfRange {
    /// Exceeded `MunitionSpec::max_range` for this munition's kind.
    MaxRange,
    /// Left `SceneSweep::bounds`.
    OutsideBounds,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MunitionEvent {
    Fired {
        id: MunitionId,
        kind: MunitionKind,
        origin: MunitionOrigin,
        point: Vec3,
    },
    /// A mine finished its arming delay.
    Armed {
        id: MunitionId,
        origin: MunitionOrigin,
        point: Vec3,
    },
    /// Direct contact. `target` is `None` for world geometry.
    Collision {
        id: MunitionId,
        origin: MunitionOrigin,
        point: Vec3,
        normal: Vec3,
        target: Option<SweepTarget>,
        damage: f32,
    },
    /// Touchdown point of a gravity munition (reported with `Exploded`).
    Landed {
        id: MunitionId,
        origin: MunitionOrigin,
        point: Vec3,
    },
    /// Area detonation; apply `damage` to non-owning teams inside `blast_radius`.
    Exploded {
        id: MunitionId,
        origin: MunitionOrigin,
        point: Vec3,
        blast_radius: f32,
        damage: f32,
    },
    /// Carrier split into bomblets, which are already live.
    Split {
        id: MunitionId,
        origin: MunitionOrigin,
        point: Vec3,
        children: Vec<MunitionId>,
    },
    OutOfRange {
        id: MunitionId,
        origin: MunitionOrigin,
        point: Vec3,
        reason: OutOfRange,
    },
    Expired {
        id: MunitionId,
        origin: MunitionOrigin,
        point: Vec3,
    },
}

impl MunitionEvent {
    pub fn id(&self) -> MunitionId {
        match self {
            Self::Fired { id, .. }
            | Self::Armed { id, .. }
            | Self::Collision { id, .. }
            | Self::Landed { id, .. }
            | Self::Exploded { id, .. }
            | Self::Split { id, .. }
            | Self::OutOfRange { id, .. }
            | Self::Expired { id, .. } => *id,
        }
    }

    pub fn origin(&self) -> MunitionOrigin {
        match self {
            Self::Fired { origin, .. }
            | Self::Armed { origin, .. }
            | Self::Collision { origin, .. }
            | Self::Landed { origin, .. }
            | Self::Exploded { origin, .. }
            | Self::Split { origin, .. }
            | Self::OutOfRange { origin, .. }
            | Self::Expired { origin, .. } => *origin,
        }
    }
}

/// Copyable view of a live munition for tests, admin output and replication.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MunitionSnapshot {
    pub id: MunitionId,
    pub kind: MunitionKind,
    pub origin: MunitionOrigin,
    pub position: Vec3,
    pub velocity: Vec3,
    pub age: f32,
    pub armed: bool,
    pub lock: Option<u64>,
}

#[derive(Clone, Debug)]
struct LiveMunition {
    id: MunitionId,
    origin: MunitionOrigin,
    spec: MunitionSpec,
    launch_position: Vec3,
    position: Vec3,
    velocity: Vec3,
    age: f32,
    travelled: f32,
    armed: bool,
    lock: Option<u64>,
}

impl LiveMunition {
    fn accepts(&self, target: &SweepTarget) -> bool {
        self.spec.friendly_fire || target.team != self.origin.team
    }
}

/// Fixed-step munition world.
pub struct MunitionEngine {
    fixed_dt: f32,
    carry: f32,
    next_id: MunitionId,
    live: Vec<LiveMunition>,
}

impl MunitionEngine {
    pub fn new(fixed_dt: f32) -> Result<Self, MunitionError> {
        if !fixed_dt.is_finite() || fixed_dt <= 0.0 {
            return Err(MunitionError::InvalidFixedStep(fixed_dt));
        }
        Ok(Self {
            fixed_dt,
            carry: 0.0,
            next_id: 1,
            live: Vec::new(),
        })
    }

    pub fn fixed_dt(&self) -> f32 {
        self.fixed_dt
    }

    pub fn live_count(&self) -> usize {
        self.live.len()
    }

    pub fn is_live(&self, id: MunitionId) -> bool {
        self.live.iter().any(|munition| munition.id == id)
    }

    pub fn snapshots(&self) -> impl Iterator<Item = MunitionSnapshot> + '_ {
        self.live.iter().map(|munition| MunitionSnapshot {
            id: munition.id,
            kind: munition.spec.kind,
            origin: munition.origin,
            position: munition.position,
            velocity: munition.velocity,
            age: munition.age,
            armed: munition.armed,
            lock: munition.lock,
        })
    }

    /// Spawn one munition. Returns the new id plus the `Fired` event so the
    /// caller can broadcast the launch frame immediately.
    pub fn fire(
        &mut self,
        origin: MunitionOrigin,
        spec: MunitionSpec,
        position: Vec3,
        aim: Vec3,
        lock: Option<u64>,
    ) -> Result<(MunitionId, MunitionEvent), MunitionError> {
        validate_spec(&spec)?;
        if !finite(position) {
            return Err(MunitionError::InvalidPosition);
        }
        let velocity = if spec.kind.moves() {
            let direction = normalized(aim).ok_or(MunitionError::InvalidAim)?;
            scale(direction, spec.speed)
        } else {
            [0.0; 3]
        };
        let id = self.next_id;
        self.next_id += 1;
        let event = MunitionEvent::Fired {
            id,
            kind: spec.kind,
            origin,
            point: position,
        };
        self.live.push(LiveMunition {
            id,
            origin,
            spec,
            launch_position: position,
            position,
            velocity,
            age: 0.0,
            travelled: 0.0,
            armed: false,
            lock,
        });
        Ok((id, event))
    }

    /// Advance exactly one fixed step.
    pub fn step(&mut self, scene: &dyn SceneSweep) -> Vec<MunitionEvent> {
        let mut events = Vec::new();
        let mut spawned = Vec::new();
        let mut live = std::mem::take(&mut self.live);
        let mut keep = Vec::with_capacity(live.len());
        for mut munition in live.drain(..) {
            let alive = Self::advance_live(
                &mut munition,
                self.fixed_dt,
                scene,
                &mut events,
                &mut self.next_id,
                &mut spawned,
            );
            if alive {
                keep.push(munition);
            }
        }
        keep.append(&mut spawned);
        self.live = keep;
        events
    }

    /// Subdivide `elapsed` into fixed steps.
    pub fn advance(&mut self, elapsed: f32, scene: &dyn SceneSweep) -> Vec<MunitionEvent> {
        let mut events = Vec::new();
        if !elapsed.is_finite() || elapsed <= 0.0 {
            return events;
        }
        self.carry += elapsed;
        while self.carry + EPSILON >= self.fixed_dt {
            self.carry -= self.fixed_dt;
            events.extend(self.step(scene));
        }
        events
    }

    /// Steer and thrust live bomb drones towards a caller-supplied target.
    ///
    /// `target` receives the drone origin, its current position and the
    /// recovered `max_distance` search radius. Only `BombDrone` bodies are
    /// touched; a drone with no target keeps its current heading.
    pub fn guide_bomb_drones(
        &mut self,
        target: impl Fn(MunitionOrigin, Vec3, f32) -> Option<Vec3>,
    ) {
        let dt = self.fixed_dt;
        for munition in &mut self.live {
            if munition.spec.kind != MunitionKind::BombDrone {
                continue;
            }
            let mut heading = normalized(munition.velocity).unwrap_or([0.0, 0.0, 1.0]);
            if let Some(goal) = target(munition.origin, munition.position, munition.spec.max_range)
                && let Some(desired) = normalized(sub(goal, munition.position))
            {
                heading = steer(heading, desired, munition.spec.turn_rate.max(0.0) * dt);
            }
            let speed = length(munition.velocity);
            let acceleration = if munition.spec.mass.is_finite() && munition.spec.mass > 0.0 {
                munition.spec.thrust.max(0.0) / munition.spec.mass
            } else {
                0.0
            };
            let retention = (1.0 - munition.spec.drag.max(0.0) * dt).clamp(0.0, 1.0);
            let speed = (speed + acceleration * dt) * retention;
            munition.velocity = scale(heading, speed);
        }
    }

    /// Settle a munition from an authoritative client report
    /// (Game3032 missile explode, Game349 mine explode). The second call for the
    /// same id returns `None`.
    pub fn detonate(&mut self, id: MunitionId) -> Option<MunitionEvent> {
        let index = self.live.iter().position(|munition| munition.id == id)?;
        let munition = self.live.remove(index);
        Some(MunitionEvent::Exploded {
            id,
            origin: munition.origin,
            point: munition.position,
            blast_radius: munition.spec.blast_radius,
            damage: munition.spec.damage,
        })
    }

    fn advance_live(
        munition: &mut LiveMunition,
        dt: f32,
        scene: &dyn SceneSweep,
        events: &mut Vec<MunitionEvent>,
        next_id: &mut MunitionId,
        spawned: &mut Vec<LiveMunition>,
    ) -> bool {
        munition.age += dt;
        if munition.spec.lifetime > 0.0 && munition.age > munition.spec.lifetime {
            events.push(MunitionEvent::Expired {
                id: munition.id,
                origin: munition.origin,
                point: munition.position,
            });
            return false;
        }

        if munition.spec.kind == MunitionKind::Mine {
            return Self::advance_mine(munition, scene, events);
        }

        if munition.spec.kind == MunitionKind::Missile
            && munition.spec.turn_rate > 0.0
            && let Some(lock) = munition.lock
            && let Some(target) = scene.target_position(lock)
            && let (Some(heading), Some(desired)) = (
                normalized(munition.velocity),
                normalized(sub(target, munition.position)),
            )
        {
            let steered = steer(heading, desired, munition.spec.turn_rate * dt);
            munition.velocity = scale(steered, munition.spec.speed);
        }

        if munition.spec.gravity > 0.0 {
            munition.velocity[1] -= munition.spec.gravity * dt;
        }
        if munition.spec.kind == MunitionKind::Grenade {
            const GRENADE_VELOCITY_RETENTION: f32 = 0.98;
            let reference_steps = dt * crate::arena::SCENE_PHYSICS_HZ as f32;
            munition.velocity = scale(
                munition.velocity,
                GRENADE_VELOCITY_RETENTION.powf(reference_steps),
            );
        }
        let from = munition.position;
        let to = add(from, scale(munition.velocity, dt));
        munition.position = to;
        let travelled = length(sub(to, from));
        munition.travelled += travelled;

        if munition.spec.kind == MunitionKind::ClusterBomb
            && munition.age >= munition.spec.cluster_fuse
        {
            let children = Self::split(munition, next_id, spawned);
            events.push(MunitionEvent::Split {
                id: munition.id,
                origin: munition.origin,
                point: to,
                children,
            });
            return false;
        }

        if let Some(hit) = scene.sweep(from, to) {
            let friendly = hit
                .target
                .as_ref()
                .is_some_and(|target| !munition.accepts(target));
            if !friendly {
                let point = hit.point;
                events.push(MunitionEvent::Collision {
                    id: munition.id,
                    origin: munition.origin,
                    point,
                    normal: hit.normal,
                    target: hit.target,
                    damage: munition.spec.damage,
                });
                // A gravity munition that reached world geometry reports its
                // touchdown point; a tank hit already has a collision point.
                if hit.target.is_none() && munition.spec.gravity > 0.0 {
                    events.push(MunitionEvent::Landed {
                        id: munition.id,
                        origin: munition.origin,
                        point,
                    });
                }
                // A straight projectile only has an area effect when its
                // configuration gives it one; arcs and missiles always do.
                if munition.spec.kind != MunitionKind::LineProjectile
                    || munition.spec.blast_radius > 0.0
                {
                    Self::explode(munition, point, events);
                }
                return false;
            }
        } else if munition.spec.gravity > 0.0
            && let Some(ground) = scene.ground_height(to)
            && to[1] <= ground
            && from[1] > ground
        {
            let span = from[1] - to[1];
            let ratio = if span.abs() > EPSILON {
                ((from[1] - ground) / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let point = [lerp(from, to, ratio)[0], ground, lerp(from, to, ratio)[2]];
            munition.position = point;
            events.push(MunitionEvent::Landed {
                id: munition.id,
                origin: munition.origin,
                point,
            });
            Self::explode(munition, point, events);
            return false;
        }

        if let Some(bounds) = scene.bounds()
            && !bounds.contains(to)
        {
            events.push(MunitionEvent::OutOfRange {
                id: munition.id,
                origin: munition.origin,
                point: to,
                reason: OutOfRange::OutsideBounds,
            });
            return false;
        }

        let range_distance = if munition.spec.kind == MunitionKind::Grenade {
            let shooter = scene
                .shooter_position(munition.origin.owner)
                .unwrap_or(munition.launch_position);
            (to[0] - shooter[0]).hypot(to[2] - shooter[2])
        } else {
            munition.travelled
        };
        if munition.spec.max_range > 0.0 && range_distance > munition.spec.max_range {
            events.push(MunitionEvent::OutOfRange {
                id: munition.id,
                origin: munition.origin,
                point: to,
                reason: OutOfRange::MaxRange,
            });
            return false;
        }

        true
    }

    fn advance_mine(
        munition: &mut LiveMunition,
        scene: &dyn SceneSweep,
        events: &mut Vec<MunitionEvent>,
    ) -> bool {
        if !munition.armed {
            if munition.age >= munition.spec.arm_delay {
                munition.armed = true;
                events.push(MunitionEvent::Armed {
                    id: munition.id,
                    origin: munition.origin,
                    point: munition.position,
                });
            }
            return true;
        }
        let Some(target) = scene.target_within(munition.position, munition.spec.trigger_radius)
        else {
            return true;
        };
        if !munition.accepts(&target) {
            return true;
        }
        let point = munition.position;
        Self::explode(munition, point, events);
        false
    }

    fn explode(munition: &LiveMunition, point: Vec3, events: &mut Vec<MunitionEvent>) {
        events.push(MunitionEvent::Exploded {
            id: munition.id,
            origin: munition.origin,
            point,
            blast_radius: munition.spec.blast_radius,
            damage: munition.spec.damage,
        });
    }

    /// Spawn bomblets that inherit origin and damage but fly as single bodies.
    fn split(
        munition: &LiveMunition,
        next_id: &mut MunitionId,
        spawned: &mut Vec<LiveMunition>,
    ) -> Vec<MunitionId> {
        let count = munition.spec.cluster_count;
        let kind = if munition.spec.gravity > 0.0 {
            MunitionKind::MortarArc
        } else {
            MunitionKind::LineProjectile
        };
        let child_spec = MunitionSpec {
            kind,
            cluster_count: 0,
            cluster_fuse: 0.0,
            ..munition.spec
        };
        let heading = normalized(munition.velocity).unwrap_or([0.0, 0.0, 1.0]);
        let mut children = Vec::with_capacity(count as usize);
        for index in 0..count {
            // Spread bomblets across a fan around the carrier heading.
            let offset = if count > 1 {
                (index as f32 / (count - 1) as f32 - 0.5) * 2.0
            } else {
                0.0
            };
            let mut aim = heading;
            aim[0] += offset * munition.spec.cluster_spread;
            aim[2] += offset * munition.spec.cluster_spread;
            let velocity = normalized(aim).unwrap_or(heading);
            let id = *next_id;
            *next_id += 1;
            let position = add(
                munition.position,
                [offset * munition.spec.cluster_spread, 0.0, 0.0],
            );
            spawned.push(LiveMunition {
                id,
                origin: munition.origin,
                spec: child_spec,
                launch_position: position,
                position,
                velocity: scale(velocity, munition.spec.speed),
                age: 0.0,
                travelled: 0.0,
                armed: false,
                lock: munition.lock,
            });
            children.push(id);
        }
        children
    }
}

fn validate_spec(spec: &MunitionSpec) -> Result<(), MunitionError> {
    if !spec.damage.is_finite() || spec.damage < 0.0 {
        return Err(MunitionError::InvalidDamage(spec.damage));
    }
    for (name, value) in [
        ("speed", spec.speed),
        ("gravity", spec.gravity),
        ("max_range", spec.max_range),
        ("lifetime", spec.lifetime),
        ("blast_radius", spec.blast_radius),
        ("arm_delay", spec.arm_delay),
        ("trigger_radius", spec.trigger_radius),
        ("turn_rate", spec.turn_rate),
        ("cluster_fuse", spec.cluster_fuse),
        ("cluster_spread", spec.cluster_spread),
    ] {
        if !value.is_finite() {
            return Err(MunitionError::NonFinite(name));
        }
        if value < 0.0 {
            return Err(MunitionError::NegativeConfig(name));
        }
    }
    if spec.kind.moves() && spec.speed <= 0.0 {
        return Err(MunitionError::NonPositiveSpeed(spec.speed));
    }
    if spec.kind == MunitionKind::ClusterBomb {
        if spec.cluster_count == 0 {
            return Err(MunitionError::InvalidClusterCount);
        }
        if spec.cluster_fuse <= 0.0 {
            return Err(MunitionError::InvalidClusterFuse);
        }
    }
    Ok(())
}

/// Why a frame could not be encoded from the given values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MunitionWireError {
    /// The schema field is required by the native client but was empty.
    EmptyAction(&'static str),
    /// A float field was NaN or infinite.
    NonFinite(&'static str),
    /// Game349/2176 need a real firing block; zero is not one.
    UnknownEmitter,
    /// A string or byte field exceeds the native ULEB32 length limit.
    FieldTooLong(&'static str),
}

impl fmt::Display for MunitionWireError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyAction(field) => write!(formatter, "{field} must not be empty"),
            Self::NonFinite(field) => write!(formatter, "{field} must be finite"),
            Self::UnknownEmitter => formatter.write_str("emitter_id must be a real block guid"),
            Self::FieldTooLong(field) => {
                write!(formatter, "{field} exceeds the native length limit")
            }
        }
    }
}

impl std::error::Error for MunitionWireError {}

/// Game1020 `c_player_projectile_fire`
/// `{player_id:u64, weapon_type:u64, action_id:string, weapon_id:u64,
///   relative_pos:vector3, position:vector3, impulse:vector3}`.
///
/// `action_id` must be the `emit_*` action of the weapon: the native client
/// builds the projectile body from that action row.
pub fn encode_projectile_fire(
    player_id: u64,
    weapon_type: u64,
    action_id: &str,
    weapon_id: u64,
    relative_pos: Vec3,
    position: Vec3,
    impulse: Vec3,
) -> Result<Vec<u8>, MunitionWireError> {
    if action_id.is_empty() {
        return Err(MunitionWireError::EmptyAction("action_id"));
    }
    for (name, value) in [
        ("relative_pos", relative_pos),
        ("position", position),
        ("impulse", impulse),
    ] {
        if !finite(value) {
            return Err(MunitionWireError::NonFinite(name));
        }
    }
    let mut out = codec::message_id(GAME_PROJECTILE_FIRE);
    out.extend(codec::u64(player_id));
    out.extend(codec::u64(weapon_type));
    out.extend(codec::string("action_id", action_id)?);
    out.extend(codec::u64(weapon_id));
    out.extend(codec::vector3(relative_pos));
    out.extend(codec::vector3(position));
    out.extend(codec::vector3(impulse));
    Ok(out)
}

/// Game1037 `c_missile_fire`
/// `{player_id:u64, bullet_id:u64, weapon_id:u64, weapon_type:u64,
///   action_type:string, pos:vector3, rot:rotation, action_obj_str:bytes}`.
pub fn encode_missile_fire(
    player_id: u64,
    bullet_id: u64,
    weapon_id: u64,
    weapon_type: u64,
    action_type: &str,
    pos: Vec3,
    rot: [f32; 4],
    action_obj_str: &[u8],
) -> Result<Vec<u8>, MunitionWireError> {
    if action_type.is_empty() {
        return Err(MunitionWireError::EmptyAction("action_type"));
    }
    if !finite(pos) {
        return Err(MunitionWireError::NonFinite("pos"));
    }
    if !rot.iter().all(|value| value.is_finite()) {
        return Err(MunitionWireError::NonFinite("rot"));
    }
    let mut out = codec::message_id(GAME_MISSILE_FIRE);
    out.extend(codec::u64(player_id));
    out.extend(codec::u64(bullet_id));
    out.extend(codec::u64(weapon_id));
    out.extend(codec::u64(weapon_type));
    out.extend(codec::string("action_type", action_type)?);
    out.extend(codec::vector3(pos));
    out.extend(codec::rotation(rot));
    out.extend(codec::bytes("action_obj_str", action_obj_str)?);
    Ok(out)
}

/// Game349 `c_mine_explode { emitter_id:u64 }`.
pub fn encode_mine_explode(emitter_id: u64) -> Result<Vec<u8>, MunitionWireError> {
    if emitter_id == 0 {
        return Err(MunitionWireError::UnknownEmitter);
    }
    let mut out = codec::message_id(GAME_MINE_EXPLODE);
    out.extend(codec::u64(emitter_id));
    Ok(out)
}

/// Game2176 `c_bomb_drone_explode { emitter_id:u64, position:vector3 }`.
pub fn encode_bomb_drone_explode(
    emitter_id: u64,
    position: Vec3,
) -> Result<Vec<u8>, MunitionWireError> {
    if emitter_id == 0 {
        return Err(MunitionWireError::UnknownEmitter);
    }
    if !finite(position) {
        return Err(MunitionWireError::NonFinite("position"));
    }
    let mut out = codec::message_id(GAME_BOMB_DRONE_EXPLODE);
    out.extend(codec::u64(emitter_id));
    out.extend(codec::vector3(position));
    Ok(out)
}

/// Native field layout, kept private so the public surface stays the frames.
mod codec {
    use super::MunitionWireError;

    /// Declared length limit for `bytes` in `fields.rs`.
    const MAX_BYTES: usize = 0x10_0000;
    /// Signed 31-bit native limit for `string` lengths.
    const MAX_STRING: usize = 0x7fff_ffff;

    pub fn message_id(id: u16) -> Vec<u8> {
        match id {
            0..=255 => vec![id as u8],
            _ => {
                let bytes = id.to_be_bytes();
                vec![0, bytes[0], bytes[1]]
            }
        }
    }

    pub fn u64(value: u64) -> Vec<u8> {
        value.to_be_bytes().to_vec()
    }

    pub fn vector3(value: [f32; 3]) -> Vec<u8> {
        value.into_iter().flat_map(f32::to_be_bytes).collect()
    }

    pub fn rotation(value: [f32; 4]) -> Vec<u8> {
        value.into_iter().flat_map(f32::to_be_bytes).collect()
    }

    pub fn uleb32(mut value: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(4);
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return out;
            }
        }
    }

    /// `<uleb32 strlen+1><bytes><0x00>`, truncated at an embedded NUL.
    pub fn string(field: &'static str, value: &str) -> Result<Vec<u8>, MunitionWireError> {
        let bytes = value.as_bytes();
        let end = bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(bytes.len());
        let declared = end + 1;
        if declared > MAX_STRING {
            return Err(MunitionWireError::FieldTooLong(field));
        }
        let mut out = uleb32(declared);
        out.extend_from_slice(&bytes[..end]);
        out.push(0);
        Ok(out)
    }

    pub fn bytes(field: &'static str, value: &[u8]) -> Result<Vec<u8>, MunitionWireError> {
        if value.len() >= MAX_BYTES {
            return Err(MunitionWireError::FieldTooLong(field));
        }
        let mut out = uleb32(value.len());
        out.extend_from_slice(value);
        Ok(out)
    }
}
