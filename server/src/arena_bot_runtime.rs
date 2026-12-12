//! Room-owned autonomous tanks, native messages and server-owned motion.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::arena::combat::{BlockHealth, CombatCatalog, EquipmentControl, JetFuel};
use crate::arena_bots::{
    BotActor, BotDriveConfig, BotEnemy, BotFireIntent, BotJetReady, BotMotionConfig, BotRobotEntry,
    BotRoster, BotWeaponReady, BotWeaponSpec, wheel_drive_tuning,
};

#[cfg(feature = "embedded-arena-geometry")]
use crate::arena_geometry::{GeometryError, KnownBounds};
use crate::arena_geometry::{
    ArenaGeometry, BotGeometryBody, CapsuleBody, GeometryBotWorld, MotionOptions, MovingTankBody,
    blueprint_collision_bounds,
};
use crate::bot_ai::{BotConfig, EnemyTrack, ProjectileSpec, Vec3};
use crate::client_gameplay::ClientSnapshot;
use crate::fields;
use crate::players::{PlayerId, PlayerStore, PlayerStoreError};
use crate::trial_messages::StaticBlueprintData;

#[path = "arena_bot_navigation.rs"]
mod bot_navigation;

use bot_navigation::{
    baked_steer, held_aim, nearest_available_pickup, nearest_objective, objective_slot_point,
    planar_distance, stall_side_step, straight_shortcut,
};

#[path = "arena_bot_force_world.rs"]
mod bot_force_world;
use bot_force_world::ForceWorld;

#[path = "arena_bot_weapon_policy.rs"]
mod bot_weapon_policy;
pub use bot_weapon_policy::bot_grenade_blueprint;
pub(crate) use bot_weapon_policy::bot_weapon_spec;
use bot_weapon_policy::final_plan_weapons;

#[path = "arena_bot_suspension.rs"]
mod bot_suspension;

use bot_suspension::{
    WheelSuspension, extra_clearance, floor_clearance, ground_suspension, probe_origin,
    step_suspension, terrain_capsule, update_owned_floor,
};

/// Fixed private-server bot account and the vehicle resolved from the live
                                                                               /// login id is not the SQLite player id, so both identities are kept explicit.
pub const BOT_ACCOUNT_123_NUMBER: u32 = 123;
pub const BOT_ACCOUNT_123_PLAYER_ID: u32 = 1;
pub const BOT_ACCOUNT_123_GARAGE_MODE: u32 = 4;
/// The account's mode-4 grenade slot. The original 401 `probe-skill` remains
/// untouched; 410 is the dedicated bot vehicle created from recovered preset
/// 90014 (`三头龙`, three real 4100 grenade blocks).
pub const BOT_ACCOUNT_123_BLUEPRINT_ID: u32 = 410;

/// Original 1091 铠鼠 core (`info_block.DATA[1091]`, `skill_armadillo`). Every
/// private-server robot replaces only the core block with this recovered row;
/// the rest of the saved vehicle stays byte-for-byte in the read-only store.
pub const BOT_CORE_BLOCK_TYPE: u32 = 1091;

/// `info_gameplay_3v3_const`: in-place repair is a real prepared/cast channel,
/// the kit trigger is the same 175-unit radius, and repair kits are fast.
pub const REPAIR_PREPARE_SECONDS: f32 = 2.0;
pub const REPAIR_CAST_SECONDS: f32 = 4.0;
pub const REPAIR_DAMAGE_DELAY_SECONDS: f32 = 5.0;

/// Private-server `revive_buff` protection window. The original match rows
/// name buff 1010 but `info_buff` is assembled by script, so the exact
/// duration is not recoverable from the local literal tables. Three seconds
/// matches the native revive move/camera restore window (`info_revive_config_const`
/// MOVE_TIME 2.5 + 0.5) and is overridable through `set_revive_protection`.
pub const DEFAULT_REVIVE_PROTECTION_SECONDS: f32 = 3.0;
pub const REPAIR_KIT_TRIGGER_DISTANCE: f32 = 175.0;
/// Capture robots must actually reach a kit before asking for it. The native
/// 175-unit trigger above stays the human interaction radius; this shorter
/// private-server distance keeps the robot visibly driving/jumping to the kit
/// instead of consuming it across the central island.
pub const BOT_KIT_PICKUP_DISTANCE: f32 = 22.0;
/// A ballistic reach shorter than this would only hop in place or overshoot a
/// nearby kit; close targets use the normal ground drive instead.
const MIN_JUMP_TARGET_DISTANCE: f32 = 45.0;
/// `info_config.HP_RECOVER_RATE` / `HP_RECOVER_DELAY`.
pub const HP_RECOVER_RATE: f32 = 50.0;

/// Original `info_tank_conf` robot template used by every combat robot.
///
/// Row 90 is the original six-foot grenade vehicle: six 3100 mechanical feet
/// (right r0, left r2), two 4100 grenades, two 10010 Hercules jets, the
/// original 4110/5010 equipment and two 7020 shields. Keeping the row intact
/// preserves the native leg rotations; the private server must never replace a
/// leg with 3303070 or invent a second engine/suspension layout.
pub const ORIGINAL_BOT_TANK_ID: u32 = 90;

/// Stable private blueprint id for the robot's in-memory plan. It selects the
/// recovered garage-4 mass/health rows without changing any original module.
pub const CAPTURE_BOT_BLUEPRINT_ID: u32 = 499;

/// The single original robot template for capture, arena and other combat
/// modes. Wonder targets stay on their own recovered 54000-54003 rows.
pub fn original_bot_blueprint() -> StaticBlueprintData {
    let mut plan = crate::world::recovered_tank_blueprint(ORIGINAL_BOT_TANK_ID)
        .expect("embedded info_tank_conf row 90");
    plan.id = CAPTURE_BOT_BLUEPRINT_ID;
    plan.name = "原作六足榴弹".as_bytes().to_vec();
    plan.skill_plan.clear();
    plan
}

pub fn capture_bot_blueprint() -> StaticBlueprintData {
    original_bot_blueprint()
}

fn has_grenade(plan: &StaticBlueprintData) -> bool {
    plan.plan
        .iter()
        .any(|block| (4100..=4102).contains(&block.block_type))
}

/// Recovered 海王盾 modules. Game303 keys the tank block by the same uint32
/// grid hash Game301 uses, not by the scene block GUID.
fn is_shield_block(block_type: u32) -> bool {
    matches!(block_type, 7020..=7022 | 1007020..=1007022)
}

fn shield_enable_frames(guid: u64, plan: &crate::trial_messages::BlueprintData) -> Vec<Vec<u8>> {
    plan.plan
        .iter()
        .filter(|block| is_shield_block(block.block_type))
        .filter_map(|block| {
            let position = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
            Some(crate::arena_messages::combat_sync_shield(
                guid,
                crate::arena::combat::grid_position_key(position),
                true,
                1.0,
            ))
        })
        .collect()
}

fn combat_health_frames(guid: u64, health: &BTreeMap<u32, BlockHealth>) -> Vec<Vec<u8>> {
    let mut frames = Vec::with_capacity(health.len() * 2);
    for (key, block) in health {
        frames.push(crate::arena_messages::combat_hp(guid, *key, block.hp));
        frames.push(crate::arena_messages::combat_hp_status(
            guid,
            *key,
            crate::arena::combat::hp_status(block.hp, block.max_hp),
        ));
    }
    frames
}

/// Private-server core policy: replace every saved core cell with the recovered
/// 1091 铠鼠 core on a private copy. Scene GUIDs, positions, rotations, skins,
/// legs, wheels, tracks and engines are preserved; the player store is never
/// modified.
pub fn recovered_bot_core_plan(plan: &StaticBlueprintData) -> StaticBlueprintData {
    let mut plan = plan.clone();
    for block in &mut plan.plan {
        if crate::arena::combat::is_core(block.block_type) {
            block.block_type = BOT_CORE_BLOCK_TYPE;
        }
    }
    plan
}

/// Apply every bot-only module transform before binding skill positions.
fn final_bot_plan(plan: &StaticBlueprintData, catalog: &CombatCatalog) -> StaticBlueprintData {
    let plan = recovered_bot_core_plan(plan);
    catalog.with_default_skill_plan_for(&plan, EquipmentControl::AutonomousRobot)
}

/// The one final robot plan used by every non-wonder mode. The original module
/// list is transformed exactly once (core policy) before the autonomous skill
/// plan is bound, so the 540 and 1000 frames always reference the same blocks.
pub fn unified_bot_plan(catalog: &CombatCatalog) -> StaticBlueprintData {
    final_bot_plan(&original_bot_blueprint(), catalog)
}

/// The 24 entries of `share/ortho_rotation.nxs` `_mul_dict`, in rotation
/// order. Each triple maps local X, Y and Z to the signed output axis.
const ORTHO_ROTATION_BASIS: [[i8; 3]; 24] = [
    [1, 2, 3],
    [-3, 2, 1],
    [-1, 2, -3],
    [3, 2, -1],
    [-1, -2, 3],
    [3, -2, 1],
    [1, -2, -3],
    [-3, -2, -1],
    [2, -1, 3],
    [3, -1, -2],
    [-2, -1, -3],
    [-3, -1, 2],
    [-2, 1, 3],
    [-3, 1, -2],
    [2, 1, -3],
    [3, 1, 2],
    [1, 3, -2],
    [2, 3, 1],
    [-1, 3, 2],
    [-2, 3, -1],
    [1, -3, 2],
    [-2, -3, 1],
    [-1, -3, -2],
    [2, -3, -1],
];

pub(crate) fn rotate_ortho_position(rotation: u8, local: [f32; 3]) -> Option<[f32; 3]> {
    let basis = *ORTHO_ROTATION_BASIS.get(rotation as usize)?;
    let mut rotated = [0.0; 3];
    for (axis, component) in basis.into_iter().zip(local) {
        rotated[axis.unsigned_abs() as usize - 1] += f32::from(axis.signum()) * component;
    }
    Some(rotated)
}

/// Seat offset of one squad member around the room entrance.
///
/// The recovered formation lists four seats. A fifth robot used to wrap back
/// onto seat 0 and spawn inside the first hull, which made the squad look like
/// it all came from one centre point. Overflow seats repeat the recovered
/// pattern rotated 90 degrees about the entrance, so every seat keeps the same
/// distance from the entrance and no two hulls share a pose.
fn squad_offset(offsets: &[[f32; 3]], index: usize) -> Option<[f32; 3]> {
    if offsets.is_empty() {
        return None;
    }
    let mut offset = offsets[index % offsets.len()];
    let rings = index / offsets.len();
    for _ in 0..rings {
        // Quarter turn around the entrance: (x, z) -> (z, -x).
        offset = [offset[2], offset[1], -offset[0]];
    }
    Some(offset)
}

/// Pick the fastest surviving `info_wheel` row and count every wheel, track and
/// mechanical-foot contact. The fastest row supplies the unloaded speed cap
/// while every contact contributes thrust and grip.
fn primary_movement_spec(
    catalog: &CombatCatalog,
    plan: &crate::trial_messages::BlueprintData,
) -> Option<(&'static crate::wheel_catalog::WheelSpec, usize)> {
    let garage = crate::blueprints::garage_mode(plan.id);
    let mut best: Option<&'static crate::wheel_catalog::WheelSpec> = None;
    let mut contacts = 0usize;
    for block in &plan.plan {
        if crate::arena::combat::is_core(block.block_type) {
            continue;
        }
        let Some(spec) = catalog.wheel_spec(garage, block.block_type) else {
            continue;
        };
        contacts += catalog
            .wheel_positions(garage, block.block_type, 0)
            .map_or(1, |positions| positions.len())
            .max(1);
        let speed = spec.radius * spec.max_rpm;
        if best.is_none_or(|best| speed > best.radius * best.max_rpm) {
            best = Some(spec);
        }
    }
    best.map(|spec| (spec, contacts))
}

fn derived_drive(
    catalog: &CombatCatalog,
    plan: &crate::trial_messages::BlueprintData,
    mass: f32,
    base: BotMotionConfig,
) -> (BotMotionConfig, BotDriveConfig) {
    // Evaluation and presentation fixtures use a zero speed as an explicit
    // "hold this body still" control. Production policies always carry the
    // recovered 120-unit default, so this does not mask real wheel rows.
    if base.speed <= 0.0 {
        return (base, BotDriveConfig::for_motion(base));
    }
    let Some((spec, contacts)) = primary_movement_spec(catalog, plan) else {
        return (base, BotDriveConfig::for_motion(base));
    };
    let tuning = wheel_drive_tuning(spec, mass, contacts);
    let motion = BotMotionConfig {
        tick_dt: base.tick_dt,
        speed: tuning.speed,
        turn_rate: if base.turn_rate <= 0.0 {
            0.0
        } else {
            tuning.turn_rate
        },
    };
    (
        motion,
        BotDriveConfig::for_wheel(spec, mass, contacts, motion),
    )
}

fn jet_fuel_pools(actor: &BotActor) -> BTreeMap<u64, JetFuel> {
    actor
        .jets()
        .into_iter()
        .map(|jet| (jet.equipped.block_guid, JetFuel::new(&jet.equipped.config)))
        .collect()
}

fn total_hp(health: &BTreeMap<u32, BlockHealth>) -> u32 {
    health.values().map(|block| u32::from(block.hp)).sum()
}

fn max_hp(health: &BTreeMap<u32, BlockHealth>) -> u32 {
    health.values().map(|block| u32::from(block.max_hp)).sum()
}

/// Rebuild one damaged robot from its full starting plan. This is the shared
/// repair completion used by the in-place channel and by repair-kit pickup:
/// the same scene entity GUID and instantiated block GUIDs are restored, the
/// position, heading and jump cooldown survive, and the Hercules fuel pool is
/// not refilled. Game206 updates the native collision body's upright pose.
fn restore_bot_damage(
    guid: u64,
    state: &mut BotState,
    actor: &mut BotActor,
    catalog: &CombatCatalog,
) -> Result<Vec<Vec<u8>>, BotRuntimeError> {
    let plan = state.respawn_plan.clone();
    actor
        .restore_plan(plan.clone(), &catalog.hercules, &state.policy.weapons)
        .map_err(BotRuntimeError::Spawn)?;
    let mass = crate::arena_messages::plan_mass(catalog, &plan);
    actor.set_mass(mass);
    state.policy.physics.mass = mass;
    state.health = catalog
        .initial_health(crate::blueprints::garage_mode(plan.id), &plan)
        .map_err(BotRuntimeError::Health)?;
    state.shields.clear();
    state.last_total_hp = total_hp(&state.health);
    state.last_damage = Instant::now();
    state.repair = None;
    actor.upright_after_repair();
    let pose = actor.snapshot();
    let mut frames = vec![
        crate::arena_messages::update_tank_plan(
            guid,
            &plan,
            mass,
            crate::trial_messages::TankUpdateSource::Init3,
            catalog,
            crate::blueprints::garage_mode(plan.id),
        )
        .map_err(BotRuntimeError::Encode)?,
        crate::arena_messages::update_pos(guid, pose.pos, pose.rotation),
    ];
    frames.extend(combat_health_frames(guid, &state.health));
    frames.extend(shield_enable_frames(guid, &plan));
    Ok(frames)
}

/// Local +Z rotated by the original 24 OrthoRotation encodings. The signed
/// axis is the third element of `share/ortho_rotation._mul_dict`; it agrees
/// with the client's Euler matrix and vector-times-matrix native paths.
pub fn jet_local_directions() -> BTreeMap<u8, [f32; 3]> {
    ORTHO_ROTATION_BASIS
        .into_iter()
        .enumerate()
        .map(|(rotation, basis)| {
            let axis = basis[2];
            let mut direction = [0.0; 3];
            direction[axis.unsigned_abs() as usize - 1] = f32::from(axis.signum());
            (rotation as u8, direction)
        })
        .collect()
}

/// Explicit private-server Newton integration. Native continuous-force decay
/// is linear per frame after the active window, while velocity is integrated
/// over the server tick. Mass and force damping retain recovered catalog values.
#[derive(Clone, Debug)]
pub struct BotPhysicsPolicy {
    pub mass: f32,
    pub gravity: f32,
    pub force_unit: f32,
    /// Original frames advanced by one server tick for force decay.
    pub frames_per_tick: u32,
    pub jet_burst_ticks: u32,
    pub jet_rest_ticks: u32,
    /// Recovered blueprint rotation -> rotated local +z. Unknown rotations
    /// cannot launch; there is no identity fallback.
    pub jet_local_directions: BTreeMap<u8, [f32; 3]>,
}

#[derive(Clone)]
pub struct BotSpawnPolicy {
    pub desired_bots: usize,
    pub initial: ClientSnapshot,
    /// Scene targets keep the exact Game540 pose and do not run combat AI.
    pub stationary: bool,
    /// Hold a fresh robot on the entrance plane. Rooms that own scene
    /// triangles clear this so the sweep settles the tank on the exported
    /// surface instead of the entrance height.
    pub pin_entrance_plane: bool,
    /// Optional private-server formation offsets from the scene entrance.
    pub spawn_offsets: Vec<[f32; 3]>,
    pub entry: BotRobotEntry,
    pub combat: BotConfig,
    pub motion: BotMotionConfig,
    pub body: CapsuleBody,
    pub collision: MotionOptions,
    pub physics: BotPhysicsPolicy,
    /// Explicitly converted weapon inputs. Entries win for matching block
    /// types; attack blocks missing here are resolved from the slot's final
    /// plan and the recovered autonomous weapon row.
    pub weapons: Vec<BotWeaponSpec>,
    /// Original per-robot scene configuration (pose, template id and Game540
    /// entry fields). Empty keeps the uniform template + offset squad.
    pub slots: Vec<BotSpawnSlot>,
}

/// One original scene robot: the `info_tank_conf` preset that supplies the
/// model, its exact scene pose and its Game540 attributes.
#[derive(Clone)]
pub struct BotSpawnSlot {
    pub plan: StaticBlueprintData,
    pub pos: [f32; 3],
    pub rotation: [f32; 4],
    pub entry: BotRobotEntry,
}

#[derive(Debug)]
pub enum BotRuntimeError {
    InvalidPracticeTarget,
    Health(crate::arena::combat::CombatError),
    Spawn(crate::arena_bots::BotSpawnError),
    Encode(fields::FieldError),
    Store(PlayerStoreError),
}

impl std::fmt::Display for BotRuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "arena bot runtime: {self:?}")
    }
}

impl std::error::Error for BotRuntimeError {}

#[derive(Default)]
pub struct BotRoomTick {
    /// Saved native messages; the identity layer owns sequencing and delivery.
    pub saved: Vec<Vec<u8>>,
    /// Game108 is unsaved and must be delivered with sequence zero.
    pub physics: Vec<Vec<u8>>,
    /// Accepted shots with a geometric prediction, not authoritative telemetry.
    pub shots: Vec<BotShotOutcome>,
    /// Robots that reached a real repair kit this tick. The mode/identity
    /// layer owns validation and the native consume+repair transition.
    pub pickup_requests: Vec<BotPickupRequest>,
}

/// A server-owned projectile remains in flight independently of its shooter.
pub struct BotProjectile {
    pub intent: BotFireIntent,
    pub weapon_type: u32,
    pub damage: u16,
    pub position: [f32; 3],
    pub velocity: [f32; 3],
    pub remaining: f32,
}

/// Deterministic result of reconciling robots against the current human count.
#[derive(Default)]
pub struct BotReconcile {
    pub added: Vec<u64>,
    pub removed: Vec<u64>,
    pub added_frames: Vec<Vec<u8>>,
    pub removed_frames: Vec<Vec<u8>>,
}

impl BotReconcile {
    pub fn into_frames(self) -> Vec<Vec<u8>> {
        let mut frames = self.removed_frames;
        frames.extend(self.added_frames);
        frames
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotShotOutcome {
    pub intent: BotFireIntent,
    pub hit: bool,
}

/// One room-owned objective the robots may contest. `owner_team == 0` is
/// neutral; otherwise 1/2 is the current controlling team.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotObjective {
    pub position: [f32; 3],
    pub radius: f32,
    pub owner_team: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BotPickupKind {
    RepairKit,
}

/// One real native pickup entity (Game1299 `create_repair_kit`). The room
/// owns creation, consumption and `available`; robots only navigate to it and
/// request the pickup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BotPickup {
    pub guid: u64,
    pub position: [f32; 3],
    pub kind: BotPickupKind,
    pub available: bool,
}

/// A robot reached `BOT_KIT_PICKUP_DISTANCE` of the kit. The identity/mode
/// layer must validate the kit, consume it and apply the native repair; the
/// bot runtime never adds HP for a kit by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BotPickupRequest {
    pub bot_guid: u64,
    pub pickup_guid: u64,
}

struct RepairChannel {
    started_at: Instant,
}

struct ServerForce {
    block_guid: u64,
    direction: [f32; 3],
    magnitude: f32,
    decrease_per_frame: f32,
    remaining_ticks: u32,
}

struct BotState {
    policy: BotSpawnPolicy,
    entry: BotRobotEntry,
    respawn_plan: crate::trial_messages::BlueprintData,
    /// Recovered wheel/leg suspension. `None` keeps the human floor policy for
    /// a hull with no movement module.
    suspension: Option<WheelSuspension>,
    /// Accepted hover clearance and its rate, integrated from spring/damper.
    suspension_hover: f32,
    suspension_hover_velocity: f32,
    /// Last measured fraction of contacts standing on real ground.
    suspension_support: f32,
    /// Support probes run at 10 Hz; hover still integrates every tick.
    suspension_probe_phase: u8,
    /// True once the suspension model pinned this robot's floor from its own
    /// probes, so later probes may follow the surface.
    suspension_floor_owned: bool,
    /// Final-approach lane (left / centre / right) around a capture tower.
    /// Six robots share three lanes per team instead of one point.
    approach_slot: u8,
    /// Six-slot capture squad (600/604): `enable_team` scene slot. These robots
    /// drive their normal approach and get pit-safe ground steps; other modes
    /// keep the previous jump/step policy.
    capture_slot: bool,
    /// Own scene spawn pose, reused by a normal capture revive so a robot that
    /// fell into the surrounding void does not revive on the pit floor.
    home: [f32; 3],
    health: BTreeMap<u32, BlockHealth>,
    /// Independent `shield` attribute of each 海王盾 block, keyed by the
    /// Game301/303 block hash. Cleared on revive so the next settlement seeds
    /// a full pool from the recovered capacity.
    shields: crate::combat_shield::OrdinaryShieldLedger,
    target: Option<u64>,
    velocity: [f32; 3],
    /// World-space force accumulated since the previous physics tick.
    magnet_force: [f32; 3],
    forces: BTreeMap<u32, ServerForce>,
    rest: BTreeMap<u64, u32>,
    /// Authoritative Hercules pools keyed by the equipped block GUID.
    jet_fuel: BTreeMap<u64, JetFuel>,
    /// Original in-place repair channel (prepare + cast).
    repair: Option<RepairChannel>,
    last_damage: Instant,
    last_total_hp: u32,
    /// Full starting capacity, including blocks that later left the chassis.
    /// Damage on a missing module must not look like a full-health tank.
    initial_max_hp: u32,
    initial_blocks: usize,
    jump_ready_at: Instant,
    last_kit_request: Option<Instant>,
    /// Island-edge ground sample for the last accepted x/z of a capture bot.
    /// The same column is not raycast again while the hull stands still; a
    /// respawn or knockback changes x/z and misses the exact key.
    island_ground: Option<([f32; 2], Option<f32>)>,
    /// Held capture route aim: waypoint, adoption time and the goal it serves.
    /// Re-snapping the full route every tick made mid-slope hulls swing
    /// between two neighbouring nodes without gaining ground.
    route_aim: Option<([f32; 3], Instant, [f32; 3])>,
    /// Grounded stall watchdog: best remaining distance, when it was seen and
    /// the x/z it was seen at. A hull still moving along an arc is not stalled.
    stall: Option<(f32, Instant, [f32; 2])>,
    /// Temporary side-step aim used to break a blocked approach.
    sidestep: Option<([f32; 3], Instant)>,
    side_flip: bool,
    /// Cached same-level straight walk validity toward the tower and when it
    /// was last probed. Wide low spawn ground can make the baked route go the
    /// long way round; this is recomputed at most every 0.4 s, never per frame.
    shortcut: Option<bool>,
    shortcut_at: Option<Instant>,
    /// `revive_buff` window (match table `revive_buff: 1010`) that starts when
    /// this robot respawns. Damage is discarded until it expires, so a robot
    /// cannot be killed again on its own spawn point.
    protected_until: Option<Instant>,
    /// Observer melee/drill toggle expiry per firing block.
    melee_until: BTreeMap<u64, (u32, Instant)>,
}

/// One scene lifecycle owns both active bots and issued-force proofs. Proofs
/// survive bot replacement so delayed observer1026 cannot impersonate an owner.
#[derive(Default)]
pub struct RoomBotRuntime {
    roster: BotRoster,
    states: BTreeMap<u64, BotState>,
    stage_npc: Option<u64>,
    stage_aim_points: BTreeMap<u64, Vec<[f32; 3]>>,
    issued: BTreeMap<u32, u64>,
    /// `s_tank_revive` protection window. The original `revive_buff` 1010 row
    /// is built by script and its duration is not in the decodable literal
    /// tables, so the server keeps it configurable and documents the private
    /// default instead of claiming an original value.
    revive_protection_seconds: Option<f32>,
    /// Previous tick position per human enemy, used to derive their velocity.
    human_positions: BTreeMap<u64, [f32; 3]>,
    pub projectiles: Vec<BotProjectile>,
    /// Recovered downward acceleration of each fired weapon body. The shell
    /// itself keeps the native `BotProjectile` shape because the identity
    /// layer also constructs that struct; gravity travels beside it.
    projectile_gravity: BTreeMap<u32, f32>,
    objectives: Vec<BotObjective>,
    pickups: Vec<BotPickup>,
    repair_prepare: Option<f32>,
    repair_cast: Option<f32>,
    repair_delay: Option<f32>,
}

/// Original arena floor and the fixture wall used by the reviewed collision
/// queries. This default feature keeps the local/offline executable's existing
/// geometry; release builds can supply scene geometry externally.
#[cfg(feature = "embedded-arena-geometry")]
pub fn recovered_arena_geometry() -> Result<ArenaGeometry, GeometryError> {
    #[derive(serde::Deserialize)]
    struct Bundle {
        vertices: Vec<[f32; 3]>,
        indices: Vec<[u32; 3]>,
    }
    #[derive(serde::Deserialize)]
    struct Fixture {
        floor: Bundle,
        wall: Bundle,
    }
    let mut fixture: Fixture = serde_json::from_slice(include_bytes!("../defaults/native-geometry-fixture.json"))
    .map_err(GeometryError::Json)?;
    let offset = fixture.floor.vertices.len() as u32;
    fixture
        .wall
        .indices
        .iter_mut()
        .flatten()
        .for_each(|index| *index += offset);
    fixture.floor.vertices.extend(fixture.wall.vertices);
    fixture.floor.indices.extend(fixture.wall.indices);
    let bundle = serde_json::json!({
        "coordinateSystem": "native_xyz",
        "policy": "private_server_model_triangles",
        "vertices": fixture.floor.vertices,
        "indices": fixture.floor.indices,
    });
    ArenaGeometry::from_bundle(
        &serde_json::to_vec(&bundle).map_err(GeometryError::Json)?,
        KnownBounds {
            min: [-20_000.0; 3],
            max: [20_000.0; 3],
        },
    )
}

/// Read the account's selected vehicle in one garage mode. A missing account,
/// an empty selection or malformed stored data is represented as `None` so the
/// room can keep its recovered preset. Database failures remain visible.
pub fn selected_account_blueprint(
    store: &PlayerStore,
    account: u32,
    garage_mode: u32,
) -> Result<Option<StaticBlueprintData>, BotRuntimeError> {
    if let Some(plan) = configured_account_blueprint(store, account, garage_mode)? {
        return Ok(Some(plan));
    }
    // Fallback: the newest saved vehicle of this garage mode, whoever owns it.
    // A LAN account created after deployment therefore becomes the robot
    // template without editing server configuration.
    let Some((_, record)) = store
        .latest_blueprint(garage_mode)
        .map_err(BotRuntimeError::Store)?
    else {
        return Ok(None);
    };
    Ok(crate::blueprint_codec::decode_static_blueprint(&record.native_data).ok())
}

/// Blueprint explicitly selected by one configured account.
fn configured_account_blueprint(
    store: &PlayerStore,
    account: u32,
    garage_mode: u32,
) -> Result<Option<StaticBlueprintData>, BotRuntimeError> {
    if account == 0 {
        return Ok(None);
    }
    selected_blueprint_for_player(store, bot_player_id(account), garage_mode)
}

fn bot_player_id(account: u32) -> u32 {
    if account == BOT_ACCOUNT_123_NUMBER {
        BOT_ACCOUNT_123_PLAYER_ID
    } else {
        account
    }
}

/// Read-only lookup of one player's selected blueprint in one garage mode.
pub fn selected_blueprint_for_player(
    store: &PlayerStore,
    player_id: u32,
    garage_mode: u32,
) -> Result<Option<StaticBlueprintData>, BotRuntimeError> {
    let player = PlayerId::from_i64(i64::from(player_id));
    let selected = match store.selected_blueprint(player, garage_mode) {
        Ok(selected) => selected,
        Err(PlayerStoreError::NotFound) => return Ok(None),
        Err(error) => return Err(BotRuntimeError::Store(error)),
    };
    let Some(blueprint_id) = selected else {
        return Ok(None);
    };
    let record = store
        .blueprints(player, garage_mode)
        .map_err(BotRuntimeError::Store)?
        .into_iter()
        .find(|record| record.id == blueprint_id);
    let Some(record) = record else {
        return Ok(None);
    };
    Ok(crate::blueprint_codec::decode_static_blueprint(&record.native_data).ok())
}

/// Read-only lookup of one exact blueprint record. `None` covers a missing
/// account, a missing slot and malformed stored bytes without creating or
/// rewriting anything.
pub fn load_bot_blueprint(
    store: &PlayerStore,
    player_id: u32,
    garage_mode: u32,
    blueprint_id: u32,
) -> Result<Option<StaticBlueprintData>, BotRuntimeError> {
    let player = PlayerId::from_i64(i64::from(player_id));
    let record = match store.blueprints(player, garage_mode) {
        Ok(records) => records.into_iter().find(|record| record.id == blueprint_id),
        Err(PlayerStoreError::NotFound) => None,
        Err(error) => return Err(BotRuntimeError::Store(error)),
    };
    Ok(record.and_then(|record| {
        crate::blueprint_codec::decode_static_blueprint(&record.native_data).ok()
    }))
}

/// The fixed account-123 grenade vehicle used by private-server robots. This
/// always reads garage mode 4 / blueprint 410 for player 1 and never falls back
/// to a different mode's newest vehicle.
pub fn load_bot_account_123_blueprint(
    store: &PlayerStore,
) -> Result<Option<StaticBlueprintData>, BotRuntimeError> {
    Ok(load_bot_blueprint(
        store,
        BOT_ACCOUNT_123_PLAYER_ID,
        BOT_ACCOUNT_123_GARAGE_MODE,
        BOT_ACCOUNT_123_BLUEPRINT_ID,
    )?
    .filter(has_grenade))
}

/// Account-123's saved grenade vehicle first, then the same recovered 4100
/// layout. A non-grenade selection can never silently replace this contract.
pub fn resolve_bot_account_123_blueprint(
    store: &PlayerStore,
    _preset: &StaticBlueprintData,
) -> Result<StaticBlueprintData, BotRuntimeError> {
    Ok(load_bot_account_123_blueprint(store)?.unwrap_or_else(bot_grenade_blueprint))
}

/// Account selection first, recovered preset second.
pub fn resolve_bot_blueprint(
    store: &PlayerStore,
    account: u32,
    garage_mode: u32,
    preset: &StaticBlueprintData,
) -> Result<StaticBlueprintData, BotRuntimeError> {
    if account == BOT_ACCOUNT_123_NUMBER {
        return resolve_bot_account_123_blueprint(store, preset);
    }
    Ok(selected_account_blueprint(store, account, garage_mode)?.unwrap_or_else(|| preset.clone()))
}

impl RoomBotRuntime {
    pub(crate) fn enable_first_stage_aim(&mut self, guid: u64) {
        self.stage_npc = Some(guid);
    }

    pub(crate) fn first_stage_npc(&self) -> Option<u64> {
        self.stage_npc
    }

    pub(crate) fn set_first_stage_aim_points(&mut self, points: BTreeMap<u64, Vec<[f32; 3]>>) {
        self.stage_aim_points = points;
    }
    /// Recovered gravity of one weapon body used by the legacy projectile
    /// integrator (`0.0` for the straight bomb-projector rows).
    pub fn projectile_gravity(&self, weapon_type: u32) -> f32 {
        self.projectile_gravity
            .get(&weapon_type)
            .copied()
            .unwrap_or(0.0)
    }

    pub fn new() -> Self {
        Self::default()
    }
    /// Room-owned capture points and repair kits for this tick. Passing empty
    /// vectors is equivalent to the legacy behavior. The room owns creation,
    /// status and consumption of every pickup GUID.
    pub fn set_match_targets(&mut self, objectives: Vec<BotObjective>, pickups: Vec<BotPickup>) {
        self.objectives = objectives;
        self.pickups = pickups;
    }

    pub fn clear_match_targets(&mut self) {
        self.objectives.clear();
        self.pickups.clear();
    }

    /// Length of the `revive_buff` window that starts on every revive.
    /// `0.0` disables it; `None` restores the private default.
    pub fn set_revive_protection(&mut self, seconds: Option<f32>) {
        self.revive_protection_seconds = seconds.map(|seconds| seconds.clamp(0.0, 30.0));
    }

    /// Native `revive_buff` window in seconds for this room.
    pub fn revive_protection(&self) -> f32 {
        self.revive_protection_seconds
            .unwrap_or(DEFAULT_REVIVE_PROTECTION_SECONDS)
    }

    /// True while this robot's revive protection still discards damage.
    pub fn is_protected(&self, guid: u64) -> bool {
        self.states
            .get(&guid)
            .and_then(|state| state.protected_until)
            .is_some_and(|until| Instant::now() < until)
    }

    /// Opens the revive-protection window for one robot. Used by the room when
    /// a mode revives a robot outside `RoomBotRuntime::revive`.
    pub fn protect_robot(&mut self, guid: u64, seconds: f32) {
        let seconds = seconds.clamp(0.0, 30.0);
        let Some(state) = self.states.get_mut(&guid) else {
            return;
        };
        state.protected_until =
            (seconds > 0.0).then(|| Instant::now() + Duration::from_secs_f32(seconds));
    }

    /// Remaining protection in seconds, for presentation and tests.
    pub fn protection_remaining(&self, guid: u64) -> Option<f32> {
        let until = self.states.get(&guid)?.protected_until?;
        let remaining = until.saturating_duration_since(Instant::now());
        (remaining > Duration::ZERO).then(|| remaining.as_secs_f32())
    }

    /// Applies one block hit through the same authoritative HP map the room
    /// uses, and drops the hit while the robot is inside its revive window.
    pub fn apply_block_hit(
        &mut self,
        guid: u64,
        block_hash: u32,
        damage: u16,
    ) -> Option<crate::arena::combat::BlockHit> {
        if self.is_protected(guid) {
            return None;
        }
        let state = self.states.get_mut(&guid)?;
        crate::arena::combat::apply_hit(&mut state.health, block_hash, damage)
    }

    /// Settle one Game3023 against a robot's ordinary 海王盾 block. The pool
    /// is seeded from the live block table on first use.
    pub fn absorb_shield(
        &mut self,
        guid: u64,
        block_hash: u32,
        damage: f32,
    ) -> Option<crate::combat_shield::OrdinaryShieldHit> {
        if self.is_protected(guid) {
            return None;
        }
        let state = self.states.get_mut(&guid)?;
        let blocks: Vec<(u32, u32)> = state
            .health
            .iter()
            .map(|(hash, block)| (*hash, block.block_type))
            .collect();
        state.shields.sync_blocks(blocks);
        state.shields.absorb(block_hash, damage)
    }

    pub(crate) fn ordinary_shield_active(&self, guid: u64, block_hash: u32) -> Option<bool> {
        let pool = self.states.get(&guid)?.shields.get(block_hash)?;
        Some(pool.enabled && pool.remaining > 0.0)
    }

    /// Advance every robot's ordinary-shield pools by `seconds` and return the
    /// Game303 states that crossed the sync step.
    pub fn tick_shields(
        &mut self,
        seconds: f32,
    ) -> Vec<(u64, u32, crate::combat_shield::ShieldSync)> {
        let mut frames = Vec::new();
        for (guid, state) in self.states.iter_mut() {
            let blocks: Vec<(u32, u32)> = state
                .health
                .iter()
                .map(|(hash, block)| (*hash, block.block_type))
                .collect();
            state.shields.sync_blocks(blocks);
            for (block_hash, sync) in state.shields.advance(seconds) {
                frames.push((*guid, block_hash, sync));
            }
        }
        frames
    }

    /// Test/evaluation hook for the recovered channel timings. Production
    /// leaves the defaults from `info_gameplay_3v3_const`.
    pub fn set_repair_timing(&mut self, prepare: f32, cast: f32, damage_delay: f32) {
        self.repair_prepare = Some(prepare.max(0.0));
        self.repair_cast = Some(cast.max(0.0));
        self.repair_delay = Some(damage_delay.max(0.0));
    }

    fn repair_timings(&self) -> (f32, f32, f32) {
        (
            self.repair_prepare.unwrap_or(REPAIR_PREPARE_SECONDS),
            self.repair_cast.unwrap_or(REPAIR_CAST_SECONDS),
            self.repair_delay.unwrap_or(REPAIR_DAMAGE_DELAY_SECONDS),
        )
    }
    pub fn guids(&self) -> Vec<u64> {
        self.states.keys().copied().collect()
    }
    pub fn actor(&self, guid: u64) -> Option<&BotActor> {
        self.roster.get(guid)
    }
    pub fn actor_mut(&mut self, guid: u64) -> Option<&mut BotActor> {
        self.roster.get_mut(guid)
    }
    /// Scene targets with a fixed Game540 pose do not run the physics tick.
    pub(crate) fn can_receive_magnet_force(&self, guid: u64) -> bool {
        self.states
            .get(&guid)
            .is_some_and(|state| !state.policy.stationary)
            && self.roster.get(guid).is_some_and(BotActor::is_alive)
    }

    /// The accepted pose already includes external-force displacement on all
    /// axes; adding the separate force velocity again would double count it.
    pub(crate) fn magnet_motion_snapshot(&self, guid: u64) -> Option<ClientSnapshot> {
        if !self.can_receive_magnet_force(guid) {
            return None;
        }
        self.actor(guid).map(BotActor::snapshot)
    }

    /// Accumulate a world-space force for one bot physics tick. The force is
    /// in the integrator's units, after any weapon-specific conversion.
    pub(crate) fn queue_magnet_force(&mut self, guid: u64, force: [f32; 3]) -> bool {
        if !self.can_receive_magnet_force(guid) || force.iter().any(|value| !value.is_finite()) {
            return false;
        }
        let state = self.states.get_mut(&guid).expect("checked bot state");
        for (pending, value) in state.magnet_force.iter_mut().zip(force) {
            *pending += value;
        }
        true
    }

    pub fn health(&self, guid: u64) -> Option<&BTreeMap<u32, BlockHealth>> {
        self.states.get(&guid).map(|state| &state.health)
    }
    pub fn entry(&self, guid: u64) -> Option<crate::arena_bots::BotRobotEntry> {
        self.states.get(&guid).map(|state| state.entry)
    }
    pub fn health_mut(&mut self, guid: u64) -> Option<&mut BTreeMap<u32, BlockHealth>> {
        self.states.get_mut(&guid).map(|state| &mut state.health)
    }

    /// Restore one living robot's destroyed blocks and HP from its starting
    /// plan. Returns the native plan, pose and HP frames for the room to
    /// broadcast. Position, heading, velocity, jump cooldown and Hercules fuel
    /// remain unchanged; the repaired body is upright.
    pub fn restore_damage(
        &mut self,
        guid: u64,
        catalog: &CombatCatalog,
    ) -> Result<Vec<Vec<u8>>, BotRuntimeError> {
        let Some(state) = self.states.get_mut(&guid) else {
            return Ok(Vec::new());
        };
        let Some(actor) = self.roster.get_mut(guid) else {
            return Ok(Vec::new());
        };
        if !actor.is_alive() {
            return Ok(Vec::new());
        }
        restore_bot_damage(guid, state, actor, catalog)
    }

    pub fn remove_block(&mut self, guid: u64, block_guid: u64, catalog: &CombatCatalog) {
        let Some(actor) = self.roster.get_mut(guid) else {
            return;
        };
        actor.remove_block(block_guid);
        let mass = crate::arena_messages::plan_mass(catalog, actor.blueprint());
        actor.set_mass(mass);
        if let Some(state) = self.states.get_mut(&guid) {
            state.policy.physics.mass = mass;
            for (force_id, force) in &state.forces {
                if force.block_guid == block_guid {
                    self.issued.remove(force_id);
                }
            }
            state
                .forces
                .retain(|_, force| force.block_guid != block_guid);
            state.rest.remove(&block_guid);
            state.repair = None;
            state.last_damage = Instant::now();
        }
    }

    pub fn mark_dead(&mut self, guid: u64) {
        if let Some(actor) = self.roster.get_mut(guid) {
            actor.set_alive(false);
        }
        if let Some(state) = self.states.get_mut(&guid) {
            for force_id in state.forces.keys() {
                self.issued.remove(force_id);
            }
            state.forces.clear();
            state.velocity = [0.0; 3];
            state.magnet_force = [0.0; 3];
            state.rest.clear();
            state.target = None;
            state.repair = None;
            state.last_kit_request = None;
            state.protected_until = None;
        }
    }

    pub fn revive(
        &mut self,
        guid: u64,
        spawn: Option<[f32; 3]>,
        catalog: &CombatCatalog,
    ) -> Result<(), BotRuntimeError> {
        let protection = self.revive_protection();
        let Some(state) = self.states.get_mut(&guid) else {
            return Ok(());
        };
        let Some(old) = self.roster.get(guid) else {
            return Ok(());
        };
        state.magnet_force = [0.0; 3];
        // A capture robot keeps its own scene slot on revive. The mode's
        // revival position may be the death pose, which is on the void floor
        // after a fall.
        let spawn = if state.capture_slot {
            Some(state.home)
        } else {
            spawn
        };
        let mut snapshot = old.snapshot();
        if let Some(pos) = spawn {
            snapshot.pos = pos;
        }
        snapshot.velocity = [0.0; 3];
        snapshot.angular_velocity = [0.0; 3];
        state.policy.physics.mass = crate::arena_messages::plan_mass(catalog, &state.respawn_plan);
        let (motion, drive) = derived_drive(
            catalog,
            &state.respawn_plan,
            state.policy.physics.mass,
            state.policy.motion,
        );
        state.policy.motion = motion;
        state.suspension = ground_suspension(catalog, &state.respawn_plan);
        let mut actor = BotActor::spawn(
            guid,
            state.respawn_plan.clone(),
            &catalog.hercules,
            snapshot,
            state.policy.combat,
            motion,
            state.policy.weapons.clone(),
        )
        .map_err(BotRuntimeError::Spawn)?;
        actor.set_mass(state.policy.physics.mass);
        actor.set_drive(drive);
        if let Some(suspension) = &state.suspension {
            let clearance = suspension.clearance(1.0);
            let body = terrain_capsule(state.policy.body, Some(suspension));
            actor.set_hover_clearance(extra_clearance(clearance, body));
            state.suspension_hover = clearance;
            state.suspension_hover_velocity = 0.0;
            state.suspension_support = 1.0;
            state.suspension_floor_owned = false;
        }
        if state.policy.pin_entrance_plane {
            actor.set_floor(state.policy.initial.pos[1]);
        }
        state.health = catalog
            .initial_health(
                crate::blueprints::garage_mode(state.respawn_plan.id),
                &state.respawn_plan,
            )
            .map_err(BotRuntimeError::Health)?;
        state.shields.clear();
        state.jet_fuel = jet_fuel_pools(&actor);
        state.repair = None;
        state.last_damage = Instant::now();
        state.last_total_hp = total_hp(&state.health);
        state.initial_max_hp = max_hp(&state.health);
        state.initial_blocks = state.health.len();
        state.jump_ready_at = Instant::now();
        state.last_kit_request = None;
        state.protected_until =
            (protection > 0.0).then(|| Instant::now() + Duration::from_secs_f32(protection));
        self.roster.remove(guid);
        self.roster.insert(actor);
        Ok(())
    }

    /// Pin every robot to the surface the humans currently stand on. The
    /// shared collision fixture only covers the infinite-arena floor pane, so
    /// other scene groups would either sink the squad or leave it floating
    /// above a lower local floor.
    pub fn pin_floor(&mut self, y: f32) {
        for actor in self.roster.iter_mut() {
            actor.set_floor(y);
        }
    }

    /// Pin every robot to the scene profile's surface under its own position.
    /// A robot outside the sampled area keeps its previous floor. A robot that
    /// spawned under the sampled mesh is lifted to the nearest surface, so an
    /// entrance pose below the map cannot keep it buried.
    pub fn pin_ground(&mut self, profile: &crate::scene_ground::SceneGroundProfile) {
        // Deeper than this is a profile coverage gap, not a spawn height; the
        // robot keeps its previous floor instead of being teleported upward.
        const BURIED_LIFT: f32 = 200.0;
        let bodies: Vec<_> = self
            .states
            .iter()
            .map(|(&guid, state)| {
                (
                    guid,
                    floor_clearance(state.policy.body, state.suspension.as_ref()),
                )
            })
            .collect();
        for (guid, body_offset) in bodies {
            let Some(actor) = self.roster.get_mut(guid) else {
                continue;
            };
            let pose = actor.snapshot();
            let height = profile
                .ground_below(pose.pos[0], pose.pos[2], pose.pos[1] + 1.0)
                .or_else(|| {
                    profile.surface_near(pose.pos[0], pose.pos[2], pose.pos[1], BURIED_LIFT)
                });
            if let Some(height) = height {
                actor.set_floor(height + body_offset);
            }
        }
    }

    /// Snap newly spawned robots onto the sampled surface before the first
    /// simulation tick. Existing robots keep the profile only as a floor clamp.
    pub fn snap_ground(&mut self, profile: &crate::scene_ground::SceneGroundProfile) {
        const BURIED_LIFT: f32 = 200.0;
        let bodies: Vec<_> = self
            .states
            .iter()
            .map(|(&guid, state)| {
                (
                    guid,
                    floor_clearance(state.policy.body, state.suspension.as_ref()),
                )
            })
            .collect();
        for (guid, body_offset) in bodies {
            let Some(actor) = self.roster.get_mut(guid) else {
                continue;
            };
            let pose = actor.snapshot();
            let height = profile
                .ground_below(pose.pos[0], pose.pos[2], pose.pos[1] + 1.0)
                .or_else(|| {
                    profile.surface_near(pose.pos[0], pose.pos[2], pose.pos[1], BURIED_LIFT)
                });
            if let Some(height) = height {
                actor.snap_to_floor(height + body_offset);
            }
        }
    }
    pub fn target(&self, guid: u64) -> Option<u64> {
        self.states.get(&guid).and_then(|state| state.target)
    }
    pub fn issued_force_pairs(&self) -> Vec<(u32, u64)> {
        self.issued
            .iter()
            .map(|(&force, &block)| (force, block))
            .collect()
    }
    pub fn accepts_observer_force(&self, force: u32, block: u64) -> bool {
        self.issued.get(&force) == Some(&block)
    }

    /// Call after at least one human's Game4 scene ACK. All reserved human
    /// slots count towards capacity, including humans still entering.
    pub fn reconcile(
        &mut self,
        humans: usize,
        template: &StaticBlueprintData,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
    ) -> Result<Vec<Vec<u8>>, BotRuntimeError> {
        Ok(self
            .reconcile_with_changes(humans, template, catalog, policy)?
            .into_frames())
    }

    pub fn reconcile_with_changes(
        &mut self,
        humans: usize,
        template: &StaticBlueprintData,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
    ) -> Result<BotReconcile, BotRuntimeError> {
        // Preconfigured team slots (capture 600/602/604) carry their own team
        // and home pose, so the squad is matched seat by seat: a seat taken by
        // a real player retires the robot that stood there, never the robot
        // that happened to spawn last.
        if policy
            .slots
            .first()
            .is_some_and(|slot| slot.entry.enable_team != 0)
        {
            return self.reconcile_team_slots(humans, template, catalog, policy);
        }
        let desired = if humans > 0 {
            policy.desired_bots.min(5usize.saturating_sub(humans))
        } else {
            0
        };
        self.reconcile_unthemed(desired, template, catalog, policy)
    }

    /// The infinite-arena policy already accounts for each reserved human.
    pub fn reconcile_infinite_with_changes(
        &mut self,
        humans: usize,
        capacity: usize,
        template: &StaticBlueprintData,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
    ) -> Result<BotReconcile, BotRuntimeError> {
        let desired = if humans > 0 {
            policy.desired_bots.min(capacity.saturating_sub(humans))
        } else {
            0
        };
        self.reconcile_unthemed(desired, template, catalog, policy)
    }

    fn reconcile_unthemed(
        &mut self,
        desired: usize,
        template: &StaticBlueprintData,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
    ) -> Result<BotReconcile, BotRuntimeError> {
        let mut report = BotReconcile::default();
        while self.roster.len() > desired {
            let guid = *self
                .states
                .keys()
                .next_back()
                .expect("bot state and roster agree");
            report.removed_frames.extend(self.remove(guid));
            report.removed.push(guid);
        }
        while self.roster.len() < desired {
            let slot = policy
                .slots
                .get(self.roster.len())
                .or_else(|| policy.slots.last());
            let fallback_index = self.roster.len();
            let (guid, entry) =
                self.add_bot_at_slot(slot, template, catalog, policy, fallback_index, false)?;
            report.added_frames.extend(entry);
            report.added.push(guid);
        }
        Ok(report)
    }

    /// A stationary, unarmed showroom target keeps the ordinary 1001 core.
    /// This path is private to the scoped single-player showroom integration.
    pub(crate) fn add_fixed_practice_target(
        &mut self,
        slot: &BotSpawnSlot,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
    ) -> Result<(u64, Vec<Vec<u8>>), BotRuntimeError> {
        let blocks = &slot.plan.plan;
        if !policy.stationary
            || blocks.len() != 5
            || blocks.iter().filter(|b| b.block_type == 1001).count() != 1
            || blocks.iter().filter(|b| b.block_type == 2010).count() != 4
        {
            return Err(BotRuntimeError::InvalidPracticeTarget);
        }
        self.add_bot_at_slot(Some(slot), &slot.plan, catalog, policy, 0, true)
    }

    /// Stage NPCs keep their original core and full recovered template.
    pub(crate) fn add_stage_npc(
        &mut self,
        slot: &BotSpawnSlot,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
    ) -> Result<(u64, Vec<Vec<u8>>), BotRuntimeError> {
        self.add_bot_at_slot(Some(slot), &slot.plan, catalog, policy, 0, true)
    }

    /// Instantiate one robot at `slot`; `None` keeps the shared fixture pose
    /// plus one of the module spawn offsets. Returns the new GUID and the
    /// entry frames every other member needs.
    fn add_bot_at_slot(
        &mut self,
        slot: Option<&BotSpawnSlot>,
        template: &StaticBlueprintData,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
        fallback_index: usize,
        preserve_practice_core: bool,
    ) -> Result<(u64, Vec<Vec<u8>>), BotRuntimeError> {
        let guid = crate::world::next_entity_guid();
        let (slot_plan, entry_fields, initial) = match slot {
            Some(slot) => {
                let mut initial = policy.initial;
                initial.pos = slot.pos;
                initial.rotation = slot.rotation;
                (slot.plan.clone(), slot.entry, initial)
            }
            None => {
                let mut initial = policy.initial;
                if let Some(offset) = squad_offset(&policy.spawn_offsets, fallback_index) {
                    for (axis, value) in offset.iter().enumerate() {
                        initial.pos[axis] += value;
                    }
                }
                (template.clone(), policy.entry, initial)
            }
        };
        let slot_plan = if preserve_practice_core {
            catalog.with_default_skill_plan_for(&slot_plan, EquipmentControl::AutonomousRobot)
        } else {
            final_bot_plan(&slot_plan, catalog)
        };
        let plan = crate::arena::instantiate_blueprint(&slot_plan);
        let weapons = final_plan_weapons(
            &plan,
            &policy.weapons,
            catalog,
            policy.combat.preferred_distance,
        );
        let mass = catalog
            .total_mass(crate::blueprints::garage_mode(slot_plan.id), &plan)
            .map(|mass| mass.max(1.0))
            .unwrap_or(policy.physics.mass);
        let (motion, drive) = derived_drive(catalog, &plan, mass, policy.motion);
        let health = catalog
            .initial_health(crate::blueprints::garage_mode(slot_plan.id), &plan)
            .map_err(BotRuntimeError::Health)?;
        let initial_total_hp = total_hp(&health);
        let initial_blocks = health.len();
        let initial_max_hp = max_hp(&health);
        let suspension = if policy.stationary {
            None
        } else {
            ground_suspension(catalog, &plan)
        };
        let mut actor = BotActor::spawn(
            guid,
            plan,
            &catalog.hercules,
            initial,
            policy.combat,
            motion,
            weapons.clone(),
        )
        .map_err(BotRuntimeError::Spawn)?;
        actor.set_mass(mass);
        actor.set_drive(drive);
        let suspension_hover = suspension
            .as_ref()
            .map_or(0.0, |suspension| suspension.clearance(1.0));
        let body = terrain_capsule(policy.body, suspension.as_ref());
        let extra = suspension
            .as_ref()
            .map_or(0.0, |_| extra_clearance(suspension_hover, body));
        actor.set_hover_clearance(extra);
        // Without scene triangles the shared fixture floor is not at this
        // scene group's ground height, so the entrance plane holds the
        // squad. With them the vertical sweep finds the exported surface.
        if policy.pin_entrance_plane {
            actor.set_floor(policy.initial.pos[1]);
        }
        let mut entry = actor
            .entry_frames(entry_fields, catalog)
            .map_err(BotRuntimeError::Encode)?;
        entry.extend(combat_health_frames(guid, &health));
        // Robots have no skill component, so the native shield needs an
        // explicit Game303 enable for each recovered 7022 block.
        entry.extend(shield_enable_frames(guid, actor.blueprint()));
        self.roster.insert(actor);
        let mut bot_policy = policy.clone();
        bot_policy.physics.mass = mass;
        bot_policy.motion = motion;
        bot_policy.weapons = weapons;
        let approach_slot = (self.states.len() % 3) as u8;
        self.states.insert(
            guid,
            BotState {
                policy: bot_policy,
                entry: entry_fields,
                respawn_plan: self.roster.get(guid).expect("new bot").blueprint().clone(),
                suspension,
                suspension_hover,
                suspension_hover_velocity: 0.0,
                suspension_support: 1.0,
                suspension_probe_phase: 0,
                suspension_floor_owned: false,
                approach_slot,
                capture_slot: slot.is_some_and(|slot| slot.entry.enable_team != 0),
                home: initial.pos,
                health,
                shields: crate::combat_shield::OrdinaryShieldLedger::default(),
                target: None,
                velocity: [0.0; 3],
                magnet_force: [0.0; 3],
                forces: BTreeMap::new(),
                rest: BTreeMap::new(),
                jet_fuel: jet_fuel_pools(self.roster.get(guid).expect("new bot")),
                repair: None,
                last_damage: Instant::now(),
                last_total_hp: initial_total_hp,
                initial_max_hp,
                initial_blocks,
                jump_ready_at: Instant::now(),
                last_kit_request: None,
                island_ground: None,
                route_aim: None,
                stall: None,
                sidestep: None,
                side_flip: false,
                shortcut: None,
                shortcut_at: None,
                protected_until: None,
                melee_until: BTreeMap::new(),
            },
        );
        Ok((guid, entry))
    }

    /// Seat-based reconciliation for the capture squad. Every desired slot is
    /// identified by its team and original home X/Z, so a human taking a seat
    /// retires exactly that robot and a freed seat respawns on its own side.
    fn reconcile_team_slots(
        &mut self,
        humans: usize,
        template: &StaticBlueprintData,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
    ) -> Result<BotReconcile, BotRuntimeError> {
        let slot_key = |entry: &BotRobotEntry, pos: [f32; 3]| {
            (
                entry.team_id,
                (pos[0] * 2.0).round() as i32,
                (pos[2] * 2.0).round() as i32,
            )
        };
        // Without any room member the capture squad keeps the previous
        // behaviour: no humans means no match, so every robot is retired.
        let desired: &[BotSpawnSlot] = if humans == 0 { &[] } else { &policy.slots };
        let mut report = BotReconcile::default();
        let mut matched = vec![false; desired.len()];
        for guid in self.guids() {
            let Some(state) = self.states.get(&guid) else {
                continue;
            };
            let key = slot_key(&state.entry, state.home);
            let seat = desired
                .iter()
                .enumerate()
                .find(|(index, slot)| !matched[*index] && slot_key(&slot.entry, slot.pos) == key)
                .map(|(index, _)| index);
            match seat {
                Some(index) => matched[index] = true,
                None => {
                    report.removed_frames.extend(self.remove(guid));
                    report.removed.push(guid);
                }
            }
        }
        for (index, slot) in desired.iter().enumerate() {
            if matched[index] {
                continue;
            }
            let (guid, entry) =
                self.add_bot_at_slot(Some(slot), template, catalog, policy, index, false)?;
            report.added_frames.extend(entry);
            report.added.push(guid);
        }
        Ok(report)
    }

    /// Room spawn path for the configured local account. The selected garage
    /// blueprint is decoded once, then instantiated through the same scene GUID
    /// path as every human vehicle.
    #[allow(clippy::too_many_arguments)]
    pub fn reconcile_for_account(
        &mut self,
        humans: usize,
        preset: &StaticBlueprintData,
        store: &PlayerStore,
        account: u32,
        garage_mode: u32,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
    ) -> Result<Vec<Vec<u8>>, BotRuntimeError> {
        let blueprint = resolve_bot_blueprint(store, account, garage_mode, preset)?;
        self.reconcile(humans, &blueprint, catalog, policy)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reconcile_for_account_with_changes(
        &mut self,
        humans: usize,
        preset: &StaticBlueprintData,
        store: &PlayerStore,
        account: u32,
        garage_mode: u32,
        catalog: &CombatCatalog,
        policy: &BotSpawnPolicy,
    ) -> Result<BotReconcile, BotRuntimeError> {
        let blueprint = resolve_bot_blueprint(store, account, garage_mode, preset)?;
        self.reconcile_with_changes(humans, &blueprint, catalog, policy)
    }

    pub fn entry_frames(
        &self,
        catalog: &CombatCatalog,
    ) -> Result<Vec<Vec<u8>>, fields::FieldError> {
        let mut frames = Vec::new();
        for (&guid, state) in &self.states {
            let actor = self.roster.get(guid).expect("bot state and roster agree");
            frames.extend(actor.entry_frames(state.entry, catalog)?);
            frames.extend(combat_health_frames(guid, &state.health));
            frames.extend(shield_enable_frames(guid, actor.blueprint()));
        }
        Ok(frames)
    }

    /// Current ordinary-shield state for a live stage NPC after scene reload.
    pub(crate) fn stage_shield_frames(&self, guid: u64) -> Vec<Vec<u8>> {
        let Some(state) = self.states.get(&guid) else { return Vec::new() };
        state.health.iter().filter_map(|(&hash, block)| {
            crate::combat_shield::ordinary_shield_capacity(block.block_type)?;
            let (enabled, status) = state.shields.get(hash).map_or((true, 1.0), |pool| {
                (pool.enabled && pool.remaining > 0.0, pool.status())
            });
            Some(crate::arena_messages::combat_sync_shield(guid, hash, enabled, status))
        }).collect()
    }

    /// Initial full pose followed by the unsaved physics frame for every bot.
    pub fn initial_physics_frames(&self) -> Vec<Vec<u8>> {
        self.initial_physics_frames_for(&self.guids())
    }

    pub fn initial_physics_frames_for(&self, guids: &[u64]) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for &guid in guids {
            if !self.states.contains_key(&guid) {
                continue;
            }
            let actor = self.roster.get(guid).expect("bot state and roster agree");
            frames.push(crate::arena_messages::physics_full(guid, &actor.snapshot()));
            frames.push(actor.physics_108());
        }
        frames
    }

    pub fn remove(&mut self, guid: u64) -> Vec<Vec<u8>> {
        let Some(mut actor) = self.roster.remove(guid) else {
            return Vec::new();
        };
        actor.set_alive(false);
        let mut frames = Vec::new();
        self.states.remove(&guid);
        frames.push(crate::arena_messages::delete_entity(guid));
        frames
    }

    pub fn clear(&mut self) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for guid in self.guids() {
            frames.extend(self.remove(guid));
        }
        frames
    }

    /// Humans have no blueprint snapshot in this room, so their velocity comes
    /// from the previous tick's authoritative position. A respawn teleport is
    /// rejected as zero motion instead of an impossible lead; their forward
    /// falls back to the travel direction and no 7020 shield is claimed.
    fn human_tracks(&mut self, enemies: &[BotEnemy]) -> Vec<EnemyTrack> {
        let dt = crate::arena::BOT_TICK_SECONDS;
        let mut tracks = Vec::with_capacity(enemies.len());
        for enemy in enemies {
            let position = enemy.position;
            let mut velocity = self
                .human_positions
                .get(&enemy.guid)
                .map(|previous| {
                    Vec3::new(
                        (position.x - previous[0]) / dt,
                        (position.y - previous[1]) / dt,
                        (position.z - previous[2]) / dt,
                    )
                })
                .unwrap_or_default();
            let planar = (velocity.x * velocity.x + velocity.z * velocity.z).sqrt();
            if planar > 100.0 {
                velocity = Vec3::default();
            }
            let forward = if planar > 0.05 && planar <= 100.0 {
                Vec3::new(velocity.x / planar, 0.0, velocity.z / planar)
            } else {
                Vec3::default()
            };
            self.human_positions
                .insert(enemy.guid, [position.x, position.y, position.z]);
            tracks.push(EnemyTrack {
                guid: enemy.guid,
                position,
                velocity,
                forward,
                hit_radius: enemy.hit_radius,
                alive: enemy.alive,
                line_of_sight: false,
                front_shield: false,
                shield_normal: Vec3::default(),
            });
        }
        self.human_positions
            .retain(|guid, _| enemies.iter().any(|enemy| enemy.guid == *guid));
        tracks
    }

    /// Previous-pose enemy data handed to every bot policy. Velocity is the
    /// accepted drive/force velocity, forward is the accepted yaw, and the
    /// shield normal comes from the real blueprint's recovered 7020-class block.
    pub(crate) fn enemy_tracks(&self) -> Vec<EnemyTrack> {
        self.guids()
            .into_iter()
            .filter_map(|guid| {
                let actor = self.roster.get(guid)?;
                let snapshot = actor.snapshot();
                let shield = actor.shield_normal();
                Some(EnemyTrack {
                    guid,
                    position: Vec3::new(snapshot.pos[0], snapshot.pos[1], snapshot.pos[2]),
                    velocity: Vec3::new(
                        snapshot.velocity[0],
                        snapshot.velocity[1],
                        snapshot.velocity[2],
                    ),
                    forward: actor.forward(),
                    hit_radius: 8.0,
                    alive: actor.is_alive(),
                    line_of_sight: false,
                    front_shield: shield.is_some(),
                    shield_normal: shield.unwrap_or_default(),
                })
            })
            .collect()
    }

    pub fn tick(
        &mut self,
        enemies: &[BotEnemy],
        geometry: &ArenaGeometry,
        catalog: &CombatCatalog,
        next_force_id: &mut u32,
    ) -> BotRoomTick {
        self.tick_with_teams(enemies, geometry, catalog, next_force_id, &BTreeMap::new())
    }

    pub fn tick_with_teams(
        &mut self,
        enemies: &[BotEnemy],
        geometry: &ArenaGeometry,
        catalog: &CombatCatalog,
        next_force_id: &mut u32,
        teams: &BTreeMap<u64, u8>,
    ) -> BotRoomTick {
        self.tick_with_teams_and_silence(
            enemies,
            geometry,
            catalog,
            next_force_id,
            teams,
            |_, _| false,
        )
    }

    /// The room supplies its current silence state by tank and block GUID.
    /// Existing projectiles and motion components remain independent.
    pub(crate) fn tick_with_teams_and_silence(
        &mut self,
        enemies: &[BotEnemy],
        geometry: &ArenaGeometry,
        catalog: &CombatCatalog,
        next_force_id: &mut u32,
        teams: &BTreeMap<u64, u8>,
        is_silenced: impl Fn(u64, u64) -> bool,
    ) -> BotRoomTick {
        self.tick_with_teams_and_effects(
            enemies,
            geometry,
            catalog,
            next_force_id,
            teams,
            is_silenced,
            |_| false,
        )
    }

    /// Repair permission is supplied by the same room ledger as player repair.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tick_with_teams_and_effects(
        &mut self,
        enemies: &[BotEnemy],
        geometry: &ArenaGeometry,
        catalog: &CombatCatalog,
        next_force_id: &mut u32,
        teams: &BTreeMap<u64, u8>,
        is_silenced: impl Fn(u64, u64) -> bool,
        is_repair_blocked: impl Fn(u64) -> bool,
    ) -> BotRoomTick {
        let mut out = BotRoomTick::default();
        let mut sight_points: BTreeMap<_, _> = enemies
            .iter()
            .filter(|enemy| enemy.alive)
            .map(|enemy| {
                (
                    enemy.guid,
                    [enemy.position.x, enemy.position.y, enemy.position.z],
                )
            })
            .collect();
        for guid in self.guids() {
            sight_points.insert(
                guid,
                self.roster
                    .get(guid)
                    .expect("bot state and roster agree")
                    .snapshot()
                    .pos,
            );
        }
        let bot_enemies = self.enemy_tracks();
        let human_tracks = self.human_tracks(enemies);
        let mut tank_bodies: BTreeMap<u64, MovingTankBody> = enemies
            .iter()
            .filter(|enemy| enemy.alive)
            .map(|enemy| {
                (
                    enemy.guid,
                    MovingTankBody {
                        position: [enemy.position.x, enemy.position.y, enemy.position.z],
                        bounds: enemy.collision,
                    },
                )
            })
            .collect();
        for &guid in self.states.keys() {
            let actor = self.roster.get(guid).expect("bot state and roster agree");
            if actor.is_alive() {
                tank_bodies.insert(
                    guid,
                    MovingTankBody {
                        position: actor.snapshot().pos,
                        bounds: blueprint_collision_bounds(
                            actor.blueprint(),
                            actor.snapshot().rotation,
                        ),
                    },
                );
            }
        }
        let now = Instant::now();
        let (repair_prepare, repair_cast, repair_delay) = self.repair_timings();
        for (&guid, state) in &mut self.states {
            if state.policy.stationary {
                continue;
            }
            let targets: Vec<EnemyTrack> = human_tracks
                .iter()
                .copied()
                .chain(bot_enemies.iter().copied())
                .filter(|enemy| {
                    enemy.guid != guid
                        && !teams
                            .get(&guid)
                            .zip(teams.get(&enemy.guid))
                            .is_some_and(|(a, b)| a == b)
                })
                .collect();
            let actor = self
                .roster
                .get_mut(guid)
                .expect("bot state and roster agree");
            let from = actor.snapshot();
            #[cfg(test)]
            let qa_enabled = ground_qa::enabled();
            #[cfg(test)]
            let qa_support_before = state.suspension_support;
            #[cfg(test)]
            let qa_floor_before = actor.scene_floor();
            #[cfg(test)]
            let qa_owned_before = state.suspension_floor_owned;
            #[cfg(test)]
            let mut qa_probes = Vec::new();
            let expired_melee: Vec<(u64, u32)> = state
                .melee_until
                .iter()
                .filter(|(_, (_, until))| *until <= now)
                .map(|(block, (hash, _))| (*block, *hash))
                .collect();
            for (block, hash) in expired_melee {
                state.melee_until.remove(&block);
                out.saved
                    .push(crate::arena_messages::combat_sync_melee(guid, hash, false));
            }
            let dt = state.policy.motion.tick_dt;
            let terrain_body = terrain_capsule(state.policy.body, state.suspension.as_ref());
            let floor_offset = floor_clearance(state.policy.body, state.suspension.as_ref());
            let garage = crate::blueprints::garage_mode(state.respawn_plan.id);
            // `BotWeaponSpec` only carries the equipment layer's `cd`. Rows
            // whose native cadence is `interval` (bomb projector, energy
            // cannon, mine layer, melee) arrive with `None`; fill that in from
            // the same recovered row before the actor decides readiness.
            let weapon_tuning: Vec<_> = actor
                .blueprint()
                .plan
                .iter()
                .filter(|block| {
                    state
                        .policy
                        .weapons
                        .iter()
                        .any(|weapon| weapon.block_type == block.block_type)
                })
                .filter_map(|block| {
                    let weapon = catalog.weapon(
                        garage,
                        block,
                        crate::arena::combat::EquipmentControl::AutonomousRobot,
                    )?;
                    // An explicit equipment-layer value (including the 4020
                    // 0.5 s policy and a synthetic test value) wins. Only an
                    // absent `cd` is filled from the recovered interval.
                    let explicit = state
                        .policy
                        .weapons
                        .iter()
                        .find(|spec| spec.block_type == block.block_type)
                        .and_then(|spec| spec.cooldown_seconds);
                    let cadence = explicit.or_else(|| weapon.config.fire_cadence());
                    let emitter = catalog
                        .emitter_profile(&weapon.config)
                        .filter(|profile| !profile.raycast);
                    let projectile = emitter.and_then(|profile| {
                        Some(ProjectileSpec {
                            speed: weapon
                                .config
                                .muzzle_velocity
                                .or(profile.force)
                                .filter(|speed| speed.is_finite() && *speed > 0.0)?,
                            gravity: profile.gravity.unwrap_or(0.0),
                        })
                    });
                    Some((block.id, cadence, projectile))
                })
                .collect();
            for (block_guid, cadence, projectile) in weapon_tuning {
                actor.set_weapon_cadence(block_guid, cadence);
                actor.set_weapon_projectile(block_guid, projectile);
            }
            if let Some(suspension) = &state.suspension {
                // Surviving modules are read from the authoritative block map,
                // so a destroyed leg/wheel stops contributing drive and
                // contact support. The fastest surviving row supplies the
                // unloaded speed; torque and grip scale with contact count.
                let mut best: Option<&'static crate::wheel_catalog::WheelSpec> = None;
                let mut contacts = 0usize;
                for block in &actor.blueprint().plan {
                    if crate::arena::combat::is_core(block.block_type) {
                        continue;
                    }
                    if let Some(spec) = catalog.wheel_spec(garage, block.block_type) {
                        contacts += catalog
                            .wheel_positions(garage, block.block_type, 0)
                            .map_or(1, |positions| positions.len())
                            .max(1);
                        if best.is_none_or(|best| {
                            spec.radius * spec.max_rpm > best.radius * best.max_rpm
                        }) {
                            best = Some(spec);
                        }
                    }
                }
                actor.set_leg_drive(best.map(|spec| {
                    let tuning = wheel_drive_tuning(spec, state.policy.physics.mass, contacts);
                    (tuning.acceleration, tuning.speed)
                }));
                // Fraction of original contacts still attached and standing on
                // a real surface. Keep all contacts available after damage, but
                // cap geometry probes to eight per 10 Hz sample.
                let attached: Vec<_> = suspension
                    .anchors()
                    .iter()
                    .filter(|contact| {
                        actor
                            .blueprint()
                            .plan
                            .iter()
                            .any(|block| block.id == contact.block)
                    })
                    .collect();
                let denominator = suspension.initial_contacts().max(1) as f32;
                state.suspension_probe_phase = (state.suspension_probe_phase + 1) % 3;
                if state.suspension_probe_phase == 0 && !attached.is_empty() {
                    let mut planted = 0usize;
                    let mut support_ground: Option<f32> = None;
                    let probes = attached.len().min(8);
                    for index in 0..probes {
                        let contact = attached[index * attached.len() / probes];
                        let probe = probe_origin(from.pos, rotate(from.rotation, contact.local));
                        let ground = geometry.support_below(probe, contact.probe_length);
                        #[cfg(test)]
                        if qa_enabled {
                            qa_probes.push((probe, ground, contact.probe_length));
                        }
                        if let Some(ground) = ground {
                            planted += 1;
                            support_ground = Some(support_ground.map_or(ground, |y| y.max(ground)));
                        }
                    }
                    state.suspension_support =
                        planted as f32 / probes as f32 * attached.len() as f32 / denominator;
                    // A room with its own triangles has no pinned plane. Pin
                    // the hull to the ground found under its contacts so the
                    // hover clearance is visible there too; rooms that already
                    // own a floor keep it.
                    update_owned_floor(
                        actor,
                        &mut state.suspension_floor_owned,
                        support_ground,
                        floor_offset,
                    );
                } else {
                    state.suspension_support = state
                        .suspension_support
                        .min(attached.len() as f32 / denominator);
                    if attached.is_empty() {
                        update_owned_floor(
                            actor,
                            &mut state.suspension_floor_owned,
                            None,
                            floor_offset,
                        );
                    }
                }
                let target = suspension.clearance(state.suspension_support);
                state.suspension_hover = step_suspension(
                    state.suspension_hover,
                    &mut state.suspension_hover_velocity,
                    target,
                    suspension.spring,
                    suspension.damper,
                    state.policy.physics.mass,
                    dt,
                );
                actor.set_hover_clearance(extra_clearance(state.suspension_hover, terrain_body));
            } else {
                actor.set_leg_drive(None);
            }
            #[cfg(test)]
            let qa_after_support = actor.snapshot();
            #[cfg(test)]
            let qa_floor_after = actor.scene_floor();
            // A real HP decrease starts the native repair delay and cancels a
            // running channel. Damage itself is applied by the room/identity
            // layer; the runtime only reacts to the authoritative block map.
            let hp = total_hp(&state.health);
            if hp < state.last_total_hp {
                state.last_damage = now;
                if state.repair.take().is_some() {
                    out.saved.push(repair_status_frame(1302, guid, None));
                }
            }
            state.last_total_hp = hp;
            let hp_cap = state.initial_max_hp.max(max_hp(&state.health));
            let mut hp_ratio = if hp_cap > 0 {
                hp as f32 / hp_cap as f32
            } else {
                1.0
            };
            // A destroyed module removes its HP row; the ratio alone would
            // then read as full health. Missing cells also request supply.
            let mut module_missing = state.health.len() < state.initial_blocks;
            let own_team = teams.get(&guid).copied().unwrap_or(0);
            let objective = nearest_objective(from.pos, own_team, &self.objectives);
            let damaged = hp_ratio < 0.65 || module_missing;
            let navigation = geometry.capture_navigation();
            // Healthy bots never read kit positions, and a damaged capture bot
            // on a baked map scans reachable kits exactly once inside the
            // navigation branch below.
            let mut pickup = if damaged && !(state.capture_slot && navigation.is_some()) {
                nearest_available_pickup(from.pos, &self.pickups)
            } else {
                None
            };
            // Low health seeks a real kit; otherwise the squad holds the
            // nearest contestable capture point. Combat aiming is unchanged.
            let mut drive_point = if damaged {
                pickup
                    .map(|(pickup, _)| (pickup.position, 4.0))
                    .or_else(|| {
                        objective.map(|objective| (objective.position, objective.radius * 0.8))
                    })
            } else {
                objective.map(|objective| (objective.position, objective.radius * 0.8))
            };
            // Baked capture navigation (600/604 only). A missing bundle or a
            // point outside the playable region keeps the r18 straight drive.
            let mut steer: Option<([f32; 3], f32, f32)> = None;
            if state.capture_slot
                && let Some(navigation) = navigation
            {
                let tower_x = objective.map(|objective| objective.position[0]);
                if damaged {
                    let mut best: Option<(
                        f32,
                        BotPickup,
                        f32,
                        crate::capture_navigation::CaptureStep,
                    )> = None;
                    for candidate in self.pickups.iter().filter(|pickup| {
                        pickup.available && pickup.kind == BotPickupKind::RepairKit
                    }) {
                        let slot = match tower_x {
                            Some(x) if candidate.position[0] < x => 0,
                            _ => 1,
                        };
                        let Some(step) = navigation.step(
                            from.pos,
                            crate::capture_navigation::CaptureGoal::RepairKit(slot),
                        ) else {
                            continue;
                        };
                        if best
                            .as_ref()
                            .is_none_or(|(best_cost, ..)| step.distance < *best_cost)
                        {
                            let distance = planar_distance(from.pos, candidate.position);
                            best = Some((step.distance, *candidate, distance, step));
                        }
                    }
                    if let Some((_, kit, distance, step)) = best {
                        pickup = Some((kit, distance));
                        drive_point = Some((kit.position, 4.0));
                        let aim = held_aim(&mut state.route_aim, &from, step, kit.position, now);
                        steer = Some(baked_steer(
                            &from,
                            step,
                            aim,
                            kit.position,
                            4.0,
                            state.policy.motion.speed,
                            actor.drive().braking,
                        ));
                    } else {
                        // No walkable kit route: let the existing airborne
                        // take-off repair start instead of pinning the bot to
                        // an unreachable pickup.
                        pickup = None;
                        if let Some(objective) = objective
                            && let Some(step) = navigation
                                .step(from.pos, crate::capture_navigation::CaptureGoal::Tower)
                        {
                            let aim = held_aim(
                                &mut state.route_aim,
                                &from,
                                step,
                                objective.position,
                                now,
                            );
                            steer = Some(baked_steer(
                                &from,
                                step,
                                aim,
                                objective.position,
                                objective.radius * 0.8,
                                state.policy.motion.speed,
                                actor.drive().braking,
                            ));
                        }
                    }
                } else if let Some(objective) = objective
                    && let Some(step) =
                        navigation.step(from.pos, crate::capture_navigation::CaptureGoal::Tower)
                {
                    let aim = held_aim(&mut state.route_aim, &from, step, objective.position, now);
                    steer = Some(baked_steer(
                        &from,
                        step,
                        aim,
                        objective.position,
                        objective.radius * 0.8,
                        state.policy.motion.speed,
                        actor.drive().braking,
                    ));
                }
            }
            // A hull pinned on a mid slope is nudged sideways for a moment
            // before the route aim is retried; a hull already inside the stop
            // radius holds the objective untouched. Tower runs first take a
            // cached same-level straight walk when the baked ring goes the
            // other way; supply runs and turns keep the authoritative route.
            let mut detour = false;
            if let Some((point, stop, _)) = steer
                && from.grounded != 0
                && planar_distance(from.pos, point) > stop + 1.0
            {
                if pickup.is_none()
                    && let Some(objective) = objective
                    && let Some(shortcut) =
                        straight_shortcut(state, geometry, &from, objective.position, point, now)
                {
                    steer = Some((shortcut, 3.0, 1.0));
                    detour = true;
                } else if let Some(side) = stall_side_step(state, &from, point, now) {
                    steer = Some((side, 3.0, 1.0));
                    detour = true;
                }
            }
            // Final approach: three lanes inside the circle instead of every
            // robot aiming at the exact centre. Only capture tower routes are
            // retargeted, the radial frame comes from the stable spawn pose,
            // and an active sidestep/shortcut keeps its own point.
            if !detour
                && state.capture_slot
                && pickup.is_none()
                && let Some(objective) = objective
                && planar_distance(from.pos, objective.position) <= objective.radius + 45.0
            {
                let slot = objective_slot_point(&objective, state.home, state.approach_slot);
                let retarget = steer.as_ref().is_some_and(|entry| {
                    planar_distance(entry.0, objective.position) <= objective.radius + 45.0
                });
                if retarget {
                    if let Some((point, stop, _)) = steer.as_mut() {
                        *point = slot;
                        *stop = 3.0;
                    }
                } else if steer.is_none() {
                    steer = Some((slot, 3.0, 1.0));
                }
            }
            if let Some((point, stop, speed_scale)) = steer {
                actor.set_objective(Some(point), stop, speed_scale);
            } else {
                actor.set_objective(
                    drive_point.map(|(point, _)| point),
                    drive_point.map_or(0.0, |(_, stop)| stop),
                    1.0,
                );
            }
            let steer_point = steer
                .map(|(point, ..)| point)
                .or_else(|| drive_point.map(|(point, _)| point));

            let repair_blocked = is_repair_blocked(guid);
            if repair_blocked && state.repair.take().is_some() {
                out.saved.push(repair_status_frame(1302, guid, None));
            }
            let repair_finished = state.repair.as_ref().is_some_and(|channel| {
                now.duration_since(channel.started_at).as_secs_f32() >= repair_prepare + repair_cast
            });
            if repair_finished {
                // The native in-place repair rebuilds the tank from its
                // starting plan: Game1000 restores the block map and Game301
                // restores every block's HP. Position, heading, jump cooldown
                // and the existing Hercules pool stay untouched.
                if let Ok(frames) = restore_bot_damage(guid, state, actor, catalog) {
                    out.saved.extend(frames);
                    out.saved.push(repair_status_frame(1303, guid, None));
                    hp_ratio = 1.0;
                    module_missing = false;
                } else {
                    state.repair = None;
                }
            } else if !repair_blocked
                && state.repair.is_none()
                && actor.is_alive()
                && damaged
                // A real kit in reach takes priority; its native consume and
                // channel are owned by the identity/mode layer.
                && pickup.is_none_or(|(_, distance)| distance > REPAIR_KIT_TRIGGER_DISTANCE)
                && now.duration_since(state.last_damage).as_secs_f32() >= repair_delay
                // The ground probe is the only expensive term, so it stays
                // behind every cheap short-circuit above.
                && (from.grounded == 0
                    || actor
                        .floor()
                        .is_some_and(|floor| from.pos[1] > floor + 1.0)
                    || geometry.ground_under(from.pos).is_some_and(|ground| {
                        from.pos[1]
                            > ground
                                + floor_offset
                                + actor.hover_clearance()
                                + 1.0
                    }))
            {
                state.repair = Some(RepairChannel { started_at: now });
                out.saved
                    .push(repair_status_frame(1301, guid, Some(repair_prepare)));
            }

            if !repair_blocked
                && (hp_ratio < 0.65 || module_missing)
                && let Some((pickup, distance)) = pickup
                && distance <= BOT_KIT_PICKUP_DISTANCE
                && state
                    .last_kit_request
                    .is_none_or(|last| now.duration_since(last).as_secs_f32() >= 1.0)
            {
                state.last_kit_request = Some(now);
                out.pickup_requests.push(BotPickupRequest {
                    bot_guid: guid,
                    pickup_guid: pickup.guid,
                });
            }

            // Native 1091 launch. It is a ballistic server-side impulse with
            // the recovered cooldown; the common collision solver remains the
            // only way the pose can change.
            let jump_target = steer_point.or_else(|| {
                targets
                    .iter()
                    .filter(|enemy| enemy.alive)
                    .min_by(|a, b| {
                        planar_distance(from.pos, [a.position.x, a.position.y, a.position.z])
                            .total_cmp(&planar_distance(
                                from.pos,
                                [b.position.x, b.position.y, b.position.z],
                            ))
                    })
                    .map(|enemy| [enemy.position.x, enemy.position.y, enemy.position.z])
            });
            let jump_stop = drive_point.map_or(0.0, |(_, stop)| stop);
            let goal_distance =
                drive_point.map_or(0.0, |(point, _)| planar_distance(from.pos, point));
            if from.grounded != 0
                && now >= state.jump_ready_at
                && let Some((_core_guid, jump)) = core_jump_config(actor, catalog)
                && let Some(point) = jump_target
            {
                let nearest_enemy = targets
                    .iter()
                    .filter(|enemy| enemy.alive)
                    .map(|enemy| {
                        planar_distance(
                            from.pos,
                            [enemy.position.x, enemy.position.y, enemy.position.z],
                        )
                    })
                    .fold(f32::INFINITY, f32::min);
                let escape = hp_ratio < 0.35 && nearest_enemy < 25.0;
                // A healthy capture squad drives its 75->35 island approach.
                // Its Armadillo jump is reserved for a supply run, the short
                // take-off that starts an in-place repair, and close evasion.
                let supply_run = hp_ratio < 0.65 || module_missing;
                // A baked route hands back waypoints of at most 15 u, so the
                // direct contest distance can never pass from them. A damaged
                // robot whose kit route is real leaps straight at that kit
                // while the level line to it is clear; cornered routes keep
                // walking the waypoints.
                let direct_kit = if supply_run && steer.is_some() {
                    pickup.and_then(|(kit, kit_distance)| {
                        (kit_distance > MIN_JUMP_TARGET_DISTANCE
                            && kit_distance > jump_stop.max(0.0) + 25.0
                            && geometry.line_of_sight(
                                from.pos,
                                [kit.position[0], from.pos[1], kit.position[2]],
                            ) == Some(true))
                        .then_some((kit.position, kit_distance))
                    })
                } else {
                    None
                };
                let (point, distance) =
                    direct_kit.unwrap_or_else(|| (point, planar_distance(from.pos, point)));
                let contest_jump = drive_point.is_some()
                    && !(state.capture_slot && !supply_run)
                    && distance > jump_stop.max(0.0) + 25.0
                    && distance > MIN_JUMP_TARGET_DISTANCE;
                // With no reachable kit, a damaged robot standing on the
                // capture point still needs to leave the ground once so the
                // existing airborne repair channel can start. This is a
                // vertical-only Armadillo hop at the objective, gated by the
                // real damage delay and jump cooldown.
                let repair_takeoff = state.repair.is_none()
                    && supply_run
                    && now.duration_since(state.last_damage).as_secs_f32() >= repair_delay
                    && pickup.is_none_or(|(_, distance)| distance > REPAIR_KIT_TRIGGER_DISTANCE)
                    && drive_point.is_some()
                    && goal_distance <= jump_stop.max(0.0) + 40.0;
                if escape || contest_jump || repair_takeoff {
                    // The recovered max charge reaches 100 units. Near a kit
                    // or capture ring, cap that reach so the launch cannot
                    // sail over the target; the native min force still sets
                    // the shortest legal hop.
                    let max_reach = jump.max_distance * crate::arena::volley::BLOCK_SIZE;
                    let ratio = (jump.min_force / jump.force).clamp(0.0, 1.0);
                    // Evasion keeps a real leap height; targets near a kit or
                    // the capture ring use a shorter, non-overshooting reach.
                    let reach = if escape {
                        max_reach * 0.7
                    } else if distance <= 100.0 {
                        (distance * 0.6).max(max_reach * ratio)
                    } else {
                        distance.min(max_reach)
                    };
                    let charge =
                        ((reach / max_reach - ratio) / (1.0 - ratio).max(0.001)).clamp(0.0, 1.0);
                    let direction = if escape {
                        let enemy = targets.iter().filter(|enemy| enemy.alive).min_by(|a, b| {
                            planar_distance(from.pos, [a.position.x, a.position.y, a.position.z])
                                .total_cmp(&planar_distance(
                                    from.pos,
                                    [b.position.x, b.position.y, b.position.z],
                                ))
                        });
                        enemy.map_or([0.0, 1.0], |enemy| {
                            let dx = from.pos[0] - enemy.position.x;
                            let dz = from.pos[2] - enemy.position.z;
                            let length = (dx * dx + dz * dz).sqrt().max(0.001);
                            [dx / length, dz / length]
                        })
                    } else if repair_takeoff {
                        [0.0, 0.0]
                    } else {
                        let dx = point[0] - from.pos[0];
                        let dz = point[2] - from.pos[2];
                        let length = (dx * dx + dz * dz).sqrt().max(0.001);
                        [dx / length, dz / length]
                    };
                    let impulse =
                        jump_impulse(jump, charge, state.policy.physics.gravity, direction);
                    state.velocity[0] += impulse[0];
                    state.velocity[1] = impulse[1];
                    state.velocity[2] += impulse[2];
                    state.jump_ready_at = now + Duration::from_secs_f32(jump.cooldown.max(0.0));
                }
            }
            // External forces and gravity live in their own velocity so the
            // drive model can still integrate an accepted pose each tick.
            // When no force is active, track friction must bleed off the
            // remaining knockback/jet momentum instead of letting the body
            // coast forever.
            let magnet_force = std::mem::take(&mut state.magnet_force);
            let recovering = magnet_force == [0.0; 3]
                && !state
                    .forces
                    .values()
                    .any(|force| force.remaining_ticks > 0 || force.magnitude > 0.0);
            let knockback_recovery = actor.drive().knockback_recovery;
            for rest in state.rest.values_mut() {
                *rest = rest.saturating_sub(1);
            }
            let mut acceleration = [0.0, -state.policy.physics.gravity, 0.0];
            for (axis, force) in magnet_force.into_iter().enumerate() {
                acceleration[axis] += force / state.policy.physics.mass;
            }
            for force in state.forces.values_mut() {
                let direction = rotate(from.rotation, force.direction);
                if force.remaining_ticks > 0 {
                    for axis in 0..3 {
                        acceleration[axis] +=
                            direction[axis] * force.magnitude / state.policy.physics.mass;
                    }
                    force.remaining_ticks = force.remaining_ticks.saturating_sub(1);
                } else {
                    force.magnitude = (force.magnitude
                        - force.decrease_per_frame * state.policy.physics.frames_per_tick as f32)
                        .max(0.0);
                    if force.magnitude > 0.0 {
                        for axis in 0..3 {
                            acceleration[axis] +=
                                direction[axis] * force.magnitude / state.policy.physics.mass;
                        }
                    }
                }
            }
            for (velocity, delta) in state.velocity.iter_mut().zip(acceleration) {
                *velocity += delta * dt;
            }
            if recovering {
                let decay = (-knockback_recovery * dt).exp().clamp(0.0, 1.0);
                state.velocity[0] *= decay;
                state.velocity[2] *= decay;
            }
            // Authoritative Hercules pools. A live force consumes at the
            // recovered 2.0/s, otherwise the block recovers at 0.5/s. The
            // client only mirrors these values through Game365.
            let mut depleted = Vec::new();
            for (block_guid, fuel) in &mut state.jet_fuel {
                let Some(config) = actor.jet_config(*block_guid) else {
                    continue;
                };
                let consuming = state.forces.values().any(|force| {
                    force.block_guid == *block_guid
                        && (force.remaining_ticks > 0 || force.magnitude > 0.0)
                });
                fuel.consuming = consuming;
                fuel.advance(dt, config, 1.0);
                if consuming && fuel.amount <= 0.0 {
                    depleted.push(*block_guid);
                }
            }
            for block_guid in depleted {
                let force_ids: Vec<u32> = state
                    .forces
                    .iter()
                    .filter(|(_, force)| force.block_guid == block_guid)
                    .map(|(&id, _)| id)
                    .collect();
                for id in force_ids {
                    state.forces.remove(&id);
                    self.issued.remove(&id);
                }
                actor.jet_stopped(block_guid);
                state
                    .rest
                    .insert(block_guid, state.policy.physics.jet_rest_ticks);
                out.saved
                    .push(crate::arena_messages::weapon_using_state(block_guid, 0));
            }
            let ended: Vec<_> = state
                .forces
                .iter()
                .filter(|(_, force)| force.remaining_ticks == 0 && force.magnitude == 0.0)
                .map(|(&id, _)| id)
                .collect();
            for id in ended {
                let force = state.forces.remove(&id).expect("selected active force");
                actor.jet_stopped(force.block_guid);
                state
                    .rest
                    .insert(force.block_guid, state.policy.physics.jet_rest_ticks);
                if let Some(fuel) = state.jet_fuel.get_mut(&force.block_guid) {
                    fuel.consuming = false;
                }
                out.saved.push(crate::arena_messages::weapon_using_state(
                    force.block_guid,
                    0,
                ));
            }
            let displacement = state.velocity.map(|velocity| velocity * dt);
            let mut collision = state.policy.collision;
            collision.vertical_displacement += displacement[1];
            let bodies = BTreeMap::from([(
                guid,
                BotGeometryBody {
                    capsule: terrain_body,
                    motion: collision,
                },
            )]);
            let base = GeometryBotWorld::new(geometry, &sight_points, &bodies);
            // The six-slot capture squad keeps a fixed island floor. The
            // guard also runs while airborne so a jump, knockback or active
            // force cannot carry the hull past the island edge; only the
            // horizontal step is held, the vertical impulse still applies.
            let island_floor = state
                .capture_slot
                .then(|| state.home[1] - crate::world::TANK_REST_CLEARANCE - 15.0);
            let island_probe_y = state.home[1] + 50.0;
            let mut world = ForceWorld {
                base,
                horizontal_displacement: displacement,
                geometry,
                island_floor,
                island_probe_y,
                island_cache: &mut state.island_ground,
                tank_bodies: &tank_bodies,
                body: tank_bodies.get(&guid).map_or_else(
                    || blueprint_collision_bounds(actor.blueprint(), from.rotation),
                    |body| body.bounds,
                ),
                capsule: terrain_body,
                motion: collision,
                dt,
                #[cfg(test)]
                trace: ground_qa::MotionTrace::default(),
            };
            let jet_point = steer_point.or_else(|| {
                targets
                    .iter()
                    .filter(|enemy| enemy.alive)
                    .min_by(|a, b| {
                        planar_distance(from.pos, [a.position.x, a.position.y, a.position.z])
                            .total_cmp(&planar_distance(
                                from.pos,
                                [b.position.x, b.position.y, b.position.z],
                            ))
                    })
                    .map(|enemy| [enemy.position.x, enemy.position.y, enemy.position.z])
            });
            let jets: Vec<_> = actor
                .jets()
                .iter()
                .map(|jet| {
                    let block = actor
                        .blueprint()
                        .plan
                        .iter()
                        .find(|block| block.id == jet.equipped.block_guid)
                        .expect("equipped block");
                    let config = jet.equipped.config;
                    let fuel_ready = state.jet_fuel.get(&block.id).is_some_and(|fuel| {
                        !fuel.consuming && fuel.amount >= config.fuel_threshold
                    });
                    let local = state
                        .policy
                        .physics
                        .jet_local_directions
                        .get(&block.rotation)
                        .copied();
                    // Net-displacement gate: existing velocity, jet
                    // acceleration and the braking-free burst window must
                    // produce forward progress along the objective. Jets that
                    // point away or would only waste fuel are not offered.
                    let beneficial = match (local, jet_point) {
                        (Some(local), Some(point)) => {
                            let world = rotate(from.rotation, local);
                            let dx = point[0] - from.pos[0];
                            let dz = point[2] - from.pos[2];
                            let distance = (dx * dx + dz * dz).sqrt().max(0.001);
                            let want = [dx / distance, dz / distance];
                            let align = world[0] * want[0] + world[2] * want[1];
                            let fuel = state.jet_fuel.get(&block.id);
                            let fuel_seconds = fuel
                                .map(|fuel| fuel.amount / config.fuel_consume_speed.max(0.01))
                                .unwrap_or(0.0);
                            let burst = (state.policy.physics.jet_burst_ticks as f32 * dt)
                                .min(fuel_seconds);
                            let rate = catalog
                                .hercules
                                .force_rate(block.block_type, state.policy.physics.mass)
                                .unwrap_or(1.0);
                            let acceleration =
                                config.force * state.policy.physics.force_unit * rate
                                    / state.policy.physics.mass.max(1.0);
                            // Actual planar velocity is the body/drive
                            // velocity in the accepted snapshot plus the
                            // room-owned external force velocity.
                            let total_vx = from.velocity[0] + state.velocity[0];
                            let total_vz = from.velocity[2] + state.velocity[2];
                            let along = total_vx * want[0] + total_vz * want[1];
                            let net = along * burst + 0.5 * acceleration * align * burst * burst;
                            let stop_radius = drive_point.map_or(0.0, |(_, stop)| stop);
                            align > 0.15
                                && net > 1.0
                                && distance > 8.0
                                && distance > stop_radius + 8.0
                                // Already at drive speed toward the objective:
                                // braking/coasting is cheaper than burning the
                                // pool for a smaller net gain.
                                && along < state.policy.motion.speed.max(0.0) * 0.75 + 0.5
                        }
                        _ => false,
                    };
                    let ready = state.policy.physics.jet_burst_ticks > 0
                        && fuel_ready
                        && beneficial
                        && jet.active_force.is_none()
                        && state.rest.get(&block.id).copied().unwrap_or(0) == 0
                        && local.is_some();
                    BotJetReady {
                        block_guid: block.id,
                        ready,
                        force_id: ready.then_some(*next_force_id),
                    }
                })
                .collect();
            // The actor owns the accepted-shot cooldown; this room tick is the
            // authoritative external readiness source once the proposal is due.
            let weapons: Vec<_> = actor
                .blueprint()
                .plan
                .iter()
                .filter_map(|block| {
                    state
                        .policy
                        .weapons
                        .iter()
                        .any(|weapon| weapon.block_type == block.block_type)
                        .then(|| BotWeaponReady {
                            block_guid: block.id,
                            ready: !is_silenced(guid, block.id),
                        })
                })
                .collect();
            let stage_points = (self.stage_npc == Some(guid)).then_some(&self.stage_aim_points);
            let result = actor.tick_with_stage_aim(
                &mut world, true, &targets, &weapons, &jets, stage_points,
            );
            #[cfg(test)]
            if qa_enabled {
                let sampled = !qa_probes.is_empty()
                    && qa_probes.iter().all(|(_, ground, _)| ground.is_none())
                    && result.snapshot.grounded != 0;
                ground_qa::emit(ground_qa::TickTrace {
                    actor: guid,
                    before: from,
                    after_support: qa_after_support,
                    after_tick: result.snapshot,
                    phase: state.suspension_probe_phase,
                    support_before: qa_support_before,
                    support_after: state.suspension_support,
                    floor_before: qa_floor_before,
                    floor_after: qa_floor_after,
                    floor_owned_before: qa_owned_before,
                    floor_owned_after: state.suspension_floor_owned,
                    hover_after: actor.hover_clearance(),
                    probes: qa_probes,
                    motion: std::mem::take(&mut world.trace),
                    body_ground_sampled: sampled,
                    body_ground_after: sampled
                        .then(|| geometry.ground_under(result.snapshot.pos))
                        .flatten(),
                });
            }
            if let Some(body) = tank_bodies.get_mut(&guid) {
                body.position = result.snapshot.pos;
                body.bounds =
                    blueprint_collision_bounds(actor.blueprint(), result.snapshot.rotation);
            }
            // The visible pose has no downward velocity while grounded, so it
            // cannot tell the external-force channel to stop accumulating
            // gravity. Retain upward impulses, but cancel downward motion that
            // the ground has absorbed.
            if result.snapshot.grounded != 0 && state.velocity[1] < 0.0 {
                state.velocity[1] = 0.0;
            }
            if result.snapshot.in_contact != 0 {
                for (axis, displacement_axis) in displacement.iter().enumerate() {
                    // Only a drive that was actually moving can be "blocked".
                    // A stationary hull reports zero snapshot velocity on every
                    // axis, and cancelling the external channel there deleted
                    // every grounded recoil/knockback impulse before it moved
                    // the tank. `from.velocity` is the pre-step drive velocity.
                    if *displacement_axis != 0.0
                        && from.velocity[axis] != 0.0
                        && result.snapshot.velocity[axis] == 0.0
                    {
                        state.velocity[axis] = 0.0;
                    }
                }
            }
            if result.command.target_guid != state.target {
                state.target = result.command.target_guid;
                out.saved.push(track(guid, state.target));
            }
            if let Some(launch) = result.jet {
                let block = actor
                    .blueprint()
                    .plan
                    .iter()
                    .find(|block| block.id == launch.block_guid)
                    .expect("equipped block");
                let direction = state.policy.physics.jet_local_directions[&block.rotation];
                let config = *actor
                    .jet_config(block.id)
                    .expect("equipped Hercules config");
                let rate = catalog
                    .hercules
                    .force_rate(block.block_type, state.policy.physics.mass)
                    .expect("equipped Hercules config");
                if actor.accept_launch(launch.block_guid).is_some() {
                    *next_force_id = next_force_id.wrapping_add(1);
                    self.issued.insert(launch.force_id, launch.block_guid);
                    if let Some(fuel) = state.jet_fuel.get_mut(&launch.block_guid) {
                        fuel.consuming = true;
                    }
                    state.forces.insert(
                        launch.force_id,
                        ServerForce {
                            block_guid: launch.block_guid,
                            direction,
                            magnitude: config.force * state.policy.physics.force_unit * rate,
                            decrease_per_frame: config.decrease_rate
                                * state.policy.physics.force_unit,
                            remaining_ticks: state
                                .policy
                                .physics
                                .jet_burst_ticks
                                .min(config.duration),
                        },
                    );
                    // Remote robots have a weapon component, but no skill component.
                    out.saved.push(crate::arena_messages::weapon_using_state(
                        launch.block_guid,
                        3,
                    ));
                }
            }
            if let Some(intent) = result.fire
                && actor.accept_fire(intent.shot_id).is_some()
            {
                let block = actor
                    .blueprint()
                    .plan
                    .iter()
                    .find(|block| block.id == intent.block_guid);
                let weapon = block.and_then(|block| {
                    catalog.weapon(garage, block, EquipmentControl::AutonomousRobot)
                });
                // Recovered `recoil_*` start action: the shooter's own tank is
                // pushed opposite the barrel that fired. Only rows that name
                // the action carry an impulse; the rest stay untouched.
                let recoil = weapon.as_ref().and_then(|weapon| catalog.recoil(weapon));
                if let Some(recoil) = recoil {
                    let direction = [
                        intent.aim_point.x - result.snapshot.pos[0],
                        intent.aim_point.y - result.snapshot.pos[1],
                        intent.aim_point.z - result.snapshot.pos[2],
                    ];
                    let impulse = CombatCatalog::recoil_velocity(
                        recoil,
                        state.policy.physics.mass,
                        direction,
                        dt,
                        state.policy.physics.force_unit,
                    );
                    for (velocity, delta) in state.velocity.iter_mut().zip(impulse) {
                        *velocity += delta;
                    }
                }
                if let (Some(block), Some(weapon)) = (block, weapon.as_ref()) {
                    let component = weapon.config.weapon_component.as_deref();
                    let emitter = catalog.attack_emitter(&weapon.config);
                    let gravity = emitter
                        .and_then(|row| row.gravity)
                        .filter(|gravity| *gravity > 0.0)
                        .or(weapon.config.custom_gravity)
                        .unwrap_or(0.0);
                    if gravity.is_finite() && gravity > 0.0 {
                        self.projectile_gravity
                            .insert(weapon.weapon_type_id, gravity);
                    } else {
                        self.projectile_gravity.remove(&weapon.weapon_type_id);
                    }
                    // The identity layer owns 4100-family and specialized
                    // skill projectiles and their frames.
                    // Other equipped attacks need a server body here to reach HP
                    // on a robot without a client.
                    let handled_by_identity = (matches!(block.block_type, 4100..=4102)
                        && component == Some("weapon_projectile"))
                        || crate::arena_bot_skill_emitters::classify(block.block_type, weapon).is_some();
                    let direct = weapon.config.is_direct_attack();
                    let body = emitter.is_some() || direct;
                    if body && !handled_by_identity {
                        let range = state
                            .policy
                            .weapons
                            .iter()
                            .find(|spec| spec.block_type == block.block_type)
                            .map(|spec| spec.range)
                            .or(weapon.config.max_distance)
                            .or_else(|| emitter.and_then(|row| row.max_range))
                            .unwrap_or(0.0);
                        let speed = weapon
                            .config
                            .muzzle_velocity
                            .or_else(|| emitter.and_then(|row| row.force))
                            .or_else(|| (direct && dt > 0.0).then_some(range / dt))
                            .filter(|speed| speed.is_finite() && *speed > 0.0)
                            .unwrap_or(0.0);
                        let key = <[i16; 3]>::try_from(block.position.as_slice())
                            .ok()
                            .map(crate::arena::combat::grid_position_key);
                        let position = key.map(|key| {
                            crate::arena::volley::block_world_position(result.snapshot, key)
                        });
                        if range > 0.0
                            && speed > 0.0
                            && let Some(position) = position
                        {
                            let delta = [
                                intent.aim_point.x - position[0],
                                intent.aim_point.y - position[1],
                                intent.aim_point.z - position[2],
                            ];
                            let length =
                                delta.iter().map(|value| value * value).sum::<f32>().sqrt();
                            if length.is_finite() && length > 1e-4 {
                                let velocity = delta.map(|value| value * (speed / length));
                                self.projectiles.push(BotProjectile {
                                    intent,
                                    weapon_type: weapon.weapon_type_id,
                                    // Private fallback until the original HP
                                    // table exists; never reported as a
                                    // recovered damage value.
                                    damage: weapon
                                        .config
                                        .damage
                                        .unwrap_or(crate::arena::combat::BOT_GRENADE_DAMAGE),
                                    position,
                                    velocity,
                                    remaining: if self.stage_npc == Some(guid)
                                        && block.block_type == 1_004_021
                                    {
                                        range / speed
                                    } else {
                                        (range / speed).max(dt)
                                    },
                                });
                                if let Some(action) = weapon.config.emitter_action_id() {
                                    if let Ok(frame) = crate::arena_messages::projectile_fire(
                                        guid,
                                        weapon.weapon_type_id,
                                        action,
                                        block.id,
                                        position,
                                        velocity,
                                    ) {
                                        out.saved.push(frame);
                                    }
                                } else {
                                    out.saved.push(crate::arena_messages::weapon_using_state(
                                        block.id, 1,
                                    ));
                                }
                            }
                        }
                    }
                    if component == Some("weapon_melee")
                        && let Some(hash) = <[i16; 3]>::try_from(block.position.as_slice())
                            .ok()
                            .map(crate::arena::combat::grid_position_key)
                    {
                        let until = now
                            + std::time::Duration::from_secs_f32(
                                weapon.config.fire_cadence().unwrap_or(0.0).max(0.2),
                            );
                        state.melee_until.insert(block.id, (hash, until));
                        out.saved
                            .push(crate::arena_messages::combat_sync_melee(guid, hash, true));
                    }
                }
                let is_grenade = actor.blueprint().plan.iter().any(|block| {
                    block.id == intent.block_guid && (4100..=4102).contains(&block.block_type)
                });
                let hit = targets.iter().any(|enemy| {
                    enemy.guid == intent.target_guid
                        && enemy.alive
                        && distance(intent.aim_point, enemy.position) <= enemy.hit_radius
                        && geometry.line_of_sight(
                            result.snapshot.pos,
                            [enemy.position.x, enemy.position.y, enemy.position.z],
                        ) == Some(true)
                });
                // No reliable 1033 session-to-shot correlation is known yet.
                // The policy metric records the geometric prediction; the
                // later settle is idempotent and cannot add a second hit.
                if !is_grenade {
                    actor.resolve_shot(intent.shot_id, hit);
                }
                out.shots.push(BotShotOutcome { intent, hit });
            }
            if state.capture_slot {
                // The six capture robots publish unsaved poses on every second
                // 30 Hz tick (15 Hz). The resolver frame counter advances once
                // per tick; its parity plus a per-guid phase staggers the squad
                // instead of emitting all six on the same tick, and the wire
                // sync_interval tells the native jitter buffer the stride.
                if (result.snapshot.frame_cnt ^ guid as u32) & 1 == 0 {
                    out.physics.push(crate::arena_messages::physics_interval(
                        guid,
                        &result.snapshot,
                        2,
                    ));
                }
            } else {
                out.physics.push(actor.physics_108());
            }
        }
        out
    }
}

fn core_jump_config(
    actor: &BotActor,
    catalog: &CombatCatalog,
) -> Option<(u64, crate::arena::combat::CoreJumpConfig)> {
    let block = actor
        .blueprint()
        .plan
        .iter()
        .find(|block| crate::arena::combat::is_core(block.block_type))?;
    Some((block.id, catalog.core_jump(block.block_type)?))
}

/// Ballistic launch matching the recovered `core_force_1091` range:
/// `max_distance` is in blueprint cells, the charge maps the native
/// `min_value..value` ratio, and the 45-degree split is inside the recovered
/// 15..60 degree pitch window.
fn jump_impulse(
    config: crate::arena::combat::CoreJumpConfig,
    charge: f32,
    gravity: f32,
    direction: [f32; 2],
) -> [f32; 3] {
    let ratio = (config.min_force / config.force).clamp(0.0, 1.0);
    let reach = config.max_distance
        * crate::arena::volley::BLOCK_SIZE
        * (ratio + (1.0 - ratio) * charge.clamp(0.0, 1.0));
    let speed = (reach * gravity.max(1.0)).sqrt();
    let component = speed * std::f32::consts::FRAC_1_SQRT_2;
    [
        direction[0] * component,
        component,
        direction[1] * component,
    ]
}

/// `1301 start_repair(guid, delay)` / `1303 finish_repair(guid)` and the
/// generic other-player skill frame `366(block_guid)`.
fn repair_status_frame(id: u16, guid: u64, delay: Option<f32>) -> Vec<u8> {
    let mut body = crate::wire::encode_message_id(id).expect("constant original message ID");
    body.extend(fields::encode_u64(guid));
    if let Some(delay) = delay {
        body.extend(fields::encode_f32(delay));
    }
    body
}

fn track(guid: u64, target: Option<u64>) -> Vec<u8> {
    let mut out = crate::wire::encode_message_id(543).expect("original message ID");
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_u64(target.unwrap_or(0)));
    out.extend(fields::encode_u32(crate::arena::combat::grid_position_key(
        [0, 0, 0],
    )));
    out
}

/// Game373 `c_auto_gun_performance`: the only proven robot shot presentation
/// trigger. Robot auto-guns do not use the human `3041 s_perform_skill` path.
pub fn auto_gun_performance(
    attacker: u64,
    target: u64,
    target_block: u64,
    is_shield: u64,
) -> Vec<u8> {
    let mut out = crate::wire::encode_message_id(373).expect("original message ID");
    out.extend(fields::encode_u64(attacker));
    out.extend(fields::encode_u64(target));
    out.extend(fields::encode_u64(target_block));
    out.extend(fields::encode_u64(is_shield));
    out
}

fn distance(point: crate::bot_ai::Vec3, target: crate::bot_ai::Vec3) -> f32 {
    let dx = point.x - target.x;
    let dy = point.y - target.y;
    let dz = point.z - target.z;
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn rotate([x, y, z, w]: [f32; 4], [vx, vy, vz]: [f32; 3]) -> [f32; 3] {
    let tx = 2.0 * (y * vz - z * vy);
    let ty = 2.0 * (z * vx - x * vz);
    let tz = 2.0 * (x * vy - y * vx);
    [
        vx + w * tx + y * tz - z * ty,
        vy + w * ty + z * tx - x * tz,
        vz + w * tz + x * ty - y * tx,
    ]
}


