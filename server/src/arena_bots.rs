//! Private-server arena bot actors.
//!
//! This module owns the runtime state that `bot_ai::BotPolicy` deliberately
//! does not: an independent tank entity GUID allocated by the arena, the
//! already-instantiated blueprint (scene block GUIDs already assigned), the
//! authoritative pose snapshot, per-weapon external readiness and the
//! Hercules activation state.
//!
//! Boundaries kept deliberately explicit:
//!
//! * Bot identity is a scene entity GUID. Nothing here reads or invents a
//!   `players::PlayerId`, a SQLite account or a login ticket.
//! * Line of sight and motion collision are mandatory external inputs through
//!   `BotWorld`; there is no all-clear default implementation.
//! * A `None` motion resolution means no valid collision result exists for the
//!   proposed pose. It is not proof of a wall hit: the actor makes no
//!   positional progress, keeps its real pose and contact state, zeroes
//!   velocity and still advances `frame_cnt` itself (the resolver's frame
//!   never overwrites it).
//! * Production movement has exactly one path: desired velocity is approached
//!   through acceleration/braking and lateral grip, yaw through angular
//!   acceleration, and both are integrated into the pose every tick. The old
//!   direct-velocity drive survives only under `cfg(test)` as a baseline.
//! * Weapons are selected by external `BotWeaponSpec` block type, then bound to
//!   every matching instantiated block GUID. The internal slot is only the
//!   policy's index; it is never a wire skill id. `cooldown_seconds == None`
//!   defers entirely to the external readiness and is never treated as
//!   "already cooled down".
//! * Hercules keeps the original `HerculesJetConfig` and the equipped block
//!   GUID. `duration` is a frame count. Activation happens once per launch;
//!   the actor stays active until the external real stop/cooldown calls
//!   `jet_stopped`.
//! * `may_act` is the real per-tick room/combat permission. It is combined
//!   with the actor's own alive state; when false the actor tracks enemies but
//!   proposes no movement, fire or force.
//! * `BotRoster` is the single container the room owns. It is keyed by the
//!   actor's entity GUID and hands actors back on removal so the caller can
//!   cancel their active server forces. No account or ticket state lives here.
//!
//! The tests below lock the runtime contract.

use std::collections::BTreeMap;

use crate::arena_bot_runtime::jet_local_directions;
use crate::bot_ai::{
    AbilityView, AccuracyMetrics, BotCommand, BotConfig, BotPolicy, CombatPermission, EnemyTrack,
    EquippedJet, HerculesCatalog, HerculesJetConfig, JetLaunchBridge, LaunchJet, ProjectileSpec,
    ShotId, Vec3, WeaponView, encode_jet_launch_bridge, encode_skill_fuel_update_365,
};
use crate::client_gameplay::ClientSnapshot;
use crate::fields::{self, FieldError};
use crate::trial_messages::{BlueprintData, TankUpdateSource};
use crate::wheel_catalog::WheelSpec;
use crate::wire;

/// Private-server motion tuning. Every distance is already in scene world
/// units and every speed/turn rate is an explicit spawn argument; this module
/// never reads a live tuning value or hard-codes one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotMotionConfig {
    /// Fixed server tick length in seconds.
    pub tick_dt: f32,
    /// Scene world units per second.
    pub speed: f32,
    /// Radians per second.
    pub turn_rate: f32,
}

/// Steering model selected for one robot. `Legacy` is the pre-upgrade direct
/// velocity assignment used only by the deterministic evaluation; it is not
/// compiled into the production server at all, so no live drive path can
/// bypass per-tick velocity and pose integration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BotDriveMode {
    #[cfg(test)]
    Legacy,
    #[default]
    Inertial,
}

/// Private-server drive tuning. Distances are scene world units and rates are
/// per second. The defaults are derived from `BotMotionConfig::speed` so a
/// caller that only supplies the original speed/turn values still receives
/// continuous acceleration, braking and damping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotDriveConfig {
    pub mode: BotDriveMode,
    /// Maximum change of horizontal speed per second.
    pub acceleration: f32,
    /// Maximum speed magnitude; the desired `BotMotionConfig::speed` may not
    /// exceed it.
    pub max_speed: f32,
    /// Deceleration used when the requested speed is below the current speed.
    pub braking: f32,
    /// Exponential velocity decay per second while no drive input exists.
    pub damping: f32,
    /// Yaw-rate change limit in radians per second squared. The original
    /// `turn_rate` is the hull's maximum angular velocity; this value models
    /// the time the drive needs to reach it. `6 * turn_rate` is a first-order
    /// servo response that reaches the cap in roughly 1/6 s, matching the
    /// recovered tank handling without introducing a new gameplay constant.
    pub angular_acceleration: f32,
    /// Exponential decay per second of velocity perpendicular to the hull.
    /// 8.0 /s is the inverse of a 125 ms side-slip settling time, matching the
    /// rubber-track lateral friction observed in the recovered hull response.
    pub lateral_grip: f32,
    /// Maximum pitch change per second while the collision layer reports
    /// ground contact. Derived as half the recovered hull turn rate so a tank
    /// settles onto a slope smoothly instead of snapping upright.
    pub slope_alignment: f32,
    /// Exponential decay per second of externally applied horizontal
    /// momentum (jet thrust, impacts) after the last force ends. 3.0 /s
    /// settles ~95% of knockback in one second, derived from the recovered
    /// 100 mass unit hull and its track friction.
    pub knockback_recovery: f32,
    /// Fraction of tangential momentum retained after a collision. 0.55 keeps
    /// the body sliding along cover instead of stopping dead, while the
    /// remaining 45% is absorbed by the hull and tracks.
    pub impact_retention: f32,
    /// Other robots inside this planar radius produce lateral avoidance.
    pub avoidance_radius: f32,
    /// Avoidance weight relative to the desired drive speed.
    pub avoidance_gain: f32,
    /// Distance to the preferred band over which the approach speed is eased.
    pub arrival_radius: f32,
}

impl BotDriveConfig {
    pub fn for_motion(motion: BotMotionConfig) -> Self {
        let speed = motion.speed.max(0.0);
        Self {
            mode: BotDriveMode::Inertial,
            // 3/s and 6/s are first-order throttle/brake responses: full
            // speed in ~1/3 s and a full stop in ~1/6 s. They are expressed
            // relative to the recovered hull speed so scene-unit scaling stays
            // linear instead of introducing a second magic speed constant.
            acceleration: (speed * 3.0).max(0.001),
            max_speed: speed,
            braking: (speed * 6.0).max(0.001),
            // 2.5 /s is a 0.4 s rolling-resistance time constant, independent
            // of engine throttle and applied only after drive input ceases.
            damping: 2.5,
            angular_acceleration: (motion.turn_rate * 6.0).max(0.001),
            lateral_grip: 8.0,
            slope_alignment: (motion.turn_rate * 0.5).max(0.001),
            knockback_recovery: 3.0,
            impact_retention: 0.55,
            // Two hull diameters of separation keeps the squad from occupying
            // the same swept volume while still allowing the 90% aim band.
            avoidance_radius: 22.0,
            avoidance_gain: 0.15,
            // Half of the default 18-unit firing band: the last 8 units ease
            // the approach instead of arriving at full throttle and reversing.
            arrival_radius: 8.0,
        }
    }


}

/// One wheel/track/leg row reduced to the units the authoritative bot drive
/// integrates. `info_wheel` lengths use the client's `TANK_LEN_SCALE` of 10,
/// so every radius, torque and suspension value is converted once here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelDriveTuning {
    pub speed: f32,
    pub acceleration: f32,
    pub braking: f32,
    pub turn_rate: f32,
    pub lateral_grip: f32,
    pub contacts: usize,
    pub is_track: bool,
    pub is_leg: bool,
}

pub const WHEEL_SCENE_SCALE: f32 = 10.0;
const WHEEL_TRACTION_GRAVITY: f32 = 98.1;

/// Derive the private-server drive envelope from the recovered row.
///
/// The original table is expressed per wheel module: `max_rpm` sets the
/// unloaded surface speed, `max_torque / radius` is the available thrust, and
/// `grip_long` caps that thrust by the tyre contact patch. Tracks add their
/// differential steering authority, while legs use the same steering terms
/// without the track multiplier.
pub fn wheel_drive_tuning(spec: &WheelSpec, mass: f32, contacts: usize) -> WheelDriveTuning {
    let contacts = contacts.max(1);
    let count = contacts as f32;
    let mass = mass.max(1.0);
    let radius = spec.radius.max(0.01);
    let speed = radius * spec.max_rpm.max(0.0) * std::f32::consts::TAU / 60.0 * WHEEL_SCENE_SCALE;
    let thrust = spec.max_torque.max(0.0) * WHEEL_SCENE_SCALE / radius * count;
    let traction = spec.grip_long.max(0.1) * WHEEL_TRACTION_GRAVITY * count;
    let acceleration = (thrust / mass).min(traction).max(0.1);
    let brake_thrust = spec.passive_brake_max_torque.max(0.0) * WHEEL_SCENE_SCALE / radius * count;
    let braking = (brake_thrust / mass).min(traction * 1.5).max(acceleration);
    let steer = spec.steer_angle_max.max(0.0).to_radians()
        * spec.steer_speed.max(0.0)
        * spec.turn_on_spot_power.max(0.0);
    let turn_rate = if spec.is_track {
        steer * (1.0 + spec.drive_turn_differential.max(0.0))
    } else {
        steer
    }
    .clamp(0.1, 8.0);
    WheelDriveTuning {
        speed,
        acceleration,
        braking,
        turn_rate,
        lateral_grip: (spec.grip_lat.max(0.1) * 2.0).max(0.1),
        contacts,
        is_track: spec.is_track,
        is_leg: spec.is_leg,
    }
}

impl BotDriveConfig {
    /// Apply the recovered wheel/track/leg row instead of the uniform
    /// speed-derived fallback. Mass and contact count are the surviving
    /// modules, so losing a wheel lowers thrust and grip authority.
    pub fn for_wheel(
        spec: &WheelSpec,
        mass: f32,
        contacts: usize,
        motion: BotMotionConfig,
    ) -> Self {
        let tuning = wheel_drive_tuning(spec, mass, contacts);
        Self {
            mode: BotDriveMode::Inertial,
            acceleration: tuning.acceleration,
            max_speed: tuning.speed.max(motion.speed.max(0.0)),
            braking: tuning.braking,
            damping: 2.5,
            angular_acceleration: (tuning.turn_rate * 6.0).max(0.001),
            lateral_grip: tuning.lateral_grip,
            // Mechanical feet keep their contact-derived upright stance. The
            // generic wheel hull pitch makes the capture car roll over.
            slope_alignment: if tuning.is_leg {
                0.0
            } else {
                (tuning.turn_rate * 0.5).max(0.001)
            },
            knockback_recovery: 3.0,
            impact_retention: if tuning.is_track {
                0.72
            } else if tuning.is_leg {
                0.55
            } else {
                0.62
            },
            avoidance_radius: 22.0,
            avoidance_gain: 0.15,
            arrival_radius: 8.0,
        }
    }
}

/// One equipped weapon kind handed in by the real combat/equipment layer.
/// The blueprint is instantiated once per bot, so the caller names the block
/// type and the actor binds every matching scene block GUID itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotWeaponSpec {
    pub block_type: u32,
    /// Already converted to scene world units from real consumer evidence.
    /// A catalog `max_distance` value must not be passed through unchanged.
    pub range: f32,
    /// Real cooldown converted to seconds. `None` means the consumer value is
    /// unknown, so only the per-tick external readiness decides.
    pub cooldown_seconds: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BotWeaponReady {
    pub block_guid: u64,
    pub ready: bool,
}

/// Per-tick jet readiness plus the `force_id` the scene already allocated for
/// this launch. The actor never allocates one itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BotJetReady {
    pub block_guid: u64,
    pub ready: bool,
    pub force_id: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotEnemy {
    pub guid: u64,
    pub position: Vec3,
    pub hit_radius: f32,
    pub collision: crate::arena_geometry::CollisionBounds,
    pub alive: bool,
}

impl From<BotEnemy> for EnemyTrack {
    fn from(enemy: BotEnemy) -> Self {
        Self {
            guid: enemy.guid,
            position: enemy.position,
            hit_radius: enemy.hit_radius,
            alive: enemy.alive,
            ..Self::default()
        }
    }
}

/// Mandatory real match inputs. The room supplies both from its own collision
/// world; there is no all-clear implementation here.
pub trait BotWorld {
    /// `None` means the visibility result is unknown and must not fire.
    fn line_of_sight(&mut self, actor: u64, target: u64) -> Option<bool>;

    /// Resolve a proposed pose for `actor`. `None` means no valid collision
    /// result exists, so the actor does not advance its position.
    fn resolve_motion(
        &mut self,
        actor: u64,
        from: &ClientSnapshot,
        proposed: &ClientSnapshot,
    ) -> Option<ClientSnapshot>;
}

/// A fire intent the main line turns into the original `3041` body. Every id
/// is real: the tank GUID, the instantiated weapon block GUID and the policy's
/// shot correlation id.
///
/// This is a proposal, not a launched or hit shot. It was computed from the
/// pre-movement snapshot, so the main line must re-run the real ray/trajectory
/// check from the final accepted pose and call `accept_fire` only when that
/// actual launch is accepted. Old visibility is never hit evidence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotFireIntent {
    pub shot_id: ShotId,
    pub tank_guid: u64,
    pub block_guid: u64,
    pub target_guid: u64,
    pub aim_point: Vec3,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BotTick {
    pub snapshot: ClientSnapshot,
    pub command: BotCommand,
    /// `Some` is this tick's unaccepted fire proposal; actual acceptance is a
    /// separate `accept_fire` step owned by the main line.
    pub fire: Option<BotFireIntent>,
    pub jet: Option<LaunchJet>,
}

/// Read-only view of one equipped Hercules jet and its active server force.
#[derive(Clone, Debug, PartialEq)]
pub struct BotJetState {
    pub equipped: EquippedJet,
    pub active_force: Option<LaunchJet>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BotSpawnError {
    WeaponBlockNotInPlan { block_type: u32 },
}

/// Room-supplied fields for Game540 `c_create_robot` (`robot_attr`).
///
/// `type_id` must be an explicit robot type chosen by the room; it is never
/// defaulted from a blueprint id (102/401), an NPC id or a weapon id.
/// `team_id`/`col_id`/`enable_master`/`enable_team` are the room's real team
/// and collision flags. There is deliberately no `Default`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BotRobotEntry {
    pub type_id: u32,
    /// `info_npc.DATA` template id. Zero keeps the recovered player-robot
    /// initialization path; a target dummy uses its real NPC row.
    pub npc_id: u64,
    pub team_id: u32,
    pub col_id: u32,
    pub enable_master: u8,
    pub enable_team: u8,
}

struct WeaponState {
    block_guid: u64,
    block_type: u32,
    range: f32,
    projectile: Option<ProjectileSpec>,
}

/// One cadence group on this tank. The actor itself is the tank key, so equal
/// block types share one interval without coupling different robots.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct WeaponRateGroup {
    cooldown_seconds: Option<f32>,
    cooldown_ticks: u32,
}

struct JetState {
    equipped: EquippedJet,
    active_force: Option<LaunchJet>,
}

pub struct BotActor {
    guid: u64,
    name: Vec<u8>,
    plan: BlueprintData,
    /// Blueprint mass sent with Game1000; the client builds the tank collision
    /// cells from this value, so it must match the server integration mass.
    mass: f32,
    snapshot: ClientSnapshot,
    alive: bool,
    policy: BotPolicy,
    motion: BotMotionConfig,
    drive: BotDriveConfig,
    leg_drive: Option<(f32, f32)>,
    /// Persistent horizontal velocity owned by the drive model. It is separate
    /// from the wire snapshot so external gravity/Hercules force integration can
    /// still hand the actor a corrected pose every tick.
    drive_velocity: [f32; 3],
    /// Persistent yaw rate. `BotMotionConfig::turn_rate` caps it and
    /// `BotDriveConfig::angular_acceleration` limits how quickly it changes.
    yaw_rate: f32,
    /// Ground-slope pitch and its rate, integrated from the collision layer's
    /// accepted vertical step. This keeps the hull aligned to terrain instead
    /// of forcing identity rotation every tick.
    tilt: f32,
    tilt_rate: f32,
    /// Collision feedback from the authoritative resolver. A blocked proposal
    /// produces a short tangential escape heading so the drive follows cover
    /// instead of spending its acceleration budget into the obstruction.
    escape_heading: Option<[f32; 2]>,
    escape_ticks: u8,
    escape_side: f32,
    weapons: Vec<WeaponState>,
    /// Keyed by the recovered weapon block type. Several instantiated muzzles
    /// of one weapon model are alternatives for the same firing button, so
    /// accepting one shot starts this group's interval for all of them.
    weapon_groups: BTreeMap<u32, WeaponRateGroup>,
    jets: Vec<JetState>,
    proposal: Option<BotFireIntent>,
    launch_proposal: Option<LaunchJet>,
    /// Scene-entrance plane the room pins this robot to. `None` keeps the
    /// world's own ground result.
    floor_y: Option<f32>,
    /// Leg-model hover clearance above `floor_y`. It is zero for wheeled
    /// hulls, so their floor clamp keeps the previous behaviour.
    hover_clearance: f32,
    /// Room objective the drive should close on while it stays outside
    /// `stop_radius`. Combat aiming still comes from the policy, so a bot can
    /// fight while occupying or reaching a repair kit.
    objective: Option<([f32; 3], f32)>,
    /// Speed fraction (0..1) for the objective. Baked navigation lowers it at
    /// real path corners and while closing on the final stop radius; straight
    /// merged waypoints keep full throttle instead of stopping per grid cell.
    objective_speed: f32,
}

impl BotActor {
    /// Spawn one bot from an arena-allocated tank entity GUID and an
    /// already-instantiated blueprint (`plan[].id` are the scene block GUIDs).
    /// Weapon ranges, `BotConfig` distances and `motion` values must already
    /// be in scene world units.
    pub fn spawn(
        guid: u64,
        plan: BlueprintData,
        catalog: &HerculesCatalog,
        initial: ClientSnapshot,
        config: BotConfig,
        motion: BotMotionConfig,
        weapons: Vec<BotWeaponSpec>,
    ) -> Result<Self, BotSpawnError> {
        let mut states = Vec::with_capacity(weapons.len());
        let mut weapon_groups = BTreeMap::new();
        for weapon in weapons {
            let mut found = false;
            for block in plan
                .plan
                .iter()
                .filter(|block| block.block_type == weapon.block_type)
            {
                found = true;
                if !states
                    .iter()
                    .any(|state: &WeaponState| state.block_guid == block.id)
                {
                    states.push(WeaponState {
                        block_guid: block.id,
                        block_type: block.block_type,
                        range: weapon.range,
                        projectile: projectile_spec(block.block_type),
                    });
                    weapon_groups
                        .entry(block.block_type)
                        .or_insert(WeaponRateGroup {
                            cooldown_seconds: weapon.cooldown_seconds,
                            cooldown_ticks: 0,
                        });
                }
            }
            if !found {
                return Err(BotSpawnError::WeaponBlockNotInPlan {
                    block_type: weapon.block_type,
                });
            }
        }
        let jets = catalog
            .equipped_jets(&plan)
            .into_iter()
            .map(|equipped| JetState {
                equipped,
                active_force: None,
            })
            .collect();
        Ok(Self {
            guid,
            name: "陪练机器人".as_bytes().to_vec(),
            plan,
            mass: crate::arena_messages::ARENA_TANK_MASS,
            snapshot: initial,
            alive: true,
            policy: BotPolicy::new(config, catalog.clone()),
            motion,
            drive: BotDriveConfig::for_motion(motion),
            leg_drive: None,
            drive_velocity: [0.0; 3],
            yaw_rate: 0.0,
            tilt: 0.0,
            tilt_rate: 0.0,
            escape_heading: None,
            escape_ticks: 0,
            // Chosen on the first real contact from the incoming momentum,
            // then held for the rest of the life so repeated contact with the
            // same cover cannot flip-flop between sides.
            escape_side: 0.0,
            weapons: states,
            weapon_groups,
            jets,
            proposal: None,
            launch_proposal: None,
            floor_y: None,
            hover_clearance: 0.0,
            objective: None,
            objective_speed: 1.0,
        })
    }

    pub fn guid(&self) -> u64 {
        self.guid
    }

    pub fn blueprint(&self) -> &BlueprintData {
        &self.plan
    }

    /// World-space hull forward from the accepted pose yaw.
    pub fn forward(&self) -> Vec3 {
        let yaw = quaternion_yaw(self.snapshot.rotation);
        Vec3::new(yaw.sin(), 0.0, yaw.cos())
    }

    /// World-space normal of the front-facing physical shield block, recovered
    /// from `info_block`: 7020/7021/7022 are the `海王盾` shield modules whose
    /// model family is `block_common_shield_121`. `None` means the blueprint
    /// has no forward-facing shield.
    pub fn shield_normal(&self) -> Option<Vec3> {
        let yaw = quaternion_yaw(self.snapshot.rotation);
        let directions = jet_local_directions();
        let mut best: Option<Vec3> = None;
        for block in &self.plan.plan {
            if !is_shield_block(block.block_type) {
                continue;
            }
            let Some(local) = directions.get(&block.rotation) else {
                continue;
            };
            if local[2] <= 0.5 {
                continue;
            }
            let world = rotate_yaw(Vec3::new(local[0], 0.0, local[2]), yaw);
            if best.is_none_or(|current| world.dot(current) < 0.99) {
                best = Some(world);
            }
        }
        best
    }

    /// Override the drive model. Production uses `BotDriveConfig::for_motion`;
    /// the deterministic evaluation uses `BotDriveConfig::legacy` as baseline.
    pub fn set_drive(&mut self, drive: BotDriveConfig) {
        self.drive = drive;
    }

    /// Restrict the existing ground drive by the surviving leg modules.
    pub fn set_leg_drive(&mut self, limits: Option<(f32, f32)>) {
        self.leg_drive = limits;
    }

    pub fn drive(&self) -> BotDriveConfig {
        self.drive
    }

    pub fn drive_velocity(&self) -> [f32; 3] {
        self.drive_velocity
    }

    /// Sum of planar repulsion from other live robots inside the avoidance
    /// radius. The current target is excluded so the policy can still close to
    /// its preferred firing band.
    fn avoidance_velocity(
        &self,
        enemies: &[EnemyTrack],
        target: Option<u64>,
        from: &ClientSnapshot,
    ) -> [f32; 3] {
        #[cfg(test)]
        if self.drive.mode == BotDriveMode::Legacy {
            return [0.0; 3];
        }
        if self.drive.avoidance_radius <= 0.0 || self.drive.avoidance_gain <= 0.0 {
            return [0.0; 3];
        }
        let mut avoidance = [0.0; 3];
        for enemy in enemies.iter().filter(|enemy| enemy.alive) {
            if Some(enemy.guid) == target {
                continue;
            }
            let dx = from.pos[0] - enemy.position.x;
            let dz = from.pos[2] - enemy.position.z;
            let distance = (dx * dx + dz * dz).sqrt();
            if distance <= f32::EPSILON || distance >= self.drive.avoidance_radius {
                continue;
            }
            // Near-contact repulsion ramps up inside half the avoidance
            // radius. The normal gain alone is too weak once two hulls touch,
            // which let the sixth capture robot wedge behind a stopped pair.
            let proximity = (1.0 - distance / (self.drive.avoidance_radius * 0.5)).clamp(0.0, 1.0);
            let weight = (1.0 - distance / self.drive.avoidance_radius)
                * self.drive.avoidance_gain
                * self.motion.speed
                * (1.0 + 2.0 * proximity);
            avoidance[0] += dx / distance * weight;
            avoidance[2] += dz / distance * weight;
        }
        avoidance
    }

    /// One inertial drive step. Longitudinal and lateral velocity are handled
    /// separately so tracks can accelerate/brake along the hull while side-slip
    /// decays at `lateral_grip`. A final vector-delta clamp guarantees the
    /// visible speed never jumps by more than the active drive authority in a
    /// single server tick, including while turning.
    fn step_drive_velocity(
        &self,
        desired: [f32; 3],
        heading: [f32; 3],
        stopping: bool,
        speed: f32,
        dt: f32,
    ) -> [f32; 3] {
        if dt <= 0.0 {
            return self.drive_velocity;
        }
        let forward_axis = [heading[0], heading[2]];
        let lateral_axis = [heading[2], -heading[0]];
        let mut forward =
            self.drive_velocity[0] * forward_axis[0] + self.drive_velocity[2] * forward_axis[1];
        let mut lateral =
            self.drive_velocity[0] * lateral_axis[0] + self.drive_velocity[2] * lateral_axis[1];
        let desired_forward = desired[0] * forward_axis[0] + desired[2] * forward_axis[1];
        let desired_lateral = desired[0] * lateral_axis[0] + desired[2] * lateral_axis[1];
        let reducing =
            desired_forward.abs() + 1e-5 < forward.abs() || desired_forward * forward < 0.0;
        let acceleration = self.leg_drive.map_or(self.drive.acceleration, |limits| {
            self.drive.acceleration.min(limits.0)
        });
        let longitudinal_rate = if reducing {
            self.drive.braking
        } else {
            acceleration
        };
        forward = approach(forward, desired_forward, longitudinal_rate * dt);
        if desired_lateral.abs() > 1e-5 {
            lateral = approach(lateral, desired_lateral, acceleration * dt);
        } else {
            lateral *= (-self.drive.lateral_grip * dt).exp().clamp(0.0, 1.0);
        }
        let mut velocity = [
            forward_axis[0] * forward + lateral_axis[0] * lateral,
            0.0,
            forward_axis[1] * forward + lateral_axis[1] * lateral,
        ];
        if stopping {
            let decay = (-self.drive.damping * dt).exp().clamp(0.0, 1.0);
            velocity[0] *= decay;
            velocity[2] *= decay;
        }
        velocity = clamp_horizontal(velocity, self.drive.max_speed.max(speed));
        let max_delta = (if stopping {
            self.drive.braking
        } else {
            longitudinal_rate
        }) * dt;
        let delta = [
            velocity[0] - self.drive_velocity[0],
            0.0,
            velocity[2] - self.drive_velocity[2],
        ];
        let delta_length = (delta[0] * delta[0] + delta[2] * delta[2]).sqrt();
        if delta_length > max_delta && delta_length > f32::EPSILON {
            let scale = max_delta / delta_length;
            velocity[0] = self.drive_velocity[0] + delta[0] * scale;
            velocity[2] = self.drive_velocity[2] + delta[2] * scale;
        }
        velocity
    }

    pub fn remove_block(&mut self, block_guid: u64) {
        self.plan.plan.retain(|block| block.id != block_guid);
        // Repair can restore the weapon while its type is still cooling down.
        self.weapons
            .retain(|weapon| weapon.block_guid != block_guid);
        self.jets
            .retain(|jet| jet.equipped.block_guid != block_guid);
    }

    /// Rebuild the block map after a native repair. The accepted pose,
    /// velocity, yaw/tilt, floor pin, alive state, pending proposals and the
    /// active Hercules force identities are preserved. Weapon cooldowns and
    /// the room-owned fuel pool are not reset.
    pub fn restore_plan(
        &mut self,
        plan: BlueprintData,
        catalog: &HerculesCatalog,
        weapons: &[BotWeaponSpec],
    ) -> Result<(), BotSpawnError> {
        let previous_groups = self.weapon_groups.clone();
        let active: BTreeMap<u64, LaunchJet> = self
            .jets
            .iter()
            .filter_map(|jet| {
                jet.active_force
                    .map(|force| (jet.equipped.block_guid, force))
            })
            .collect();
        let mut states = Vec::with_capacity(weapons.len());
        let mut weapon_groups = BTreeMap::new();
        for weapon in weapons {
            let mut found = false;
            for block in plan
                .plan
                .iter()
                .filter(|block| block.block_type == weapon.block_type)
            {
                found = true;
                if !states
                    .iter()
                    .any(|state: &WeaponState| state.block_guid == block.id)
                {
                    states.push(WeaponState {
                        block_guid: block.id,
                        block_type: block.block_type,
                        range: weapon.range,
                        projectile: projectile_spec(weapon.block_type),
                    });
                    weapon_groups.entry(block.block_type).or_insert_with(|| {
                        previous_groups
                            .get(&block.block_type)
                            .copied()
                            .unwrap_or(WeaponRateGroup {
                                cooldown_seconds: weapon.cooldown_seconds,
                                cooldown_ticks: 0,
                            })
                    });
                }
            }
            if !found {
                return Err(BotSpawnError::WeaponBlockNotInPlan {
                    block_type: weapon.block_type,
                });
            }
        }
        self.jets = catalog
            .equipped_jets(&plan)
            .into_iter()
            .map(|equipped| JetState {
                active_force: active.get(&equipped.block_guid).copied(),
                equipped,
            })
            .collect();
        self.plan = plan;
        self.weapons = states;
        self.weapon_groups = weapon_groups;
        self.proposal = None;
        self.launch_proposal = None;
        Ok(())
    }

    /// Set the blueprint mass sent with Game1000. The arena runtime calls this
    /// right after spawn with the same mass its integration uses, so the
    /// client-side collision body and the server tick agree.
    pub fn set_mass(&mut self, mass: f32) {
        if mass.is_finite() && mass >= crate::arena_messages::ARENA_TANK_MASS {
            self.mass = mass;
        }
    }

    /// Set the leg model's hover clearance above the room floor. Skywalker
    /// legs keep the hull above the surface instead of pinning it to the
    /// scene plane; wheeled hulls pass zero and keep the old clamp.
    pub fn set_hover_clearance(&mut self, clearance: f32) {
        self.hover_clearance = if clearance.is_finite() {
            clearance.clamp(0.0, 64.0)
        } else {
            0.0
        };
    }

    pub fn hover_clearance(&self) -> f32 {
        self.hover_clearance
    }

    /// Hold the robot on the room's scene plane. The shared collision fixture
    /// only covers the infinite-arena floor pane, so any other scene group
    /// would otherwise drop the robot far below the visible ground.
    pub fn set_floor(&mut self, floor_y: f32) {
        if !floor_y.is_finite() {
            return;
        }
        self.floor_y = Some(floor_y);
        let clamp = floor_y + self.hover_clearance;
        if self.snapshot.pos[1] < clamp {
            self.snapshot.pos[1] = clamp;
            self.snapshot.velocity[1] = 0.0;
            self.snapshot.grounded = 1;
        }
    }

    pub fn floor(&self) -> Option<f32> {
        self.floor_y.map(|floor| floor + self.hover_clearance)
    }

    /// Raw room floor without the leg hover offset. Skywalker support probes
    /// compare real foot heights against this value, not the already raised
    /// clamp.
    pub fn scene_floor(&self) -> Option<f32> {
        self.floor_y
    }

    pub(crate) fn clear_floor(&mut self) {
        self.floor_y = None;
    }

    /// Room-owned movement objective (capture point or repair kit). `None`
    /// restores the policy's own combat movement.
    pub fn set_objective(&mut self, point: Option<[f32; 3]>, stop_radius: f32, speed_scale: f32) {
        self.objective = point
            .filter(|point| point.iter().all(|value| value.is_finite()))
            .map(|point| (point, stop_radius.max(0.0)));
        self.objective_speed = speed_scale.clamp(0.0, 1.0);
    }

    /// Place a freshly spawned robot on the scene profile's surface. Later
    /// ticks keep the same value as a floor clamp so the jet and gravity remain
    /// free to move the body vertically.
    pub fn snap_to_floor(&mut self, floor_y: f32) {
        if !floor_y.is_finite() {
            return;
        }
        self.snapshot.pos[1] = floor_y + self.hover_clearance;
        self.snapshot.velocity[1] = 0.0;
        self.snapshot.grounded = 1;
        self.snapshot.in_contact = 1;
        self.floor_y = Some(floor_y);
    }

    pub fn snapshot(&self) -> ClientSnapshot {
        self.snapshot
    }

    /// Restore upright orientation in the authoritative pose after repair.
    pub fn upright_after_repair(&mut self) {
        crate::client_gameplay::upright_snapshot(&mut self.snapshot);
        self.tilt = 0.0;
        self.tilt_rate = 0.0;
        self.yaw_rate = 0.0;
    }

    pub fn is_alive(&self) -> bool {
        self.alive
    }

    pub fn name(&self) -> &[u8] {
        &self.name
    }

    pub fn metrics(&self) -> AccuracyMetrics {
        self.policy.metrics()
    }

    pub fn jets(&self) -> Vec<BotJetState> {
        self.jets
            .iter()
            .map(|jet| BotJetState {
                equipped: jet.equipped.clone(),
                active_force: jet.active_force,
            })
            .collect()
    }

    pub fn jet_config(&self, block_guid: u64) -> Option<&HerculesJetConfig> {
        self.jets
            .iter()
            .find(|jet| jet.equipped.block_guid == block_guid)
            .map(|jet| &jet.equipped.config)
    }

    pub fn active_force(&self, block_guid: u64) -> Option<LaunchJet> {
        self.jets
            .iter()
            .find(|jet| jet.equipped.block_guid == block_guid)
            .and_then(|jet| jet.active_force)
    }

    /// Change the actor's alive state. Dying returns every active server force
    /// so the caller can cancel it immediately; already-pending shots stay in
    /// the policy and can still be resolved with their real outcome.
    pub fn set_alive(&mut self, alive: bool) -> Vec<LaunchJet> {
        if !alive && self.alive {
            self.alive = false;
            self.proposal = None;
            self.launch_proposal = None;
            let mut cancels = Vec::new();
            for jet in &mut self.jets {
                if let Some(force) = jet.active_force.take() {
                    cancels.push(force);
                }
            }
            return cancels;
        }
        self.alive = alive;
        Vec::new()
    }

    /// Advance one fixed server tick. `may_act` is the real room/combat gate and
    /// is combined with the actor's alive state before the policy runs.
    pub fn tick(
        &mut self,
        world: &mut dyn BotWorld,
        may_act: bool,
        enemies: &[BotEnemy],
        weapons: &[BotWeaponReady],
        jets: &[BotJetReady],
    ) -> BotTick {
        let tracks: Vec<EnemyTrack> = enemies.iter().copied().map(EnemyTrack::from).collect();
        self.tick_with_enemies(world, may_act, &tracks, weapons, jets)
    }

    /// Tick against the richer live-room enemy snapshot. Velocity, hull forward
    /// and the recovered shield normal come from the room, while this actor
    /// still owns line-of-sight resolution.
    pub fn tick_with_enemies(
        &mut self,
        world: &mut dyn BotWorld,
        may_act: bool,
        enemies: &[EnemyTrack],
        weapons: &[BotWeaponReady],
        jets: &[BotJetReady],
    ) -> BotTick {
        self.tick_with_stage_aim(world, may_act, enemies, weapons, jets, None)
    }

    pub(crate) fn tick_with_stage_aim(
        &mut self,
        world: &mut dyn BotWorld,
        may_act: bool,
        enemies: &[EnemyTrack],
        weapons: &[BotWeaponReady],
        jets: &[BotJetReady],
        stage_points: Option<&BTreeMap<u64, Vec<[f32; 3]>>>,
    ) -> BotTick {
        self.proposal = None;
        self.launch_proposal = None;
        for group in self.weapon_groups.values_mut() {
            group.cooldown_ticks = group.cooldown_ticks.saturating_sub(1);
        }

        let may_act = may_act && self.alive;

        let mut views: Vec<EnemyTrack> = Vec::with_capacity(enemies.len());
        for enemy in enemies.iter().filter(|enemy| enemy.alive) {
            let mut view = *enemy;
            view.alive = true;
            view.line_of_sight = false;
            views.push(view);
        }
        // Target selection never reads visibility, so the room resolves one
        // scene ray for the enemy this tick actually locks instead of one per
        // candidate. The full slice still feeds flanking, spacing and aim.
        let origin = Vec3::new(
            self.snapshot.pos[0],
            self.snapshot.pos[1],
            self.snapshot.pos[2],
        );
        let selected = self.policy.selected_target_index(&views, origin);
        if let Some(index) = selected {
            views[index].line_of_sight = world
                .line_of_sight(self.guid, views[index].guid)
                .unwrap_or(false);
        }

        let mut weapon_views: Vec<WeaponView> = self
            .weapons
            .iter()
            .enumerate()
            .map(|(slot, weapon)| WeaponView {
                slot: slot as u32,
                range: weapon.range,
                ready: self
                    .weapon_groups
                    .get(&weapon.block_type)
                    .is_some_and(|group| group.cooldown_ticks == 0)
                    && weapons
                        .iter()
                        .any(|external| external.block_guid == weapon.block_guid && external.ready),
                cooldown_seconds: self
                    .weapon_groups
                    .get(&weapon.block_type)
                    .and_then(|group| group.cooldown_seconds)
                    .unwrap_or(0.0),
                projectile: weapon.projectile,
            })
            .collect();

        // Only the stage-owned 61000 receives this map. Choose an actual live
        // block, independently for each real 1004021, without altering its 35
        // range or other weapons' target policy.
        let mut origins = stage_points.map(|_| vec![None; self.weapons.len()]).unwrap_or_default();
        let mut points = stage_points.map(|_| vec![None; self.weapons.len()]).unwrap_or_default();
        if let Some(stage_points) = stage_points {
            let targets = selected.and_then(|index| stage_points.get(&views[index].guid));
            for (index, weapon) in self.weapons.iter().enumerate() {
                if weapon.block_type != 1_004_021 {
                    continue;
                }
                let point = self.plan.plan.iter()
                    .find(|block| block.id == weapon.block_guid)
                    .and_then(|block| <[i16; 3]>::try_from(block.position.as_slice()).ok())
                    .map(|grid| crate::arena::volley::block_world_position(
                        self.snapshot, crate::arena::combat::grid_position_key(grid)));
                let Some(point) = point else {
                    weapon_views[index].ready = false;
                    continue;
                };
                origins[index] = Some(Vec3::new(point[0], point[1], point[2]));
                let nearest = targets.and_then(|targets| targets.iter().filter_map(|target| {
                    let d2 = (0..3).map(|i| (target[i] - point[i]).powi(2)).sum::<f32>();
                    (d2 > 1e-8 && d2 <= weapon.range * weapon.range)
                        .then_some((d2, *target))
                }).min_by(|a, b| a.0.total_cmp(&b.0)));
                if let Some((_, target)) = nearest {
                    points[index] = Some(Vec3::new(target[0], target[1], target[2]));
                } else {
                    weapon_views[index].ready = false;
                }
            }
        }

        let mut abilities = Vec::with_capacity(self.jets.len());
        for jet in &self.jets {
            let external = jets
                .iter()
                .find(|external| external.block_guid == jet.equipped.block_guid);
            let force_id = external.and_then(|external| external.force_id);
            let ready = external.map(|external| external.ready).unwrap_or(false)
                && force_id.is_some()
                && jet.active_force.is_none();
            abilities.push(AbilityView::from_equipped(
                jet.equipped.clone(),
                force_id,
                ready,
            ));
        }

        self.policy.set_tick_seconds(self.motion.tick_dt);
        let command = self.policy.tick_tracks_from(
            Vec3::new(
                self.snapshot.pos[0],
                self.snapshot.pos[1],
                self.snapshot.pos[2],
            ),
            &views,
            &weapon_views,
            &abilities,
            CombatPermission { may_act },
            stage_points.map(|_| origins.as_slice()),
            stage_points.map(|_| points.as_slice()),
        );
        let from = self.snapshot;
        let dt = self.motion.tick_dt.max(0.0);
        let mut proposed = from;
        proposed.frame_cnt = from.frame_cnt.wrapping_add(1);
        proposed.velocity = [0.0; 3];
        proposed.angular_velocity = [0.0; 3];
        let mut next_drive_velocity = [0.0; 3];
        let mut drive_request = [0.0; 3];
        let current_yaw = quaternion_yaw(from.rotation);
        let mut yaw = current_yaw;
        let mut yaw_rate = self.yaw_rate;

        if may_act && self.leg_drive.is_none_or(|limits| limits.0 > 0.0) {
            let forward = command.movement.forward;
            let strafe = command.movement.strafe;
            let speed = self.leg_drive.map_or(self.motion.speed.max(0.0), |limits| {
                self.motion.speed.max(0.0).min(limits.1)
            });
            let mut objective_speed = 1.0f32;
            let (mut hull_direction, mut drive_length, mut throttle_sign, mut target_distance) =
                if let Some(aim) = command.aim {
                    let drive = [
                        aim.direction.x * forward + aim.direction.z * strafe,
                        0.0,
                        aim.direction.z * forward - aim.direction.x * strafe,
                    ];
                    let drive_length = (drive[0] * drive[0] + drive[2] * drive[2]).sqrt();
                    let sign = if forward < 0.0 { -1.0 } else { 1.0 };
                    let direction = if drive_length > f32::EPSILON {
                        [
                            drive[0] / drive_length * sign,
                            0.0,
                            drive[2] / drive_length * sign,
                        ]
                    } else {
                        [aim.direction.x, 0.0, aim.direction.z]
                    };
                    let dx = aim.point.x - from.pos[0];
                    let dz = aim.point.z - from.pos[2];
                    (
                        direction,
                        drive_length,
                        sign,
                        Some((dx * dx + dz * dz).sqrt()),
                    )
                } else {
                    ([current_yaw.sin(), 0.0, current_yaw.cos()], 0.0, 1.0, None)
                };

            if self.escape_ticks > 0
                && let Some(escape) = self.escape_heading
            {
                hull_direction = [escape[0], 0.0, escape[1]];
            }
            if let Some(plan) = command.movement.flank {
                hull_direction = [plan.bearing.sin(), 0.0, plan.bearing.cos()];
            }
            // Room objective (capture point or repair kit) wins over combat
            // positioning until the hull is inside its stop radius.
            if let Some((point, stop_radius)) = self.objective {
                let dx = point[0] - from.pos[0];
                let dz = point[2] - from.pos[2];
                let distance = (dx * dx + dz * dz).sqrt();
                if distance > stop_radius.max(0.1) {
                    hull_direction = [dx / distance, 0.0, dz / distance];
                    drive_length = 1.0;
                    throttle_sign = 1.0;
                    target_distance = None;
                    objective_speed = self.objective_speed;
                }
            }

            let desired_yaw = hull_direction[0].atan2(hull_direction[2]);
            let yaw_error = wrap_pi(desired_yaw - current_yaw);
            // Angular velocity is integrated with the recovered hull turn rate
            // as its ceiling and a deceleration-compatible target. The
            // resulting yaw cannot reverse the hull faster than the tracks can
            // generate lateral force, which is what gives a tank its minimum
            // turn time instead of snapping the mesh toward the target.
            let stop_rate = (2.0 * self.drive.angular_acceleration * yaw_error.abs()).sqrt();
            let desired_rate = yaw_error.signum() * self.motion.turn_rate.max(0.0).min(stop_rate);
            yaw_rate = approach(
                self.yaw_rate,
                desired_rate,
                self.drive.angular_acceleration * dt,
            );
            let mut applied = yaw_rate * dt;
            if applied.abs() > yaw_error.abs() {
                applied = yaw_error;
                yaw_rate = if dt > 0.0 { applied / dt } else { 0.0 };
            }
            yaw = current_yaw + applied;
            let heading = [yaw.sin(), 0.0, yaw.cos()];

            let mut desired_speed = if drive_length > f32::EPSILON {
                throttle_sign * speed
            } else {
                0.0
            };
            // Ease into the preferred combat band instead of arriving at full
            // speed and reversing immediately.
            if command.movement.flank.is_none()
                && let (Some(distance), Some(_)) = (target_distance, command.aim)
                && forward > 0.0
                && self.drive.arrival_radius > 0.0
            {
                let band_outer = command.movement.preferred_distance;
                let brake_start = band_outer + self.drive.arrival_radius;
                if distance < brake_start {
                    desired_speed *=
                        ((distance - band_outer) / self.drive.arrival_radius).clamp(0.0, 1.0);
                }
            }
            desired_speed *= objective_speed.clamp(0.0, 1.0);

            let avoidance = self.avoidance_velocity(enemies, command.target_guid, &from);
            let inertial_heading = if self.escape_ticks > 0
                && let Some(escape) = self.escape_heading
            {
                escape
            } else {
                [heading[0], heading[2]]
            };
            let velocity = match self.drive.mode {
                #[cfg(test)]
                BotDriveMode::Legacy => {
                    [heading[0] * desired_speed, 0.0, heading[2] * desired_speed]
                }
                BotDriveMode::Inertial => {
                    let desired = [
                        inertial_heading[0] * desired_speed + avoidance[0],
                        0.0,
                        inertial_heading[1] * desired_speed + avoidance[2],
                    ];
                    let stopping = desired_speed.abs() <= f32::EPSILON
                        && avoidance[0].abs() + avoidance[2].abs() <= f32::EPSILON;
                    self.step_drive_velocity(desired, heading, stopping, speed, dt)
                }
            };
            proposed.rotation = pose_quaternion(yaw, self.tilt);
            proposed.pos = [
                from.pos[0] + velocity[0] * dt,
                from.pos[1],
                from.pos[2] + velocity[2] * dt,
            ];
            proposed.velocity = velocity;
            proposed.angular_velocity = [0.0, yaw_rate, 0.0];
            next_drive_velocity = velocity;
            drive_request = velocity;
        }
        // Gravity and already-issued server forces continue even after the
        // current target disappears. The world owns those inputs.
        let (mut accepted, resolved) = match world.resolve_motion(self.guid, &from, &proposed) {
            Some(pose) => {
                let mut pose = pose;
                pose.frame_cnt = proposed.frame_cnt;
                (pose, true)
            }
            None => {
                next_drive_velocity = [0.0; 3];
                let mut held = from;
                held.frame_cnt = proposed.frame_cnt;
                held.velocity = [0.0; 3];
                held.angular_velocity = [0.0; 3];
                (held, false)
            }
        };
        let correction_x = accepted.pos[0] - proposed.pos[0];
        let correction_z = accepted.pos[2] - proposed.pos[2];
        let correction_length = (correction_x * correction_x + correction_z * correction_z).sqrt();
        if correction_length > 1e-3 {
            let nx = correction_x / correction_length;
            let nz = correction_z / correction_length;
            let left = [-nz, nx];
            let right = [nz, -nx];
            let momentum = if drive_request[0].abs() + drive_request[2].abs() > 1e-5 {
                drive_request
            } else {
                self.drive_velocity
            };
            let momentum_x = momentum[0];
            let momentum_z = momentum[2];
            let left_score = left[0] * momentum_x + left[1] * momentum_z;
            let right_score = right[0] * momentum_x + right[1] * momentum_z;
            if self.escape_side == 0.0 {
                self.escape_side = if (left_score - right_score).abs() > 1e-4 {
                    if left_score > right_score { 1.0 } else { -1.0 }
                } else if self.guid & 1 == 0 {
                    1.0
                } else {
                    -1.0
                };
            }
            let tangent = if self.escape_side >= 0.0 { left } else { right };
            self.escape_heading = Some(tangent);
            self.escape_ticks = 6;
            // Keep only the part of the pre-impact drive that runs along the
            // surface. The normal component is absorbed by the hull; the
            // tangential component remains, so the next tick follows cover
            // instead of stopping dead and oscillating against the wall.
            let tangent_speed = drive_request[0] * tangent[0] + drive_request[2] * tangent[1];
            let slide_speed = (tangent_speed * self.drive.impact_retention).max(0.0);
            next_drive_velocity = [tangent[0] * slide_speed, 0.0, tangent[1] * slide_speed];
        } else if self.escape_ticks > 0 {
            self.escape_ticks -= 1;
            if self.escape_ticks == 0 {
                self.escape_heading = None;
            }
        }
        self.drive_velocity = next_drive_velocity;
        if resolved && dt > 0.0 {
            let target_tilt = ground_tilt(&from, &accepted);
            let previous_tilt = self.tilt;
            self.tilt = approach(previous_tilt, target_tilt, self.drive.slope_alignment * dt);
            self.tilt_rate = (self.tilt - previous_tilt) / dt;
            self.yaw_rate = yaw_rate;
            accepted.rotation = pose_quaternion(yaw, self.tilt);
            accepted.angular_velocity[0] = self.tilt_rate;
            accepted.angular_velocity[1] = yaw_rate;
        } else {
            self.yaw_rate = 0.0;
            self.tilt_rate = 0.0;
        }
        // The three.js collision fixture only covers one arena floor pane; on
        // other scene groups it resolves far below the visible ground. The
        // room pins robots to the scene entrance plane so gravity settles them
        // on the map surface while jets can still lift them above it.
        if let Some(floor) = self.floor_y {
            let floor = floor + self.hover_clearance;
            if accepted.pos[1] < floor {
                accepted.pos[1] = floor;
                accepted.velocity[1] = 0.0;
                accepted.grounded = 1;
            }
        }
        self.snapshot = accepted;

        let fire = command.fire.and_then(|fire| {
            let weapon = self.weapons.get(fire.weapon_slot as usize)?;
            let intent = BotFireIntent {
                shot_id: fire.shot_id,
                tank_guid: self.guid,
                block_guid: weapon.block_guid,
                target_guid: fire.target_guid,
                aim_point: fire.aim_point,
            };
            self.proposal = Some(intent);
            Some(intent)
        });

        let jet = command.jet.and_then(|launch| {
            if self
                .jets
                .iter()
                .any(|jet| jet.equipped.block_guid == launch.block_guid)
            {
                self.launch_proposal = Some(launch);
                Some(launch)
            } else {
                None
            }
        });

        BotTick {
            snapshot: accepted,
            command,
            fire,
            jet,
        }
    }

    /// Confirm the main line actually launched this tick's shot. Only the
    /// current proposal is accepted; the real shot is recorded and every muzzle
    /// of that weapon type starts the group's converted cooldown.
    pub fn accept_fire(&mut self, shot_id: ShotId) -> Option<BotFireIntent> {
        let intent = self.proposal?;
        if intent.shot_id != shot_id || !self.policy.record_shot(shot_id) {
            return None;
        }
        self.proposal = None;
        let block_type = self
            .weapons
            .iter()
            .find(|weapon| weapon.block_guid == intent.block_guid)
            .map(|weapon| weapon.block_type);
        if let Some(block_type) = block_type
            && let Some(group) = self.weapon_groups.get_mut(&block_type)
            && let Some(seconds) = group.cooldown_seconds
        {
            let dt = self.motion.tick_dt;
            group.cooldown_ticks = if seconds > 0.0 && dt > 0.0 {
                (seconds / dt).ceil() as u32
            } else {
                0
            };
        }
        Some(intent)
    }

    /// Replace the externally supplied cooldown with the best recovered cadence
    /// for this block's rate group. The equipment layer already passes `cd`;
    /// rows that instead carry `info_skill.interval` otherwise reach the actor
    /// with `None` and fire on every 30 Hz tick. `None` keeps the cadence that
    /// the spawn spec supplied, while an explicit `Some(0.0)` disables the
    /// interval only when the caller has real original evidence for it.
    pub fn set_weapon_cadence(&mut self, block_guid: u64, cooldown_seconds: Option<f32>) -> bool {
        let Some(block_type) = self
            .weapons
            .iter()
            .find(|weapon| weapon.block_guid == block_guid)
            .map(|weapon| weapon.block_type)
        else {
            return false;
        };
        let Some(cooldown_seconds) = cooldown_seconds else {
            return true;
        };
        if !cooldown_seconds.is_finite() || cooldown_seconds < 0.0 {
            return false;
        }
        let Some(group) = self.weapon_groups.get_mut(&block_type) else {
            return false;
        };
        group.cooldown_seconds = Some(cooldown_seconds);
        true
    }

    /// Replace the compatibility lead profile with the recovered emitter body
    /// (force/gravity) of this block.
    pub fn set_weapon_projectile(&mut self, block_guid: u64, projectile: Option<ProjectileSpec>) {
        if let Some(weapon) = self
            .weapons
            .iter_mut()
            .find(|weapon| weapon.block_guid == block_guid)
        {
            weapon.projectile = projectile;
        }
    }

    pub fn resolve_shot(&mut self, shot_id: ShotId, hit: bool) -> bool {
        self.policy.resolve_shot(shot_id, hit)
    }

    /// Confirm the main line actually started this tick's jet launch. The
    /// returned bridge carries the original block GUID, the scene-allocated
    /// force id and the native full-fuel state at the real consume ratio. The
    /// room-owned `JetFuel` pool later replaces the amount as it burns down.
    pub fn accept_launch(&mut self, block_guid: u64) -> Option<JetLaunchBridge> {
        let launch = self.launch_proposal?;
        if launch.block_guid != block_guid {
            return None;
        }
        let jet = self
            .jets
            .iter_mut()
            .find(|jet| jet.equipped.block_guid == block_guid)?;
        if jet.active_force.is_some() {
            return None;
        }
        jet.active_force = Some(launch);
        self.launch_proposal = None;
        let mut bridge = encode_jet_launch_bridge(&launch, &jet.equipped.config);
        bridge.fuel =
            encode_skill_fuel_update_365(block_guid, jet.equipped.config.fuel_amount, 1, 1.0);
        Some(bridge)
    }

    /// Real stop/cooldown from the force layer. Only then may the jet be
    /// proposed again.
    pub fn jet_stopped(&mut self, block_guid: u64) {
        if let Some(jet) = self
            .jets
            .iter_mut()
            .find(|jet| jet.equipped.block_guid == block_guid)
        {
            jet.active_force = None;
        }
    }

    /// Game540 `c_create_robot` followed by Game1000 `c_update_tank`, both
    /// carrying the tank entity GUID and the instantiated block GUIDs.
    ///
    /// `master_guid = 0` (masterless, no `summon` tag), `phantom = 0`,
    /// `robot_skin_type = 0`, `ctrl_type = 0` (ROBOT_CTRL_TYPE_NONE, so the
    /// `ctrl_robot` branch never runs) and the plan's original painting data.
    /// Type, NPC template, team and collision flags come only from `entry`.
    pub fn entry_frames(
        &self,
        entry: BotRobotEntry,
        catalog: &crate::arena::combat::CombatCatalog,
    ) -> Result<Vec<Vec<u8>>, FieldError> {
        let mut robot = wire::encode_message_id(540).expect("constant original message ID");
        robot.extend(fields::encode_u64(self.guid));
        robot.extend(fields::encode_string(&self.name)?);
        robot.extend(fields::encode_u32(entry.type_id));
        robot.extend(fields::encode_vector3(self.snapshot.pos));
        robot.extend(fields::encode_rotation(self.snapshot.rotation));
        robot.extend(fields::encode_u64(entry.npc_id));
        robot.extend(fields::encode_u64(0)); // master_guid: no summon/master
        robot.extend(fields::encode_u32(entry.team_id));
        robot.push(0); // phantom
        robot.extend(fields::encode_u64(0)); // robot_skin_type
        robot.extend(fields::encode_u32(entry.col_id));
        robot.push(entry.enable_master);
        robot.push(entry.enable_team);
        robot.push(0); // ctrl_type NONE: no ctrl_robot branch
        robot.extend(fields::encode_uleb32(self.plan.painting_plans.len()));
        for painting in &self.plan.painting_plans {
            robot.extend(fields::encode_u32(painting.type_id));
            robot.extend(fields::encode_uleb32(painting.colors.len()));
            for color in &painting.colors {
                robot.extend(fields::encode_u32(*color));
            }
        }
        let update = crate::arena_messages::update_tank_plan(
            self.guid,
            &self.plan,
            self.mass,
            TankUpdateSource::Init3,
            catalog,
            crate::blueprints::garage_mode(self.plan.id),
        )?;
        Ok(vec![robot, update])
    }

    /// Game108 body for the actor's current pose. The caller owns sequencing.
    pub fn physics_108(&self) -> Vec<u8> {
        crate::arena_messages::physics(self.guid, &self.snapshot)
    }
}

/// The single container the arena room owns. Actors are keyed by their scene
/// entity GUID; removal hands the owner back so its active forces can be
/// cancelled.
#[derive(Default)]
pub struct BotRoster {
    bots: BTreeMap<u64, BotActor>,
}

impl BotRoster {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert an actor. A replaced actor is returned so the caller can cancel
    /// its active force and settle its pending shots instead of dropping them.
    pub fn insert(&mut self, actor: BotActor) -> Option<BotActor> {
        self.bots.insert(actor.guid(), actor)
    }

    pub fn get(&self, guid: u64) -> Option<&BotActor> {
        self.bots.get(&guid)
    }

    pub fn get_mut(&mut self, guid: u64) -> Option<&mut BotActor> {
        self.bots.get_mut(&guid)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut BotActor> + '_ {
        self.bots.values_mut()
    }

    pub fn remove(&mut self, guid: u64) -> Option<BotActor> {
        self.bots.remove(&guid)
    }

    pub fn len(&self) -> usize {
        self.bots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bots.is_empty()
    }
}

fn wrap_pi(mut angle: f32) -> f32 {
    while angle > std::f32::consts::PI {
        angle -= std::f32::consts::TAU;
    }
    while angle < -std::f32::consts::PI {
        angle += std::f32::consts::TAU;
    }
    angle
}

fn rotate_yaw(vector: Vec3, yaw: f32) -> Vec3 {
    let (sin, cos) = yaw.sin_cos();
    Vec3::new(
        vector.x * cos + vector.z * sin,
        0.0,
        -vector.x * sin + vector.z * cos,
    )
}

/// Recovered physical shield block types. `info_block.nxs` rows 7020/7021/7022
/// are named `海王盾`, category `护盾`, and use the `block_common_shield_121`
/// model family. The 100702x rows are their AI-instanced equivalents.
fn is_shield_block(block_type: u32) -> bool {
    matches!(block_type, 7020..=7022 | 1007020..=1007022)
}

/// Real projectile data for aim prediction. 4100/4101/4102 carry
/// `muzzle_velocity: 150.0`; their catalog `flat_trajectory: 1` and null
/// `custom_gravity` mean the client emitter runs without gravity. Mortar-family
/// 4070/4071 keep their recovered `muzzle_velocity: 123.0` and
/// `custom_gravity: 2110.0`.
fn projectile_spec(block_type: u32) -> Option<ProjectileSpec> {
    match block_type {
        4100..=4102 | 1004100..=1004102 => Some(ProjectileSpec {
            speed: 150.0,
            gravity: 0.0,
        }),
        4070 | 4071 | 1004070..=1004072 | 5004070 | 5004071 => Some(ProjectileSpec {
            speed: 123.0,
            gravity: 2110.0,
        }),
        _ => None,
    }
}

fn clamp_horizontal(mut velocity: [f32; 3], max_speed: f32) -> [f32; 3] {
    let speed = (velocity[0] * velocity[0] + velocity[2] * velocity[2]).sqrt();
    if max_speed > 0.0 && speed > max_speed {
        let scale = max_speed / speed;
        velocity[0] *= scale;
        velocity[2] *= scale;
    }
    velocity[1] = 0.0;
    velocity
}

fn approach(current: f32, target: f32, max_delta: f32) -> f32 {
    if max_delta <= 0.0 {
        return current;
    }
    current + (target - current).clamp(-max_delta, max_delta)
}

/// The recovered hull is 5 units wide with ~2 units of half-height. A 3.4 unit
/// track contact span over that radius gives tan(theta) ~= 0.68, or 0.6 rad
/// (~34 degrees), as the steepest grade the tracks can hold; the collision
/// sweep still decides whether a particular step is climbable.
const MAX_SLOPE_TILT: f32 = 0.6;

/// Terrain pitch from the accepted collision step. The collision layer returns
/// the real surface height, so the vertical change over horizontal travel is
/// the local grade. Positive grade (uphill) rotates the nose up; jets and
/// airborne ticks keep the previous upright target.
fn ground_tilt(from: &ClientSnapshot, accepted: &ClientSnapshot) -> f32 {
    if accepted.grounded == 0 {
        return 0.0;
    }
    let dx = accepted.pos[0] - from.pos[0];
    let dz = accepted.pos[2] - from.pos[2];
    let horizontal = (dx * dx + dz * dz).sqrt();
    if horizontal <= 1e-4 {
        return 0.0;
    }
    let grade = (accepted.pos[1] - from.pos[1]) / horizontal;
    (-grade.atan()).clamp(-MAX_SLOPE_TILT, MAX_SLOPE_TILT)
}

/// Yaw followed by the slope pitch, in the same quaternion convention as the
/// client pose (`q_yaw * q_pitch` about the local x axis).
fn pose_quaternion(yaw: f32, tilt: f32) -> [f32; 4] {
    let (sin_yaw, cos_yaw) = (yaw * 0.5).sin_cos();
    let (sin_tilt, cos_tilt) = (tilt * 0.5).sin_cos();
    [
        cos_yaw * sin_tilt,
        sin_yaw * cos_tilt,
        -sin_yaw * sin_tilt,
        cos_yaw * cos_tilt,
    ]
}

/// Heading of the rotated forward (+z) axis projected on the xz plane, so a
/// tilted pose returned by the real terrain collision layer still yields the
/// correct yaw instead of a value that is only valid for pure yaw rotation.
fn quaternion_yaw(rotation: [f32; 4]) -> f32 {
    let [x, y, z, w] = rotation;
    (2.0 * (x * z + w * y)).atan2(1.0 - 2.0 * (x * x + y * y))
}


