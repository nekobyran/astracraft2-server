//! Private-server bot combat policy.
//!
//! ## Scope and evidence boundary
//!
//! This module chooses a target, emits tracking aim, lateral movement, distance
//! control, a fire intent and an equipped-ability intent. It does not launch a
//! projectile, roll damage, consume a real cooldown, or claim that a shot hit.
//! The combat layer owns weapon range/LOS/cooldown state, projectile collision,
//! damage and the resolved hit outcome.
//!
//! `Hercules` activation is keyed by the equipped block GUID, while its
//! `skill_jet` configuration is keyed by the block type id. The equipment layer
//! restores those ids from the selected blueprint and supplies an externally
//! allocated `force_id`; this module never derives a wire skill id from
//! `skill_icon` or invents a configuration for an unconfigured block.
//!
//! A jet intent is not damage. Its `ready` flag is the real equipment and combat
//! permission. The `1104 c_launch_jet` / `365 c_skill_fuel_update` bridge uses
//! the proven field order and the original consume ratio `1.0`. The runtime owns
//! the jet's real remaining fuel and rewrites that amount when it applies the
//! launch.
//!
//! The 90% aim value is a policy target. `AimPlan::spread_radius` describes a
//! uniform circular aim envelope whose geometric hit fraction is the configured
//! ratio for the target's supplied hit radius. `record_shot` marks a shot the
//! combat layer actually launched as pending; `resolve_shot` fills its real
//! outcome once. Pending shots never count as misses, and repeated callbacks do
//! not change `AccuracyMetrics`.
//!
//! Moving-target shots solve the earliest positive projectile intercept from the
//! authoritative pose. A shot is emitted only when that trajectory exists, so
//! an outrunning target does not receive a decorative lead shot. The 4100
//! family's `muzzle_velocity: 150.0` comes from the recovered combat catalog;
//! its `flat_trajectory: 1` and null `custom_gravity` mean the recovered emitter
//! has no vertical acceleration, so the 4100 intercept is a straight line.
//! Mortar-family entries keep their recovered 2110 gravity and use the two-step
//! drop-compensated lead. Volley pacing is a launch cadence only; it is not
//! added a second time to the target lead. Hit feedback only reshapes the
//! envelope for moving-target shots, which preserves the configured 90%
//! geometric envelope for static targets.
//!
//! ## GitHub reuse check (2026-10-30)
//!
//! Searched Rust game-AI repositories. `zkat/big-brain` is utility AI coupled to
//! Bevy; `Sollimann/bonsai` is a behavior-tree library with its own dependency;
//! `orhanbalci/rust-steering-behaviors` exposes seek/arrive/flee steering; and
//! `RobDavenport/navex` offers pure steering functions. No crate fits this
//! protocol server without adding ECS or engine dependencies. The implementation
//! keeps a small deterministic state machine and borrows only the seek/arrive,
//! strafe and weighted-intent ideas. No new dependency is added.

use std::collections::{BTreeMap, VecDeque};

use serde::Deserialize;

use crate::trial_messages::BlueprintData;
use crate::{fields, wire};

/// Server-space position. Distance checks use all three axes; grounded strafe
/// and distance control use the horizontal X/Z plane.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    fn offset_from(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
            z: self.z - other.z,
        }
    }

    fn normalized(self) -> Self {
        let length_squared = self.x * self.x + self.y * self.y + self.z * self.z;
        if length_squared <= f32::EPSILON {
            return Self::new(0.0, 0.0, 1.0);
        }
        let inverse = 1.0 / length_squared.sqrt();
        Self::new(self.x * inverse, self.y * inverse, self.z * inverse)
    }

    fn cross(self, other: Self) -> Self {
        Self::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
    }

    fn perpendicular_basis(self) -> (Self, Self) {
        let reference = if self.x.abs() < 0.9 {
            Self::new(1.0, 0.0, 0.0)
        } else {
            Self::new(0.0, 1.0, 0.0)
        };
        let first = self.cross(reference).normalized();
        let second = self.cross(first).normalized();
        (first, second)
    }

    fn distance_squared(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }

    fn distance(self, other: Self) -> f32 {
        self.distance_squared(other).sqrt()
    }

    pub fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }

    fn scale(self, factor: f32) -> Self {
        Self::new(self.x * factor, self.y * factor, self.z * factor)
    }

    fn planar_length(self) -> f32 {
        (self.x * self.x + self.z * self.z).sqrt()
    }

    fn planar_distance(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dz = self.z - other.z;
        (dx * dx + dz * dz).sqrt()
    }
}

/// Keep the current enemy while it is alive, or reselect the nearest one every
/// tick. Both modes ignore enemies reported as not alive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TargetMode {
    #[default]
    Nearest,
    Sticky,
}

/// Private-server tuning. None of these numbers are original combat values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotConfig {
    pub target_mode: TargetMode,
    pub preferred_distance: f32,
    pub distance_tolerance: f32,
    pub strafe_flip_ticks: u32,
    pub aim_hit_ratio: f32,
}

impl Default for BotConfig {
    fn default() -> Self {
        Self {
            target_mode: TargetMode::Nearest,
            preferred_distance: 10.0,
            distance_tolerance: 2.0,
            strafe_flip_ticks: 25,
            aim_hit_ratio: 0.9,
        }
    }
}

/// One live enemy snapshot supplied from the authoritative match state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnemyView {
    pub guid: u64,
    pub position: Vec3,
    pub hit_radius: f32,
    pub alive: bool,
    /// Collision result for this enemy at this tick. It belongs to this entry,
    /// so a target switch cannot reuse another enemy's visibility.
    pub line_of_sight: bool,
}

/// Richer enemy snapshot for the live room. It keeps the legacy `EnemyView`
/// shape untouched so frozen callers and their fixtures do not need to change;
/// `arena_bot_runtime` fills the extra fields from the previous authoritative
/// pose (velocity and yaw) and from the plan's recovered shield blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EnemyTrack {
    pub guid: u64,
    pub position: Vec3,
    pub velocity: Vec3,
    pub forward: Vec3,
    pub hit_radius: f32,
    pub alive: bool,
    /// Resolved by the live room only for the enemy that tick locks; the other
    /// entries stay `false` because selection never reads visibility.
    pub line_of_sight: bool,
    /// True when the blueprint carries a physical shield block whose normal
    /// faces the hull's local +Z.
    pub front_shield: bool,
    /// World-space normal of that front shield. Zero when there is none.
    pub shield_normal: Vec3,
}

impl From<EnemyView> for EnemyTrack {
    fn from(view: EnemyView) -> Self {
        Self {
            guid: view.guid,
            position: view.position,
            velocity: Vec3::default(),
            forward: Vec3::default(),
            hit_radius: view.hit_radius,
            alive: view.alive,
            line_of_sight: view.line_of_sight,
            front_shield: false,
            shield_normal: Vec3::default(),
        }
    }
}

/// Recovered projectile data used only for aim prediction. 4100/4101/4102
/// carry `muzzle_velocity: 150.0` in
/// `ReferenceData/stage-entry-20261030/combat-runtime-catalog-20261031.json`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectileSpec {
    pub speed: f32,
    pub gravity: f32,
}

/// The caller's stable slot, real range and authoritative cooldown permission.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeaponView {
    pub slot: u32,
    pub range: f32,
    pub ready: bool,
    pub cooldown_seconds: f32,
    pub projectile: Option<ProjectileSpec>,
}

/// Roles distinguish how an equipped block is activated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbilityRole {
    Hercules,
}

/// One `skill_jet` entry recovered from the caller's contract JSON.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub struct HerculesJetConfig {
    pub type_id: u32,
    pub force: f32,
    pub decrease_rate: f32,
    pub duration: u32,
    pub persist_time: f32,
    pub fuel_amount: f32,
    pub fuel_recover_speed: f32,
    pub fuel_consume_speed: f32,
    pub fuel_threshold: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EquippedJet {
    pub block_guid: u64,
    pub block_type_id: u32,
    pub config: HerculesJetConfig,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HerculesCatalog {
    configs: BTreeMap<u32, HerculesJetConfig>,
    /// `force_damping` pairs keyed by block type. The native
    /// `cal_jet_force` loop keeps the last pair whose threshold the tank mass
    /// is less than or equal to, so the table is stored descending.
    damping: BTreeMap<u32, Vec<(f32, f32)>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HerculesContract {
    static_configs: BTreeMap<String, HerculesStaticConfig>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HerculesStaticConfig {
    skill_config: Option<HerculesSkillConfig>,
}

#[derive(Deserialize)]
struct HerculesSkillConfig {
    #[serde(flatten)]
    config: HerculesJetConfig,
    #[serde(default)]
    force_damping: Vec<(f32, f32)>,
}

impl HerculesCatalog {
    /// Parse only non-null `staticConfigs.<key>.skillConfig` values. The key is
    /// descriptive; the configuration's own `type_id` is the lookup key.
    pub fn from_json(input: &[u8]) -> Result<Self, serde_json::Error> {
        let contract: HerculesContract = serde_json::from_slice(input)?;
        let mut configs = BTreeMap::new();
        let mut damping = BTreeMap::new();
        for entry in contract.static_configs.into_values() {
            let Some(skill) = entry.skill_config else {
                continue;
            };
            let type_id = skill.config.type_id;
            configs.insert(type_id, skill.config);
            damping.insert(type_id, skill.force_damping);
        }
        Ok(Self { configs, damping })
    }

    pub fn get(&self, type_id: u32) -> Option<&HerculesJetConfig> {
        self.configs.get(&type_id)
    }

    /// Native `cal_jet_force`: start at 1.0 and take the last
    /// `mass <= threshold` pair from the descending `force_damping` table.
    pub fn force_rate(&self, type_id: u32, mass: f32) -> Option<f32> {
        let table = self.damping.get(&type_id)?;
        let mut rate = 1.0;
        for &(threshold, value) in table {
            if mass <= threshold {
                rate = value;
            }
        }
        Some(rate)
    }

    pub fn equipped_jets(&self, plan: &BlueprintData) -> Vec<EquippedJet> {
        plan.plan
            .iter()
            .filter(|block| block.id != 0)
            .filter_map(|block| {
                self.get(block.block_type).map(|config| EquippedJet {
                    block_guid: block.id,
                    block_type_id: block.block_type,
                    config: *config,
                })
            })
            .collect()
    }
}

/// An ability the upper layer has actually equipped. `ready` is the real
/// activation permission from the combat/equipment layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbilityView {
    pub role: AbilityRole,
    pub block_guid: u64,
    pub block_type_id: u32,
    pub force_id: Option<u32>,
    pub ready: bool,
}

impl AbilityView {
    pub fn from_equipped(equipped: EquippedJet, force_id: Option<u32>, ready: bool) -> Self {
        Self {
            role: AbilityRole::Hercules,
            block_guid: equipped.block_guid,
            block_type_id: equipped.block_type_id,
            force_id,
            ready,
        }
    }
}

/// Real match/combat gate. Per-enemy collision visibility lives on
/// `EnemyView::line_of_sight`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CombatPermission {
    pub may_act: bool,
}

/// Inputs for one policy step. Every value is authoritative match/equipment
/// state; tracking continues even when `line_of_sight` is false.
#[derive(Clone, Copy, Debug)]
pub struct TickInput<'a> {
    pub self_position: Vec3,
    pub enemies: &'a [EnemyView],
    pub weapons: &'a [WeaponView],
    pub abilities: &'a [AbilityView],
    pub combat: CombatPermission,
}

/// Correlates a fire intent with the combat layer's later resolved outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ShotId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AimPlan {
    pub target_guid: u64,
    /// Final aim point: the predicted target centre plus the ballistic drop
    /// compensation. Sampling happens around this point, never around the
    /// target's present centre.
    pub point: Vec3,
    /// Predicted target centre at `flight_seconds` (no gravity offset).
    pub lead_point: Vec3,
    pub flight_seconds: f32,
    pub spread_radius: f32,
    pub intended_hit_ratio: f32,
    /// Unit direction from the shooter toward `point`.
    pub direction: Vec3,
}

impl AimPlan {
    /// Sample one point in the ray-normal aim disc. `radial_fraction` is the
    /// fraction of disc area (0 is the centre, 1 is the rim); `angular_fraction`
    /// is a turn around the firing axis. This is a strategy sample, not a claim
    /// that combat collision will report a hit.
    pub fn sample_aim(&self, radial_fraction: f32, angular_fraction: f32) -> Vec3 {
        let radius = self.spread_radius * radial_fraction.clamp(0.0, 1.0).sqrt();
        let angle = std::f32::consts::TAU * angular_fraction.clamp(0.0, 1.0);
        let (first, second) = self.direction.perpendicular_basis();
        Vec3::new(
            self.point.x + first.x * radius * angle.cos() + second.x * radius * angle.sin(),
            self.point.y + first.y * radius * angle.cos() + second.y * radius * angle.sin(),
            self.point.z + first.z * radius * angle.cos() + second.z * radius * angle.sin(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlankPlan {
    /// +1 is left of the shooter-to-target axis, -1 is right.
    pub side: i8,
    /// World-space desired hull heading in radians.
    pub bearing: f32,
    /// Target-relative arc waypoint.
    pub waypoint: Vec3,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovementCommand {
    pub forward: f32,
    pub strafe: f32,
    pub preferred_distance: f32,
    pub flank: Option<FlankPlan>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FireCommand {
    pub shot_id: ShotId,
    pub weapon_slot: u32,
    pub target_guid: u64,
    pub aim_point: Vec3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchJet {
    pub block_guid: u64,
    pub force_id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JetLaunchBridge {
    pub launch: Vec<u8>,
    pub fuel: Vec<u8>,
}

pub fn encode_launch_jet_1104(block_guid: u64, force_id: u32) -> Vec<u8> {
    let mut output = wire::encode_message_id(1104).expect("constant original message ID");
    output.extend(fields::encode_u64(block_guid));
    output.extend(fields::encode_u32(force_id));
    output
}

pub fn encode_skill_fuel_update_365(
    block_guid: u64,
    amount: f32,
    consume_state: u8,
    consume_ratio: f32,
) -> Vec<u8> {
    let mut output = wire::encode_message_id(365).expect("constant original message ID");
    output.extend(fields::encode_u64(block_guid));
    output.extend(fields::encode_f32(amount));
    output.extend(fields::encode_u8(consume_state));
    output.extend(fields::encode_f32(consume_ratio));
    output
}

/// The initial bridge carries full configured fuel with the original consume
/// ratio `1.0`; the runtime replaces the amount with the authoritative remaining
/// pool when it applies the launch.
pub fn encode_jet_launch_bridge(jet: &LaunchJet, config: &HerculesJetConfig) -> JetLaunchBridge {
    JetLaunchBridge {
        launch: encode_launch_jet_1104(jet.block_guid, jet.force_id),
        fuel: encode_skill_fuel_update_365(jet.block_guid, config.fuel_amount, 1, 1.0),
    }
}

/// Intent only. No projectile, cooldown mutation or damage is produced here.
#[derive(Clone, Debug, PartialEq)]
pub struct BotCommand {
    pub target_guid: Option<u64>,
    pub aim: Option<AimPlan>,
    pub movement: MovementCommand,
    pub fire: Option<FireCommand>,
    pub jet: Option<LaunchJet>,
}

/// Actual shot accounting returned by the combat layer. The hit-rate
/// denominator is resolved shots only; pending shots are not misses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccuracyMetrics {
    pub recorded_shots: u32,
    pub resolved_shots: u32,
    pub hits: u32,
    pub pending_shots: u32,
}

impl AccuracyMetrics {
    pub fn hit_rate(self) -> Option<f32> {
        if self.resolved_shots == 0 {
            return None;
        }
        Some(self.hits as f32 / self.resolved_shots as f32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShotState {
    Pending,
    Resolved,
}

const AIM_RADIAL_STRATA: u64 = 100;
const GOLDEN_ANGLE_TURNS: f64 = 0.618_033_988_749_894_9;
const VOLLEY_MIN_SECONDS: f32 = 0.15;
const VOLLEY_MAX_SECONDS: f32 = 0.40;
/// The server tick is 1/30 s, so a burst is at most one shot per tick. The
/// hard floor keeps a slow evaluation tick from compressing two shots into the
/// same 30 ms window.
const BURST_MIN_SECONDS: f32 = 0.030;
/// A cleared front shield leaves a short kill window on the flank.
const FLANK_KILL_WINDOW_TICKS: u32 = 15;
const HIT_WINDOW: usize = 8;
const FLANK_ARC_RADIANS: f32 = 1.40;

/// Volley pacing chosen per tick. `Burst` fires one grenade per tick when the
/// shot is expected to connect; `Stagger` keeps the 0.15-0.40 s spread that
/// lets a moving target walk into a later prediction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolleyMode {
    Stagger,
    Burst,
}

#[derive(Debug)]
pub struct BotPolicy {
    config: BotConfig,
    catalog: HerculesCatalog,
    target: Option<u64>,
    strafe_sign: f32,
    strafe_ticks: u32,
    next_shot_id: u64,
    aim_sample_index: u64,
    shot_states: BTreeMap<ShotId, ShotState>,
    recorded_shots: u32,
    resolved_shots: u32,
    hits: u32,
    tick_seconds: f32,
    clock_seconds: f32,
    last_fire_time: Option<f32>,
    next_fire_delay: f32,
    #[cfg(test)]
    volley_shot_index: u32,
    volley_cursor: usize,
    aim_phase_turns: f32,
    spread_scale: f32,
    last_fire_moving: bool,
    consecutive_hits: u32,
    consecutive_misses: u32,
    recent_hits: VecDeque<bool>,
    shot_moving: BTreeMap<ShotId, bool>,
    flank_side: f32,
    flank_window_ticks: u32,
    shield_was_blocking: bool,
    volley_mode: VolleyMode,
    /// Reused per-tick firing candidates: index into the caller's weapon
    /// slice plus the solved intercept. Clearing keeps the capacity, so the
    /// live room stops allocating one candidate vector per robot per tick.
    candidates: Vec<(usize, AimSolution)>,
    /// Reused per-tick `(projectile, intercept)` memo. Equal specs (the three
    /// 4100 grenades) solve the quadratic once per tick instead of per weapon.
    aim_cache: Vec<(Option<ProjectileSpec>, Option<AimSolution>)>,
    #[cfg(test)]
    test_aim_mode: TestAimMode,
}

impl BotPolicy {
    pub fn new(config: BotConfig, catalog: HerculesCatalog) -> Self {
        Self {
            config,
            catalog,
            target: None,
            strafe_sign: 1.0,
            strafe_ticks: 0,
            next_shot_id: 1,
            aim_sample_index: 0,
            shot_states: BTreeMap::new(),
            recorded_shots: 0,
            resolved_shots: 0,
            hits: 0,
            tick_seconds: 0.1,
            clock_seconds: 0.0,
            last_fire_time: None,
            next_fire_delay: VOLLEY_MIN_SECONDS,
            #[cfg(test)]
            volley_shot_index: 0,
            volley_cursor: 0,
            aim_phase_turns: 0.0,
            spread_scale: 1.0,
            last_fire_moving: false,
            consecutive_hits: 0,
            consecutive_misses: 0,
            recent_hits: VecDeque::new(),
            shot_moving: BTreeMap::new(),
            flank_side: 0.0,
            flank_window_ticks: 0,
            shield_was_blocking: false,
            volley_mode: VolleyMode::Stagger,
            candidates: Vec::new(),
            aim_cache: Vec::new(),
            #[cfg(test)]
            test_aim_mode: TestAimMode::Current,
        }
    }

    pub fn target(&self) -> Option<u64> {
        self.target
    }

    /// The actor owns the fixed server tick, so the policy receives its real
    /// duration instead of guessing a clock.
    pub fn set_tick_seconds(&mut self, seconds: f32) {
        self.tick_seconds = seconds.max(0.0);
    }

    pub fn sample_phase(&self) -> f32 {
        self.aim_phase_turns
    }

    pub fn spread_scale(&self) -> f32 {
        self.spread_scale
    }

    pub fn volley_mode(&self) -> VolleyMode {
        self.volley_mode
    }

    /// Legacy entry point. It keeps the frozen `EnemyView` contract and routes
    /// through the richer tracking path with zero extra motion data.
    pub fn tick(&mut self, input: TickInput<'_>) -> BotCommand {
        let tracks: Vec<EnemyTrack> = input
            .enemies
            .iter()
            .copied()
            .map(EnemyTrack::from)
            .collect();
        self.tick_tracks(
            input.self_position,
            &tracks,
            input.weapons,
            input.abilities,
            input.combat,
        )
    }

    /// Live-room entry point with previous-pose velocity, hull forward and the
    /// recovered front-shield normal.
    pub fn tick_tracks(
        &mut self,
        self_position: Vec3,
        enemies: &[EnemyTrack],
        weapons: &[WeaponView],
        abilities: &[AbilityView],
        combat: CombatPermission,
    ) -> BotCommand {
        self.tick_tracks_from(self_position, enemies, weapons, abilities, combat, None, None)
    }

    /// The first-stage 61000 may measure an automatic weapon from its real
    /// instantiated block. Other callers retain the tank-centre policy.
    pub(crate) fn tick_tracks_from(
        &mut self,
        self_position: Vec3,
        enemies: &[EnemyTrack],
        weapons: &[WeaponView],
        abilities: &[AbilityView],
        combat: CombatPermission,
        origins: Option<&[Option<Vec3>]>,
        aim_points: Option<&[Option<Vec3>]>,
    ) -> BotCommand {
        self.clock_seconds += self.tick_seconds;
        let target = self.select_target(enemies, self_position);
        self.target = target.map(|enemy| enemy.guid);

        let Some(target) = target else {
            self.flank_side = 0.0;
            return BotCommand {
                target_guid: None,
                aim: None,
                movement: MovementCommand {
                    forward: 0.0,
                    strafe: 0.0,
                    preferred_distance: self.config.preferred_distance,
                    flank: None,
                },
                fire: None,
                jet: None,
            };
        };

        if self.strafe_ticks >= self.config.strafe_flip_ticks {
            self.strafe_sign = -self.strafe_sign;
            self.strafe_ticks = 0;
        }
        self.strafe_ticks += 1;

        let planar_distance = self_position.planar_distance(target.position);
        let forward = if planar_distance
            > self.config.preferred_distance + self.config.distance_tolerance
        {
            1.0
        } else if planar_distance < self.config.preferred_distance - self.config.distance_tolerance
        {
            -1.0
        } else {
            0.0
        };

        let shield_blocks = self.shield_blocks(self_position, target);
        let flank = if combat.may_act && target.line_of_sight && shield_blocks {
            if self.flank_side == 0.0 {
                self.flank_side = self.choose_flank_side(self_position, target);
            }
            Some(self.flank_plan(self_position, target, self.flank_side))
        } else {
            self.flank_side = 0.0;
            None
        };

        self.flank_window_ticks = self.flank_window_ticks.saturating_sub(1);
        if combat.may_act && target.front_shield && self.shield_was_blocking && !shield_blocks {
            self.flank_window_ticks = FLANK_KILL_WINDOW_TICKS;
        }
        self.shield_was_blocking = shield_blocks;
        let distance = self_position.distance(target.position);
        let burst_range = (self.config.preferred_distance * 0.5).max(12.0);
        self.volley_mode = if combat.may_act
            && target.line_of_sight
            && (distance <= burst_range
                || target.velocity.planar_length() <= 0.5
                || self.flank_window_ticks > 0)
        {
            VolleyMode::Burst
        } else {
            VolleyMode::Stagger
        };
        // A weapon is a firing candidate only when the authoritative snapshot
        // yields a real intercept. This keeps movement and target tracking
        // active while preventing shots that cannot connect.
        #[cfg(test)]
        let legacy_offset = {
            let ready_count = weapons
                .iter()
                .filter(|weapon| weapon.ready && distance <= weapon.range)
                .count();
            if ready_count > 1 && self.volley_shot_index > 0 {
                self.volley_shot_index as f32 * self.next_fire_delay
            } else {
                0.0
            }
        };
        #[cfg(not(test))]
        let legacy_offset = 0.0;
        self.candidates.clear();
        self.aim_cache.clear();
        for (index, weapon) in weapons.iter().enumerate() {
            let origin = origins
                .and_then(|origins| origins.get(index))
                .and_then(|origin| *origin)
                .unwrap_or(self_position);
            let mut weapon_target = *target;
            if let Some(point) = aim_points
                .and_then(|points| points.get(index))
                .and_then(|point| *point)
            {
                weapon_target.position = point;
            }
            if !(weapon.ready && origin.distance(weapon_target.position) <= weapon.range) {
                continue;
            }
            let cached = if origins.is_some() {
                None
            } else {
                self.aim_cache
                    .iter()
                    .find(|(projectile, _)| *projectile == weapon.projectile)
                    .map(|(_, solution)| *solution)
            };
            let solution = match cached {
                Some(solution) => solution,
                None => {
                    let solution =
                        self.aim_solution(origin, &weapon_target, weapon.projectile, legacy_offset);
                    self.aim_cache.push((weapon.projectile, solution));
                    solution
                }
            };
            if let Some(solution) = solution {
                self.candidates.push((index, solution));
            }
        }

        if self
            .last_fire_time
            .is_some_and(|last| self.clock_seconds - last > 1.5)
        {
            #[cfg(test)]
            {
                self.volley_shot_index = 0;
            }
            self.volley_cursor = 0;
        }

        let volley_wait = match self.volley_mode {
            VolleyMode::Burst => self.burst_interval(),
            VolleyMode::Stagger => self.next_fire_delay.max(VOLLEY_MIN_SECONDS),
        };
        let volley_ready = self.candidates.len() <= 1
            || self
                .last_fire_time
                .is_none_or(|last| self.clock_seconds - last + 1e-6 >= volley_wait);
        let mut selected_weapon = None;
        if combat.may_act && target.line_of_sight && !shield_blocks && volley_ready {
            if self.candidates.len() > 1 {
                let index = self.volley_cursor % self.candidates.len();
                selected_weapon = Some(self.candidates[index]);
                self.volley_cursor = (self.volley_cursor + 1) % self.candidates.len();
            } else if let Some(candidate) = self.candidates.first() {
                selected_weapon = Some(*candidate);
            }
        }

        // The tick's own shot leaves immediately, so no future volley delay is
        // folded into the lead. Tracking keeps a fallback aim on the present
        // target when no intercept exists, but `fire` stays `None`.
        let aim_solution = selected_weapon
            .or_else(|| self.candidates.first().copied())
            .map(|(_, solution)| solution);
        let (point, lead_point, flight_seconds) = aim_solution
            .map(|solution| (solution.point, solution.lead_point, solution.flight_seconds))
            .unwrap_or((target.position, target.position, 0.0));
        let direction = point.offset_from(self_position).normalized();
        let aim = AimPlan {
            target_guid: target.guid,
            point,
            lead_point,
            flight_seconds,
            spread_radius: target.hit_radius / self.config.aim_hit_ratio.sqrt() * self.spread_scale,
            intended_hit_ratio: self.config.aim_hit_ratio,
            direction,
        };

        let fire = selected_weapon.map(|(weapon_index, solution)| {
            let weapon = &weapons[weapon_index];
            let radial_fraction = ((self.aim_sample_index % AIM_RADIAL_STRATA) as f32 + 0.5)
                / AIM_RADIAL_STRATA as f32;
            let angular_fraction = (((self.aim_sample_index as f64) * GOLDEN_ANGLE_TURNS
                + self.aim_phase_turns as f64)
                .fract()) as f32;
            let aim_point = aim.sample_aim(radial_fraction, angular_fraction);
            self.aim_sample_index += 1;
            let shot_id = ShotId(self.next_shot_id);
            self.next_shot_id += 1;
            self.last_fire_time = Some(self.clock_seconds);
            self.next_fire_delay = match self.volley_mode {
                VolleyMode::Burst => self.burst_interval(),
                VolleyMode::Stagger => {
                    self.volley_interval(target, solution.flight_seconds, weapon, distance)
                }
            };
            #[cfg(test)]
            {
                self.volley_shot_index = if self.volley_shot_index >= 3 {
                    0
                } else {
                    self.volley_shot_index + 1
                };
            }
            self.last_fire_moving = target.velocity.planar_length() > 0.5;
            FireCommand {
                shot_id,
                weapon_slot: weapon.slot,
                target_guid: target.guid,
                aim_point,
            }
        });

        let jet = if combat.may_act {
            abilities.iter().find_map(|ability| {
                if ability.role != AbilityRole::Hercules
                    || !ability.ready
                    || ability.block_guid == 0
                {
                    return None;
                }
                let force_id = ability.force_id?;
                self.catalog.get(ability.block_type_id)?;
                Some(LaunchJet {
                    block_guid: ability.block_guid,
                    force_id,
                })
            })
        } else {
            None
        };

        BotCommand {
            target_guid: Some(target.guid),
            aim: Some(aim),
            movement: if combat.may_act {
                if let Some(plan) = flank {
                    MovementCommand {
                        forward: 1.0,
                        strafe: 0.0,
                        preferred_distance: self.config.preferred_distance,
                        flank: Some(plan),
                    }
                } else {
                    MovementCommand {
                        forward,
                        strafe: self.strafe_sign,
                        preferred_distance: self.config.preferred_distance,
                        flank: None,
                    }
                }
            } else {
                MovementCommand {
                    forward: 0.0,
                    strafe: 0.0,
                    preferred_distance: self.config.preferred_distance,
                    flank: None,
                }
            },
            fire,
            jet,
        }
    }

    fn aim_solution(
        &self,
        origin: Vec3,
        target: &EnemyTrack,
        projectile: Option<ProjectileSpec>,
        legacy_offset: f32,
    ) -> Option<AimSolution> {
        #[cfg(test)]
        if self.test_aim_mode == TestAimMode::R17 {
            return r17_predict_aim(origin, target, projectile, legacy_offset);
        }
        #[cfg(not(test))]
        let _ = legacy_offset;
        predict_aim(origin, target, projectile)
    }

    fn shield_blocks(&self, origin: Vec3, target: &EnemyTrack) -> bool {
        if !target.front_shield {
            return false;
        }
        let toward = origin.offset_from(target.position).normalized();
        let normal = if target.shield_normal.planar_length() > 1e-4 {
            target.shield_normal.normalized()
        } else if target.forward.planar_length() > 1e-4 {
            target.forward.normalized()
        } else {
            return true;
        };
        normal.dot(toward) > 0.25
    }

    fn choose_flank_side(&self, origin: Vec3, target: &EnemyTrack) -> f32 {
        let to_self = origin.offset_from(target.position);
        let base = if to_self.planar_length() > 1e-4 {
            Vec3::new(to_self.x, 0.0, to_self.z).normalized()
        } else if target.forward.planar_length() > 1e-4 {
            target.forward.normalized()
        } else {
            Vec3::new(0.0, 0.0, 1.0)
        };
        let radius = self.config.preferred_distance.max(1.0);
        let left = target
            .position
            .add(rotate_y(base, FLANK_ARC_RADIANS).scale(radius));
        let right = target
            .position
            .add(rotate_y(base, -FLANK_ARC_RADIANS).scale(radius));
        if origin.distance(left) <= origin.distance(right) {
            1.0
        } else {
            -1.0
        }
    }

    fn flank_plan(&self, origin: Vec3, target: &EnemyTrack, side: f32) -> FlankPlan {
        let to_self = origin.offset_from(target.position);
        let base = if to_self.planar_length() > 1e-4 {
            Vec3::new(to_self.x, 0.0, to_self.z).normalized()
        } else if target.forward.planar_length() > 1e-4 {
            target.forward.normalized()
        } else {
            Vec3::new(0.0, 0.0, 1.0)
        };
        let waypoint = target.position.add(
            rotate_y(base, side.signum() * FLANK_ARC_RADIANS)
                .scale(self.config.preferred_distance.max(1.0)),
        );
        let bearing = (waypoint.x - origin.x).atan2(waypoint.z - origin.z);
        FlankPlan {
            side: if side >= 0.0 { 1 } else { -1 },
            bearing,
            waypoint,
        }
    }

    fn burst_interval(&self) -> f32 {
        BURST_MIN_SECONDS.max(self.tick_seconds)
    }

    fn volley_interval(
        &self,
        target: &EnemyTrack,
        flight_seconds: f32,
        weapon: &WeaponView,
        distance: f32,
    ) -> f32 {
        let moving = target.velocity.planar_length() > 0.5;
        let close = distance < self.config.preferred_distance * 0.5;
        if !moving || close {
            return VOLLEY_MIN_SECONDS;
        }
        let cooldown = weapon.cooldown_seconds.max(0.0);
        (flight_seconds + cooldown * 0.25).clamp(VOLLEY_MIN_SECONDS, VOLLEY_MAX_SECONDS)
    }

    /// Register a shot that the combat layer actually launched. Re-registering
    /// an id, including one already resolved, changes nothing.
    pub fn record_shot(&mut self, shot_id: ShotId) -> bool {
        if self.shot_states.contains_key(&shot_id) {
            return false;
        }
        self.shot_states.insert(shot_id, ShotState::Pending);
        self.shot_moving.insert(shot_id, self.last_fire_moving);
        self.recorded_shots += 1;
        true
    }

    /// Fill the real collision outcome once. Repeated or unknown ids are
    /// ignored and never add another hit.
    pub fn resolve_shot(&mut self, shot_id: ShotId, hit: bool) -> bool {
        if !matches!(self.shot_states.get(&shot_id), Some(ShotState::Pending)) {
            return false;
        }
        self.shot_states.insert(shot_id, ShotState::Resolved);
        self.resolved_shots += 1;
        if hit {
            self.hits += 1;
        }
        if self.shot_moving.remove(&shot_id).unwrap_or(false) {
            self.update_aim_feedback(hit);
        }
        true
    }

    fn update_aim_feedback(&mut self, hit: bool) {
        if hit {
            self.consecutive_hits = self.consecutive_hits.saturating_add(1);
            self.consecutive_misses = 0;
            self.spread_scale = (self.spread_scale * 0.85).max(0.6);
        } else {
            self.consecutive_misses = self.consecutive_misses.saturating_add(1);
            self.consecutive_hits = 0;
            if self.consecutive_misses >= 2 {
                let bump = if self.consecutive_misses >= 4 {
                    1.18
                } else {
                    1.12
                };
                self.spread_scale = (self.spread_scale * bump).min(2.0);
                self.aim_phase_turns = (self.aim_phase_turns + 0.137).fract();
            }
        }
        self.recent_hits.push_back(hit);
        if self.recent_hits.len() > HIT_WINDOW {
            self.recent_hits.pop_front();
        }
        if self.recent_hits.len() >= 4 {
            let rate = self.recent_hits.iter().filter(|hit| **hit).count() as f32
                / self.recent_hits.len() as f32;
            if rate < 0.35 {
                self.spread_scale = (self.spread_scale * 1.10).min(2.0);
                self.aim_phase_turns = (self.aim_phase_turns + 0.061).fract();
            } else if rate > 0.85 {
                self.spread_scale = (self.spread_scale * 0.95).max(0.6);
            }
        }
    }

    pub fn metrics(&self) -> AccuracyMetrics {
        AccuracyMetrics {
            recorded_shots: self.recorded_shots,
            resolved_shots: self.resolved_shots,
            hits: self.hits,
            pending_shots: self.recorded_shots - self.resolved_shots,
        }
    }

    /// Index of the enemy this tick locks. The live room calls it before the
    /// visibility pass so only that single candidate spends a scene ray; the
    /// selection itself reads alive/guid/position only.
    pub(crate) fn selected_target_index(
        &self,
        enemies: &[EnemyTrack],
        origin: Vec3,
    ) -> Option<usize> {
        if self.config.target_mode == TargetMode::Sticky
            && let Some(guid) = self.target
            && let Some(index) = enemies
                .iter()
                .position(|enemy| enemy.alive && enemy.guid == guid)
        {
            return Some(index);
        }

        enemies
            .iter()
            .enumerate()
            .filter(|(_, enemy)| enemy.alive)
            .min_by(|(_, left), (_, right)| {
                left.position
                    .distance_squared(origin)
                    .total_cmp(&right.position.distance_squared(origin))
            })
            .map(|(index, _)| index)
    }

    fn select_target<'a>(&self, enemies: &'a [EnemyTrack], origin: Vec3) -> Option<&'a EnemyTrack> {
        self.selected_target_index(enemies, origin)
            .map(|index| &enemies[index])
    }
}

fn rotate_y(vector: Vec3, radians: f32) -> Vec3 {
    let (sin, cos) = radians.sin_cos();
    Vec3::new(
        vector.x * cos + vector.z * sin,
        0.0,
        -vector.x * sin + vector.z * cos,
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AimSolution {
    point: Vec3,
    lead_point: Vec3,
    flight_seconds: f32,
}

/// Earliest positive time at which a constant-speed straight projectile from
/// `origin` reaches the target's constant-velocity path. This is the 4100
/// `flat_trajectory` case: the quadratic's smaller positive root is the first
/// real crossing, while a negative discriminant means the target outruns the
/// projectile and no shot is valid. The moving-target formulation follows the
/// earliest-intercept approach reviewed in `github.com/YudoTLE/openballistics`.
fn flat_intercept_seconds(origin: Vec3, target: &EnemyTrack, speed: f32) -> Option<f32> {
    let offset = target.position.offset_from(origin);
    let a = target.velocity.dot(target.velocity) - speed * speed;
    let b = 2.0 * offset.dot(target.velocity);
    let c = offset.dot(offset);
    if c <= f32::EPSILON {
        return Some(0.0);
    }
    if a.abs() <= 1e-6 {
        if b >= -1e-6 {
            return None;
        }
        let time = -c / b;
        return (time > 1e-6).then_some(time);
    }
    let discriminant = b * b - 4.0 * a * c;
    if discriminant < 0.0 {
        return None;
    }
    let root = discriminant.sqrt();
    let first = (-b - root) / (2.0 * a);
    let second = (-b + root) / (2.0 * a);
    let earliest = first.min(second);
    let latest = first.max(second);
    if earliest > 1e-6 {
        Some(earliest)
    } else if latest > 1e-6 {
        Some(latest)
    } else {
        None
    }
}

/// Deterministic launch-time intercept. Flat projectiles use the earliest
/// positive root of the constant-speed intercept quadratic. Gravity
/// projectiles keep the recovered drop compensation and require the
/// fixed-point iteration to converge before the policy may fire.
fn predict_aim(
    origin: Vec3,
    target: &EnemyTrack,
    projectile: Option<ProjectileSpec>,
) -> Option<AimSolution> {
    let Some(projectile) = projectile else {
        return Some(AimSolution {
            point: target.position,
            lead_point: target.position,
            flight_seconds: 0.0,
        });
    };
    let speed = projectile.speed.max(1.0);
    let gravity = projectile.gravity.max(0.0);
    if gravity <= f32::EPSILON {
        let flight_seconds = flat_intercept_seconds(origin, target, speed)?;
        let lead_point = target.position.add(target.velocity.scale(flight_seconds));
        return Some(AimSolution {
            point: lead_point,
            lead_point,
            flight_seconds,
        });
    }

    let mut flight_seconds = origin.distance(target.position) / speed;
    let mut lead_point = target.position.add(target.velocity.scale(flight_seconds));
    for _ in 0..2 {
        flight_seconds = origin.distance(lead_point) / speed;
        lead_point = target.position.add(target.velocity.scale(flight_seconds));
    }
    flight_seconds = origin.distance(lead_point) / speed;
    if !flight_seconds.is_finite() {
        return None;
    }
    let drop = 0.5 * gravity * flight_seconds * flight_seconds;
    let point = lead_point.add(Vec3::new(0.0, drop, 0.0));
    Some(AimSolution {
        point,
        lead_point,
        flight_seconds,
    })
}


