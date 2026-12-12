//! Native combat request codecs and recovered skill/action data.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::time::Instant;

use serde::Deserialize;

use crate::bot_ai::{HerculesCatalog, HerculesJetConfig};
use crate::fields;

#[path = "arena_combat_audit.rs"]
mod audit;
#[path = "arena_emp.rs"]
mod emp;
#[path = "arena_skill_plan.rs"]
mod skill_plan;
#[path = "arena_raycast_action.rs"]
pub(crate) mod raycast;
#[path = "arena_hitscan.rs"]
pub(crate) mod hitscan;
#[path = "arena_missile_action.rs"]
pub(crate) mod missile_action;
#[path = "arena_passive_melee.rs"]
pub(crate) mod passive_melee;
#[path = "arena_charge_ray.rs"]
pub(crate) mod charge_ray;
#[path = "arena_charge_ray_hit.rs"]
pub(crate) mod charge_ray_hit;
#[path = "arena_charge_ray_runtime.rs"]
pub(crate) mod charge_ray_runtime;
#[path = "arena_firegun.rs"]
pub(crate) mod firegun;
#[path = "arena_firegun_hit.rs"]
pub(crate) mod firegun_hit;
#[path = "arena_bomb_plane.rs"]
pub(crate) mod bomb_plane;
#[path = "arena_bomb_plane_flight.rs"]
pub(crate) mod bomb_plane_flight;
#[path = "arena_bomb_plane_action.rs"]
pub(crate) mod bomb_plane_action;
#[path = "arena_bombardment.rs"]
pub(crate) mod bombardment;
#[path = "arena_quantum_flight.rs"]
pub(crate) mod quantum_flight;
#[path = "arena_quantum_pull.rs"]
pub(crate) mod quantum_pull;
#[path = "arena_quantum.rs"]
pub(crate) mod quantum;
#[path = "arena_skill_emitter.rs"]
pub(crate) mod skill_emitter;
#[path = "arena_shock.rs"]
pub(crate) mod shock;
#[path = "arena_mines.rs"]
pub(crate) mod mines;
#[path = "arena_emp_trap.rs"]
pub(crate) mod emp_trap;
#[path = "arena_balloon_bomb.rs"]
pub(crate) mod balloon_bomb;
pub use audit::{
    ModuleAudit, ModuleAuditEntry, ModuleAuditFailure, ModuleAuditReport, ModuleGarageAudit,
    ModuleGarageSummary, recovered_module_audit,
};


use crate::trial_messages::{BlueprintBlock, BlueprintData};
use crate::wheel_catalog::WheelSpec;

/// Original block-address fields reserve bits30/31 for shield/melee flags.
pub const BLOCK_POSITION_MASK: u32 = 0x3fff_ffff;

/// `info_ult_skill.DATA` keys whose row has `is_ult=1`. These are weapon ids,
/// exactly as consumed by `editor_utils.is_ult_skill(weapon_id)`.
const RECOVERED_ULT_SKILL_IDS: &[u32] = &[
    1204050, 1204051, 1204060, 1204070, 2013010, 2013012, 2013013, 2013020, 2013022, 2013023,
    2013030, 2013032, 2013033, 3104020, 3104021, 3104022, 3111040, 3111041, 3111042, 3111060,
    3111061, 3111062, 3307010, 3307011,
];

/// Reversible native grid-coordinate packing used by IDL block_hash fields.
/// Coordinates are raw blueprint integers, before BLOCK_SIZE world scaling.
pub const fn grid_position_key(position: [i16; 3]) -> u32 {
    let x = (position[0] as i32).wrapping_add(512) as u32;
    let y = (position[1] as i32).wrapping_add(512) as u32;
    let z = (position[2] as i32).wrapping_add(512) as u32;
    x.wrapping_shl(20) | y.wrapping_shl(10) | z
}

pub const fn decode_grid_position_key(key: u32) -> [i16; 3] {
    [
        ((key >> 20) & 1023) as i16 - 512,
        ((key >> 10) & 1023) as i16 - 512,
        (key & 1023) as i16 - 512,
    ]
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SkillConfig {
    /// Native catalog key (`info_skill.DATA.<type_id>`). Rows such as 3204020
    /// carry no `start_action`; their emitter is named `emit_<type_id>`.
    #[serde(default)]
    pub type_id: Option<u32>,
    pub component: Option<String>,
    pub weapon_component: Option<String>,
    pub skill_type: Option<String>,
    /// Native start_action ids. Some recovered fixtures serialize this row as
    /// a map instead of an array, so it stays untyped until the blast lookup.
    #[serde(default)]
    pub start_action: serde_json::Value,
    /// Dedicated blast range when a row has one. The recovered bomb-projector
    /// rows do not, so their envelope comes from start_action's emit action.
    pub explode_range: Option<serde_json::Value>,
    pub max_distance: Option<f32>,
    pub muzzle_velocity: Option<f32>,
    /// `info_skill.custom_gravity`: down-acceleration of the emitter body.
    /// Absent on the bomb-projector rows, whose `flat_trajectory: 1` already
    /// states the shot is straight.
    pub custom_gravity: Option<f32>,
    /// `info_skill.flat_trajectory`: 1 means the native emitter runs flat.
    pub flat_trajectory: Option<u8>,
    /// `info_skill.persistence` window of the emitter body, in seconds.
    pub persist_time: Option<f32>,
    /// Time before the first held action, in seconds.
    pub prepare_time: Option<f32>,
    pub launch_time: Option<f32>,
    pub hover_height: Option<f32>,
    pub gravity_gun_search_time: Option<f32>,
    pub gravity_gun_ctrl_time: Option<f32>,
    /// `info_skill.zeroing_distance`: the row's own sight-zeroing distance.
    pub zeroing_distance: Option<f32>,
    pub cd: Option<f32>,
    /// `info_skill.interval`: the native fire cadence in seconds. Rows without
    /// a cadence carry -1.0. The private server only gates the melee family,
    /// whose rows have `interval: 1.0` and no `cd` at all.
    pub interval: Option<f32>,
    /// `skill_armadillo` phase cooldowns. Phase 1 is the charge form, phase 2
    /// the launch; the launch row is the real jump cooldown.
    pub cd_1: Option<f32>,
    pub cd_2: Option<f32>,
    pub max_charge_time: Option<f32>,
    #[serde(default)]
    pub charge_time: BTreeMap<String, f32>,
    #[serde(default)]
    pub delay_cd: u8,
    pub fuel_amount: Option<f32>,
    pub fuel_recover_speed: Option<f32>,
    pub fuel_consume_speed: Option<f32>,
    pub fuel_threshold: Option<f32>,
    pub ammunition_amount: Option<u32>,
    pub ammunition_inc_interval: Option<f32>,
    /// HP damage a single reported hit applies. The client catalog only
    /// carries it on the unused 5030/5031 laser rows; `CombatCatalog` fills
    /// the recovered weapon table's `damage_vs_module` into this field.
    /// Weapons still absent from that table keep `None` and their private
    /// fallback.
    pub damage: Option<u16>,
    /// `skill_ice_wall` / `skill_tank_projection` placement reach.
    pub max_put_distance: Option<f32>,
    /// One summon id per placed segment (`skill_ice_wall.summon_list`).
    #[serde(default)]
    pub summon_list: Vec<u32>,
    /// Relative offset of every segment after the first, in the skill's own
    /// units (`skill_ice_wall.model_offset`).
    #[serde(default)]
    pub model_offset: Vec<Vec<f32>>,
    /// `skill_ice_wall.light_hp`: full HP of one placed segment.
    pub light_hp: Option<f32>,
    /// `skill_ice_wall` / `skill_tank_projection.max_maintain_num`: how many
    /// independent casts one tank may keep alive at a time.
    pub max_maintain_num: Option<u32>,
    /// `skill_tank_projection.tank_type_dict`: skin type -> `info_tank_conf`
    /// row id. The `"0"` key is the default used when the request carries no
    /// skin.
    #[serde(default)]
    pub tank_type_dict: BTreeMap<String, u32>,
    /// `skill_tank_projection.anti_sinking`.
    pub anti_sinking: Option<u8>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SkillProperty {
    pub rocker_type: Option<i32>,
    pub skill_sort_level: Option<i32>,
}

#[derive(Clone, Copy, Debug)]
pub struct FuelRates {
    pub amount: f32,
    pub recover: f32,
    pub consume: f32,
    pub threshold: f32,
}

/// Recovered `skill_armadillo` launch used by the 1091 core. `cooldown` is
/// `info_skill.cd_2`; charge maps the recovered `core_force_1091`
/// `min_value..value` ratio. `max_distance` is in blueprint grid cells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoreJumpConfig {
    pub block_type: u32,
    pub cooldown: f32,
    pub max_charge_time: f32,
    pub max_distance: f32,
    pub force: f32,
    pub min_force: f32,
}

/// One recovered `info_combat_actions` emitter row (`emit` / `raycast_emit`).
///
/// The skill row names the action id; the action row owns the actual body
/// constants that the client uses for this launch. Keeping them separate means
/// a row that never names a damage number can still drive a real trajectory,
/// range and lifetime instead of falling back to a copied 150/500 pair.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EmitterProfile {
    /// `emit.force` or `raycast_emit.muzzle_velocity`.
    pub force: Option<f32>,
    /// `emit.custom_gravity`.
    pub gravity: Option<f32>,
    /// `emit.max_distance` or `raycast_emit.distance`.
    pub max_range: Option<f32>,
    /// `emit.lasting_time`.
    pub lifetime: Option<f32>,
    /// `emit.geom.size` maximum, the recovered emitter envelope.
    pub blast_radius: Option<f32>,
    /// `emit.geom.type` (`0` projectile, `1` missile body, `3` mine).
    pub geom_type: Option<u32>,
    /// `emit.max_steering_v`, the native turn-rate cap of a powered body.
    pub max_steering_v: Option<f32>,
    /// `emit.thrust`, `emit.drag_coefficient` and `emit.mass` of a powered
    /// body such as the 3204020 bomb drone.
    pub thrust: Option<f32>,
    pub drag: Option<f32>,
    pub mass: Option<f32>,
    pub sync_prediction: bool,
    pub raycast: bool,
}

impl SkillConfig {
    /// The native catalog leaves `component` empty on many weapon rows
    /// (`skill_shoot` projectile cannons, auto guns, melee, shields, speed).
    /// Those rows still name their skill through `skill_type`, and the client
    /// builds a HUD button from it, so activation has to use the same fallback.
    pub fn component(&self) -> Option<&str> {
        self.component.as_deref().or(self.skill_type.as_deref())
    }

    pub fn fuel(&self) -> Option<FuelRates> {
        Some(FuelRates {
            amount: self.fuel_amount?,
            recover: self.fuel_recover_speed?,
            consume: self.fuel_consume_speed?,
            threshold: self.fuel_threshold?,
        })
    }

    /// `info_skill.interval` as a real fire cadence. Rows without a cadence
    /// carry -1.0 (persistent gatlin/firegun/railgun rows keep `delay_cd` and
    /// `cd` instead), so only a positive finite value gates activation.
    pub fn fire_cadence(&self) -> Option<f32> {
        self.interval
            .filter(|interval| interval.is_finite() && *interval > 0.0)
    }

    /// Release-triggered cooldown. The 5004141 AI hand-gun row has no `cd`
    /// value although its sibling hand-gun rows use 0.2 s; keep that value as
    /// a compatibility fallback so a cancelled burst cannot refire instantly.
    pub fn release_cooldown(&self) -> Option<f32> {
        if self.delay_cd == 0 {
            return None;
        }
        self.cd.or_else(|| {
            (self.weapon_component.as_deref() == Some("weapon_hand_gun")).then_some(0.2)
        })
    }

    /// Weapon rows whose server body is traced directly by the native combat
    /// action rather than an `emit` row.
    pub fn is_direct_attack(&self) -> bool {
        matches!(
            self.weapon_component.as_deref(),
            Some(
                "weapon_projectile"
                    | "weapon_mortar"
                    | "weapon_missile"
                    | "weapon_gatlin"
                    | "weapon_firegun"
                    | "weapon_snipher"
                    | "weapon_hand_gun"
                    | "weapon_auto_shoot"
                    | "weapon_big_auto_gun"
                    | "weapon_laser"
                    | "weapon_railgun"
            )
        )
    }

    pub fn is_melee_attack(&self) -> bool {
        self.weapon_component.as_deref() == Some("weapon_melee")
    }

    /// First native `emit_*` action named by this skill row.
    pub fn emitter_action_id(&self) -> Option<&str> {
        fn find<'a>(value: &'a serde_json::Value, output: &mut Option<&'a str>) {
            match value {
                serde_json::Value::String(action)
                    if action.starts_with("emit_") && output.is_none() =>
                {
                    *output = Some(action.as_str());
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        find(item, output);
                    }
                }
                serde_json::Value::Object(items) => {
                    for item in items.values() {
                        find(item, output);
                    }
                }
                _ => {}
            }
        }
        let mut output = None;
        find(&self.start_action, &mut output);
        output
    }

    fn ammunition(&self) -> Option<AmmunitionConfig> {
        Some(AmmunitionConfig {
            amount: u8::try_from(self.ammunition_amount?)
                .ok()
                .filter(|v| *v > 0)?,
            interval: self
                .ammunition_inc_interval
                .filter(|interval| interval.is_finite() && *interval > 0.0)?,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct AmmunitionConfig {
    amount: u8,
    interval: f32,
}

#[derive(Clone, Debug, Deserialize)]
struct BlockFightData {
    weapon_id: Option<u32>,
    ai_weapon_id: Option<u32>,
    max_hp: u16,
    mass: f32,
    #[serde(default)]
    sort_quality: u32,
    wheel_id: Option<u32>,
    #[serde(default)]
    wheel_pos: BTreeMap<u32, Vec<Vec<f32>>>,
}

/// Exact `info_wheel.DATA` parameters; lengths and spring coefficients use
/// the original table's units, before the client's TANK_LEN_SCALE of 10.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelProfile {
    pub id: u32,
    pub width: f32,
    pub radius: f32,
    pub thickness_angular: f32,
    pub spring: f32,
    pub damper: f32,
    pub quadratic: u8,
    pub suspension_travel: f32,
    pub short_travel: f32,
    pub steer_angle_max: f32,
    pub steer_speed: f32,
    pub max_torque: f32,
    pub max_rpm: f32,
    pub passive_brake_max_torque: f32,
    pub reverse_brake_max_rpm: f32,
    pub basic_friction_torque: f32,
    pub full_compress_friction_torque: f32,
    pub grip_long: f32,
    pub grip_lat: f32,
    pub drive_turn_power: f32,
    pub drive_turn_differential: f32,
    pub drive_turn_brake: f32,
    pub turn_on_spot_power: f32,
    pub is_leg: bool,
    pub is_levitator: bool,
    pub is_track: bool,
    pub anim_length: f32,
    pub jump_distance_factor: f32,
    pub torque_curve: &'static [[f32; 4]],
    pub friction_long: &'static [[f32; 4]],
    pub friction_lat: &'static [[f32; 4]],
    pub jump_impulse: &'static [[f32; 2]],
}

fn compatibility_profile(spec: &WheelSpec) -> WheelProfile {
    WheelProfile {
        id: spec.id,
        width: spec.width,
        radius: spec.radius,
        thickness_angular: spec.thickness_angular,
        spring: spec.spring,
        damper: spec.damper,
        quadratic: spec.quadratic as u8,
        suspension_travel: spec.suspension_travel,
        short_travel: spec.short_travel.unwrap_or(0.0),
        steer_angle_max: spec.steer_angle_max,
        steer_speed: spec.steer_speed,
        max_torque: spec.max_torque,
        max_rpm: spec.max_rpm,
        passive_brake_max_torque: spec.passive_brake_max_torque,
        reverse_brake_max_rpm: spec.reverse_brake_max_rpm,
        basic_friction_torque: spec.basic_friction_torque,
        full_compress_friction_torque: spec.full_compress_friction_torque,
        grip_long: spec.grip_long,
        grip_lat: spec.grip_lat,
        drive_turn_power: spec.drive_turn_power,
        drive_turn_differential: spec.drive_turn_differential,
        drive_turn_brake: spec.drive_turn_brake,
        turn_on_spot_power: spec.turn_on_spot_power,
        is_leg: spec.is_leg,
        is_levitator: spec.is_levitator,
        is_track: spec.is_track,
        anim_length: spec.anim_length.unwrap_or(0.0),
        jump_distance_factor: spec.jump_distance_factor,
        torque_curve: spec.torque_curve,
        friction_long: spec.friction_long,
        friction_lat: spec.friction_lat,
        jump_impulse: spec.jump_impulse,
    }
}

/// The legacy profile view is derived once from the complete recovered table.
/// `Option` columns become `0.0` only in this compatibility view; new callers
/// keep the absence information by using `wheel_spec`.
fn compatibility_profiles() -> &'static [WheelProfile] {
    static PROFILES: std::sync::OnceLock<Vec<WheelProfile>> = std::sync::OnceLock::new();
    PROFILES.get_or_init(|| {
        crate::wheel_catalog::all()
            .iter()
            .map(compatibility_profile)
            .collect()
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHealth {
    pub block_guid: u64,
    pub block_type: u32,
    pub max_hp: u16,
    pub hp: u16,
}

/// Attack rows are the ones the combat loop must be able to fire: direct
/// bodies, melee hits, or a native `emit_*` action. Cores, shields, jets and
/// other abilities also carry a `weapon_id`, so the presence of that column
/// alone does not make a block a weapon.
pub(crate) fn is_attack_skill(skill: &SkillConfig) -> bool {
    skill.is_direct_attack()
        || skill.is_melee_attack()
        || skill.emitter_action_id().is_some()
        || skill.damage.is_some()
        || matches!(
            skill.weapon_component.as_deref(),
            Some(
                "weapon_tracker"
                    | "weapon_missile"
                    | "weapon_gravity_bomb"
                    | "weapon_shock_bomb"
                    | "weapon_airdefence"
                    | "weapon_firework"
            )
        )
}

/// `info_block.DATA[type_id].is_core` from the recovered client static data.
pub fn is_core(block_type: u32) -> bool {
    matches!(
        block_type,
        1001 | 1011
            | 1021
            | 1031
            | 1041
            | 1042
            | 1043
            | 1044
            | 1045
            | 1051
            | 1061
            | 1062
            | 1063
            | 1064
            | 1065
            | 1066
            | 1067
            | 1068
            | 1069
            | 1070
            | 1071
            | 1072
            | 1073
            | 1081
            | 1082
            | 1091
            | 1101
            | 1110
            | 1120
            | 1130
            | 1000001
            | 1000102
            | 1000103
            | 1000104
            | 1000105
            | 3612041
            | 5001001
            | 5001101
            | 5001102
            | 5001103
            | 6001001
            | 6001002
            | 6001003
    )
}

/// Shield-class blocks from the recovered `info_block` table.
///
/// `7020/7021/7022` and their AI rows `1007020..1007022` are the three
/// `海王盾` tiers (`block_type` 护盾); `3307010` is `苍穹守护`
/// (`block_type` 重装护盾). Game3023 is emitted only after the client's
/// `xgame/system/bullet.nxs::_perform_hit_tank_action` resolves
/// `decode_hash_shield(block_hash)`, so a report naming any other block is
/// not a shield hit.
pub fn is_shield_block(block_type: u32) -> bool {
    matches!(block_type, 7020..=7022 | 1007020..=1007022 | 3307010)
}

/// Block rows that can resolve a `skill_shield_ult` weapon row.
///
/// `info_skill` has 3307010/3307011; AI and garage aliases keep the same
/// recovered ids, so both are listed explicitly. The earlier
/// `block_type % 1_000_000` tail test never matched `3307010` itself
/// (`3_307_010 % 1_000_000 == 307_010`).
pub fn is_ult_shield_block(block_type: u32) -> bool {
    matches!(block_type, 3_307_010 | 3_307_011)
}

/// Spawn-time Game303 state for every shield block in a blueprint.
///
/// The official s4 trace shows a tank with four 7020 blocks receiving four
/// `enable=1, status=1.0` frames on entry, and tanks with 3307010 blocks
/// receiving `enable=0, status=0.0` until their shared energy regenerates.
/// The client's `on_all_models_loaded` otherwise starts ordinary shields with
/// `enable_shield(False)` because no state has been stored yet.
pub fn shield_spawn_frames(
    guid: u64,
    plan: &crate::trial_messages::BlueprintData,
) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    for block in &plan.plan {
        let ordinary = matches!(block.block_type, 7020..=7022 | 1007020..=1007022);
        let ultimate = is_ult_shield_block(block.block_type);
        if !ordinary && !ultimate {
            continue;
        }
        let Ok(position) = <[i16; 3]>::try_from(block.position.as_slice()) else {
            continue;
        };
        frames.push(crate::arena_messages::combat_sync_shield(
            guid,
            grid_position_key(position),
            ordinary,
            if ordinary { 1.0 } else { 0.0 },
        ));
    }
    frames
}

/// Original create_block_ent distinguishes an autonomous robot from a human
/// or a robot carrying the ctrl_robot tag when selecting the weapon row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EquipmentControl {
    Player,
    AutonomousRobot,
    ControlledRobot,
}

/// Outcome of reading one weapon's exact emitter rows for shield damage.
enum EmitterShield {
    /// No `raycast_emit_<id>` / `fake_raycast_emit_<id>` / `emit_<id>` row.
    Missing,
    /// Every matching emitter names the same shield value.
    Unique(u16),
    /// Matching emitters disagree; the hit must stay unresolved.
    Conflicting,
}

#[derive(Clone, Debug, Default)]
pub struct CombatCatalog {
    base: BTreeMap<u32, BlockFightData>,
    overrides: BTreeMap<u32, BTreeMap<u32, BlockFightData>>,
    garage_names: BTreeMap<u32, String>,
    skills: BTreeMap<u32, SkillConfig>,
    skill_properties: BTreeMap<String, SkillProperty>,
    emp_silence_blocks: BTreeSet<u32>,
    damage: BTreeMap<u32, WeaponDamage>,
    pub actions: BTreeMap<String, serde_json::Value>,
    pub hercules: HerculesCatalog,
    /// Per-weapon shield damage from the client's `attr_subshield_<id>` rows.
    /// Kept apart from `damage` because those rows carry no HP column.
    shield: BTreeMap<u32, u16>,
    /// `damage_*` actions whose recovered action graph proves a straight
    /// single-target raycast, mapped to each native ray row's weapon id and
    /// distance. Actions that also appear in an `emit_*` projectile row, or
    /// that only appear in overlap/persist/server rows, stay absent and keep
    /// the old 1033 path.
    direct_damage: BTreeMap<String, BTreeMap<u32, f32>>,
}

/// One recovered `weapon_id -> HP damage` row. `damage_vs_module` fills
/// `SkillConfig.damage`; core and building hits consume their columns through
/// `route_damage`/`route_damage_for_action` and placed-building settlement.
/// Shield collisions keep the concrete `attr_subshield_*` action value first.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct WeaponDamage {
    pub damage_vs_module: u16,
    pub damage_vs_core: u16,
    #[serde(default)]
    pub damage_vs_shield: Option<u16>,
    #[serde(default)]
    pub damage_vs_building: Option<u16>,
}

#[derive(Deserialize)]
struct DamageEntry {
    weapon_id: u32,
    #[serde(default)]
    aliases: Vec<u32>,
    damage_vs_module: u16,
    damage_vs_core: u16,
    #[serde(default)]
    damage_vs_shield: Option<u16>,
    #[serde(default)]
    damage_vs_building: Option<u16>,
}

#[derive(Deserialize)]
struct DamageContract {
    #[serde(default)]
    recovered: Vec<DamageEntry>,
    #[serde(default)]
    shield_damage: Vec<ShieldDamageEntry>,
}

/// One `attr_subshield_<weapon id>` row. The native `shield_actions` action
/// list names it, and its `attrs.shield_damage` is the absolute shield value
/// the hit consumes.
#[derive(Deserialize)]
struct ShieldDamageEntry {
    weapon_id: u32,
    damage_vs_shield: u16,
    #[serde(default)]
    blocks: Vec<u32>,
}

/// Recovered HP damage table. The client archive has no per-hit HP column;
/// this file combines the 2019 official module table, the 2023 player
/// measurement table and the client's `attr_subshield_*` rows. Recovered rows
/// are kept separate from the mortar-only private compatibility defaults.
const RECOVERED_WEAPON_DAMAGE: &str =
    include_str!("../defaults/weapon_damage.json");

                                                                              /// the 2019 official 霜鸟 row and the second tier of the 2023 player table both
/// give 10 module / 10 core / 1 shield / 10 building for `1004121`. Keep this
/// fallback until the shared recovered table carries the same row, so a stale
/// table cannot silently re-open the empty `overlap_1004121` action.
const P1_1004121_DAMAGE: WeaponDamage = WeaponDamage {
    damage_vs_module: 10,
    damage_vs_core: 10,
    damage_vs_shield: Some(1),
    damage_vs_building: Some(10),
};

#[derive(Clone, Debug)]
pub struct EquippedWeapon {
    pub block_guid: u64,
    pub weapon_type_id: u32,
    pub config: SkillConfig,
}

/// Recovered blast envelope of one bomb-projector shot. The catalog names no
/// `bomb_range`/`blast_radius`/`damage_attenuation`; the only blast geometry
/// present is the emit action's collider (`emit_4100.geom.size`), shared by
/// 4100/4101/4004102/1004100/5004100/5004101. The private server applies a
/// linear falloff across that recovered envelope because the native rows carry
/// no attenuation curve of their own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrenadeBlast {
    pub radius: f32,
}

/// Recovered `info_combat_actions` row with `template: "recoil"`.
///
/// The action is named by `info_skill.start_action`, targets `_att_id` (the
/// shooter's own tank) and carries the push magnitude in `value`. Its `pos` and
/// `dir` dependencies are `external,barrel_pos_skill` / `external,barrel_dir_skill`,
/// so the impulse always runs opposite the barrel that fired.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecoilImpulse {
    pub value: f32,
}

impl GrenadeBlast {
    pub fn damage_at(&self, base: u16, distance: f32) -> u16 {
        if base == 0 || !distance.is_finite() || distance < 0.0 || distance > self.radius {
            return 0;
        }
        let scale = (1.0 - distance / self.radius).clamp(0.0, 1.0);
        ((f32::from(base) * scale).round() as u16).max(1).min(base)
    }
}

/// Whether one recovered action row names `action` in one of its child action
/// lists. The row's own `id` is skipped: every row names itself there, and
/// that self-reference says nothing about the hit shape.
fn row_references_action(value: &serde_json::Value, action: &str) -> bool {
    fn contains(value: &serde_json::Value, action: &str) -> bool {
        match value {
            serde_json::Value::String(name) => name == action,
            serde_json::Value::Array(items) => items.iter().any(|item| contains(item, action)),
            serde_json::Value::Object(fields) => fields
                .iter()
                .any(|(key, item)| key != "id" && contains(item, action)),
            _ => false,
        }
    }
    contains(value, action)
}

/// Recover the `damage_*` rows that the native action graph proves are
/// straight single-target raycast hits.
///
/// A row qualifies only when every referencing emitter is a
/// `raycast_emit`/`fake_raycast_emit` row with `geom.type=0`,
/// `do_fly_simulate=0` and a positive `distance`. The same name appearing in
/// any `emit_*` row makes the shape ambiguous (projectile versus ray), so it
/// is deliberately left out instead of guessing.
fn classify_direct_damage(
    actions: &BTreeMap<String, serde_json::Value>,
) -> BTreeMap<String, BTreeMap<u32, f32>> {
    let mut output = BTreeMap::new();
    for action in actions.keys().filter(|name| name.starts_with("damage_")) {
        let mut ray_distances: BTreeMap<u32, f32> = BTreeMap::new();
        let mut projectile = false;
        for (row_id, row) in actions {
            if !row_references_action(row, action) {
                continue;
            }
            match row.get("template").and_then(serde_json::Value::as_str) {
                Some("raycast_emit" | "fake_raycast_emit") => {
                    let straight = row
                        .get("do_fly_simulate")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0)
                        == 0
                        && row
                            .get("geom")
                            .and_then(|geom| geom.get("type"))
                            .and_then(serde_json::Value::as_u64)
                            == Some(0);
                    let distance = row
                        .get("distance")
                        .and_then(serde_json::Value::as_f64)
                        .map(|value| value as f32)
                        .filter(|value| value.is_finite() && *value > 0.0);
                    let weapon = row_id
                        .strip_prefix("raycast_emit_")
                        .or_else(|| row_id.strip_prefix("fake_raycast_emit_"))
                        .and_then(|rest| rest.split('_').next())
                        .and_then(|id| id.parse::<u32>().ok());
                    if straight && let (Some(distance), Some(weapon)) = (distance, weapon) {
                        ray_distances
                            .entry(weapon)
                            .and_modify(|current| *current = current.min(distance))
                            .or_insert(distance);
                    }
                }
                Some("emit") => projectile = true,
                _ => {}
            }
        }
        if !projectile && !ray_distances.is_empty() {
            output.insert(action.clone(), ray_distances);
        }
    }
    output
}

impl CombatCatalog {
    fn garage_modes(&self) -> Vec<u32> {
        let mut modes: Vec<u32> = self.overrides.keys().copied().collect();
        if !modes.contains(&0) {
            modes.push(0);
        }
        modes.sort_unstable();
        modes
    }

    fn garage_name(&self, garage_mode: u32) -> String {
        if garage_mode == 0 {
            return "base".to_owned();
        }
        self.garage_names
            .get(&garage_mode)
            .cloned()
            .unwrap_or_else(|| format!("garage_{garage_mode}"))
    }

    fn fight_data(&self, garage_mode: u32, block_type: u32) -> Option<&BlockFightData> {
        self.overrides
            .get(&garage_mode)
            .and_then(|table| table.get(&block_type))
            .or_else(|| self.base.get(&block_type))
    }

    /// Resolve the complete original `info_wheel` row through the selected
    /// garage's block data, exactly as the client wheel manager chooses
    /// `wheel_id`. All 78 recovered rows are available here.
    pub fn wheel_spec(&self, garage_mode: u32, block_type: u32) -> Option<&'static WheelSpec> {
        let wheel_id = self.fight_data(garage_mode, block_type)?.wheel_id?;
        crate::wheel_catalog::lookup(wheel_id)
    }

    /// Compatibility wrapper for older callers. The returned profile is
    /// derived from the same complete `info_wheel` table; new movement code
    /// uses `wheel_spec` so absent `short_travel`/`anim_length` stay absent.
    pub fn wheel_profile(
        &self,
        garage_mode: u32,
        block_type: u32,
    ) -> Option<&'static WheelProfile> {
        let id = self.wheel_spec(garage_mode, block_type)?.id;
        compatibility_profiles()
            .iter()
            .find(|profile| profile.id == id)
    }

    /// Wheel attachment offsets from the same garage-specific block row.
    pub fn wheel_positions(
        &self,
        garage_mode: u32,
        block_type: u32,
        skin: u32,
    ) -> Option<&[Vec<f32>]> {
        self.fight_data(garage_mode, block_type)?
            .wheel_pos
            .get(&skin)
            .map(Vec::as_slice)
    }

    /// The same selected combat row used by `total_mass`, for one block.
    pub(crate) fn block_mass(&self, garage_mode: u32, block_type: u32) -> Option<f32> {
        self.fight_data(garage_mode, block_type).map(|row| row.mass)
    }

    /// Sum the equipped blocks' recovered mass for the private physics body.
    /// Garage overrides select the entire row, as with HP and weapon config.
    pub fn total_mass(
        &self,
        garage_mode: u32,
        plan: &crate::trial_messages::BlueprintData,
    ) -> Result<f32, CombatError> {
        plan.plan.iter().try_fold(0.0, |total, block| {
            Ok(total
                + self
                    .fight_data(garage_mode, block.block_type)
                    .ok_or(CombatError)?
                    .mass)
        })
    }

    /// Original BlockCombat initializes both max_hp and hp directly from the
    /// selected block-fight row. Native block_map keeps the first grid cell.
    pub fn initial_health(
        &self,
        garage_mode: u32,
        plan: &crate::trial_messages::BlueprintData,
    ) -> Result<BTreeMap<u32, BlockHealth>, CombatError> {
        let mut health = BTreeMap::new();
        for block in &plan.plan {
            let position: [i16; 3] = block
                .position
                .as_slice()
                .try_into()
                .map_err(|_| CombatError)?;
            let row = self
                .fight_data(garage_mode, block.block_type)
                .ok_or(CombatError)?;
            health
                .entry(grid_position_key(position))
                .or_insert(BlockHealth {
                    block_guid: block.id,
                    block_type: block.block_type,
                    max_hp: row.max_hp,
                    hp: row.max_hp,
                });
        }
        Ok(health)
    }

    /// Exhaustive resolution audit for the recovered module catalog.
    ///
    /// Every original block must resolve mass, HP, the manual and autonomous
    /// weapon rows, the `info_wheel` profile and every authored wheel offset in
    /// every garage mode. The private server must never invent an engine row
    /// that only resolves in one garage.
    pub fn audit_modules(&self) -> ModuleAudit {
        let garage_modes = self.garage_modes();

        let mut audit = ModuleAudit {
            garage_modes: garage_modes.clone(),
            blocks: self.base.len(),
            ..ModuleAudit::default()
        };
        for row in self.base.values() {
            if row
                .weapon_id
                .and_then(|id| self.skills.get(&id))
                .is_some_and(is_attack_skill)
            {
                audit.weapons += 1;
            }
            if row.wheel_id.is_some() {
                audit.movement += 1;
            }
        }
        for &mode in &garage_modes {
            for &block_type in self.base.keys() {
                let Some(row) = self.fight_data(mode, block_type) else {
                    audit
                        .failures
                        .push(format!("fight_row {mode}/{block_type}"));
                    continue;
                };
                let block = BlueprintBlock {
                    id: 1,
                    block_type,
                    rotation: 0,
                    position: vec![0, 0, 0],
                };
                let plan = crate::trial_messages::BlueprintData {
                    id: 1,
                    name: Vec::new(),
                    painting_plans: Vec::new(),
                    plan: vec![block.clone()],
                    skill_plan: Vec::new(),
                    skin_plans: Vec::new(),
                    decal_plans: Vec::new(),
                    trumpet_plans: Vec::new(),
                };
                match self.total_mass(mode, &plan) {
                    Ok(mass) if mass > 0.0 => {}
                    _ => audit.failures.push(format!("mass {mode}/{block_type}")),
                }
                match self.initial_health(mode, &plan) {
                    Ok(health) if health.values().all(|block| block.max_hp > 0) => {}
                    _ => audit.failures.push(format!("hp {mode}/{block_type}")),
                }
                let attack = row
                    .weapon_id
                    .and_then(|id| self.skills.get(&id))
                    .is_some_and(is_attack_skill);
                if attack {
                    for (control, label) in [
                        (EquipmentControl::Player, "manual"),
                        (EquipmentControl::AutonomousRobot, "robot"),
                    ] {
                        match self.weapon(mode, &block, control) {
                            Some(weapon)
                                if weapon.config.interval.is_some()
                                    || weapon.config.cd.is_some() => {}
                            _ => audit
                                .failures
                                .push(format!("weapon_{label} {mode}/{block_type}")),
                        }
                    }
                }
                if let Some(wheel_id) = row.wheel_id {
                    if crate::wheel_catalog::lookup(wheel_id).is_none() {
                        audit
                            .failures
                            .push(format!("wheel_spec {mode}/{block_type}/{wheel_id}"));
                    }
                    if self.wheel_profile(mode, block_type).is_none() {
                        audit
                            .failures
                            .push(format!("wheel_profile {mode}/{block_type}"));
                    }
                    for &skin in row.wheel_pos.keys() {
                        if self
                            .wheel_positions(mode, block_type, skin)
                            .is_none_or(|points| points.is_empty())
                        {
                            audit
                                .failures
                                .push(format!("wheel_pos {mode}/{block_type}/{skin}"));
                        }
                    }
                }
            }
        }
        audit
    }

    /// Detailed read-only rows for the administrator module audit page.
    ///
    /// This mirrors [`Self::audit_modules`] checks and reason strings while
    /// retaining the per-module and per-garage values needed by the UI.
    pub fn module_audit_report(&self) -> ModuleAuditReport {
        let garage_modes = self.garage_modes();
        let mut garage_summaries: Vec<ModuleGarageSummary> = garage_modes
            .iter()
            .map(|&garage_mode| ModuleGarageSummary {
                garage_mode,
                name: self.garage_name(garage_mode),
                parsed: 0,
                failed: 0,
            })
            .collect();
        let mut items = Vec::with_capacity(self.base.len());
        let mut failures = Vec::new();
        let mut attack_count = 0usize;
        let mut movement_count = 0usize;

        for (&type_id, base_row) in &self.base {
            let attack = base_row
                .weapon_id
                .and_then(|id| self.skills.get(&id))
                .is_some_and(is_attack_skill);
            let movement = base_row.wheel_id.is_some();
            if attack {
                attack_count += 1;
            }
            if movement {
                movement_count += 1;
            }
            let block = BlueprintBlock {
                id: 1,
                block_type: type_id,
                rotation: 0,
                position: vec![0, 0, 0],
            };
            let plan = crate::trial_messages::BlueprintData {
                id: 1,
                name: Vec::new(),
                painting_plans: Vec::new(),
                plan: vec![block.clone()],
                skill_plan: Vec::new(),
                skin_plans: Vec::new(),
                decal_plans: Vec::new(),
                trumpet_plans: Vec::new(),
            };
            let mut garage_audits = Vec::with_capacity(garage_modes.len());
            let mut failed_garages = 0usize;

            for (summary, &garage_mode) in garage_summaries.iter_mut().zip(garage_modes.iter()) {
                let name = summary.name.clone();
                let mut reasons = Vec::new();
                let mut mass = 0.0f32;
                let mut max_hp = 0u16;
                if let Some(row) = self.fight_data(garage_mode, type_id) {
                    mass = row.mass;
                    max_hp = row.max_hp;
                    match self.total_mass(garage_mode, &plan) {
                        Ok(total) if total > 0.0 => {}
                        _ => reasons.push(format!("mass {garage_mode}/{type_id}")),
                    }
                    match self.initial_health(garage_mode, &plan) {
                        Ok(health) if health.values().all(|block| block.max_hp > 0) => {}
                        _ => reasons.push(format!("hp {garage_mode}/{type_id}")),
                    }
                    if attack {
                        for (control, label) in [
                            (EquipmentControl::Player, "manual"),
                            (EquipmentControl::AutonomousRobot, "robot"),
                        ] {
                            match self.weapon(garage_mode, &block, control) {
                                Some(weapon)
                                    if weapon.config.interval.is_some()
                                        || weapon.config.cd.is_some() => {}
                                _ => {
                                    reasons.push(format!("weapon_{label} {garage_mode}/{type_id}"))
                                }
                            }
                        }
                    }
                    if let Some(wheel_id) = base_row.wheel_id {
                        if crate::wheel_catalog::lookup(wheel_id).is_none() {
                            reasons.push(format!("wheel_spec {garage_mode}/{type_id}/{wheel_id}"));
                        }
                        if self.wheel_profile(garage_mode, type_id).is_none() {
                            reasons.push(format!("wheel_profile {garage_mode}/{type_id}"));
                        }
                        for &skin in base_row.wheel_pos.keys() {
                            if self
                                .wheel_positions(garage_mode, type_id, skin)
                                .is_none_or(|points| points.is_empty())
                            {
                                reasons.push(format!("wheel_pos {garage_mode}/{type_id}/{skin}"));
                            }
                        }
                    }
                } else {
                    reasons.push(format!("fight_row {garage_mode}/{type_id}"));
                }

                let parsed = reasons.is_empty();
                if parsed {
                    summary.parsed += 1;
                } else {
                    summary.failed += 1;
                    failed_garages += 1;
                    failures.push(ModuleAuditFailure {
                        type_id,
                        garage_mode,
                        name: name.clone(),
                        reasons: reasons.clone(),
                    });
                }
                garage_audits.push(ModuleGarageAudit {
                    garage_mode,
                    name,
                    parsed,
                    mass,
                    max_hp,
                    attack,
                    movement,
                    reasons,
                });
            }

            items.push(ModuleAuditEntry {
                type_id,
                quality: base_row.sort_quality,
                mass: base_row.mass,
                max_hp: base_row.max_hp,
                attack,
                movement,
                parsed: failed_garages == 0,
                failed_garages,
                garages: garage_audits,
            });
        }

        let parsed = items.iter().filter(|item| item.parsed).count();
        ModuleAuditReport {
            total: items.len(),
            parsed,
            failed: items.len() - parsed,
            attack: attack_count,
            movement: movement_count,
            garages: garage_summaries,
            items,
            failures,
        }
    }

    pub fn from_recovered_contract(input: &[u8]) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct BlockBuffCategoryGroup {
            categories: Vec<u8>,
            block_types: Vec<u32>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Contract {
            base_block_data: BTreeMap<u32, BlockFightData>,
            garage_block_overrides: BTreeMap<u32, BTreeMap<u32, BlockFightData>>,
            #[serde(default)]
            garage_fight_names: BTreeMap<u32, String>,
            skills: BTreeMap<u32, SkillConfig>,
            #[serde(default)]
            skill_properties: BTreeMap<String, SkillProperty>,
            #[serde(default)]
            block_buff_category_groups: Vec<BlockBuffCategoryGroup>,
            actions: BTreeMap<String, serde_json::Value>,
        }
        let data: Contract = serde_json::from_slice(input)?;
        let damage_contract: DamageContract = serde_json::from_str(RECOVERED_WEAPON_DAMAGE)?;
        let mut skills = data.skills;
        let mut damage = BTreeMap::new();
        for entry in damage_contract.recovered {
            if entry.damage_vs_module == 0 {
                continue;
            }
            let profile = WeaponDamage {
                damage_vs_module: entry.damage_vs_module,
                damage_vs_core: entry.damage_vs_core,
                damage_vs_shield: entry.damage_vs_shield,
                damage_vs_building: entry.damage_vs_building,
            };
            // The 2nd/3rd sniper and grenade tiers name their skill with a
            // different id than the block row (4004102 / 4004052), so aliases
            // carry the same recovered profile as the canonical weapon id.
            for id in std::iter::once(entry.weapon_id).chain(entry.aliases.iter().copied()) {
                damage.insert(id, profile);
                if let Some(skill) = skills.get_mut(&id) {
                    skill.damage = Some(entry.damage_vs_module);
                }
            }
            // A block alias such as 5012 has no skill row of its own; its
            // playable skill is the base block's `weapon_id` (4005012), and a
            // garage row can name a different variant (3305010 -> 3305011).
            // Mirror the recovered profile onto every skill id those rows
            // select so `weapon()` sees it.
            for (type_id, row) in data
                .base_block_data
                .iter()
                .chain(
                    data.garage_block_overrides
                        .iter()
                        .flat_map(|(_, table)| table.iter()),
                )
            {
                if (*type_id == entry.weapon_id || entry.aliases.contains(type_id))
                    && let Some(weapon_id) = row.weapon_id
                {
                    damage.insert(weapon_id, profile);
                    if let Some(skill) = skills.get_mut(&weapon_id) {
                        skill.damage = Some(entry.damage_vs_module);
                    }
                }
            }
        }
        if !damage.contains_key(&1_004_121) {
            damage.insert(1_004_121, P1_1004121_DAMAGE);
            if let Some(skill) = skills.get_mut(&1_004_121) {
                skill.damage = Some(P1_1004121_DAMAGE.damage_vs_module);
            }
        }
        // 4070 was historically injected as 150. Its player-table attribution
        // was wrong, so keep that existing value only as a private default.
        if let Some(skill) = skills.get_mut(&4070) {
            skill.damage = crate::arena::volley::mortar::compatibility_damage(4070);
        }
        // The runtime contract carries a synthesized `damage_3204020_0`
        // duplicate. The native emitter destroy action names the exact
        // `damage_3204020` row, so remove the duplicate that would otherwise
        // win `resolve_shell_hit`'s numbered lookup.
        let mut actions = data.actions;
        actions.remove("damage_3204020_0");
        let direct_damage = classify_direct_damage(&actions);
        let mut shield: BTreeMap<u32, u16> = BTreeMap::new();
        for entry in damage_contract.shield_damage {
            shield.insert(entry.weapon_id, entry.damage_vs_shield);
            for block in entry.blocks {
                shield.entry(block).or_insert(entry.damage_vs_shield);
            }
        }
        // Rows that predate the dedicated table still carry the same column
        // inline; fold them in so both sources agree.
        for (weapon_id, profile) in &damage {
            if let Some(value) = profile.damage_vs_shield {
                shield.entry(*weapon_id).or_insert(value);
            }
        }
        Ok(Self {
            base: data.base_block_data,
            overrides: data.garage_block_overrides,
            garage_names: data.garage_fight_names,
            skills,
            skill_properties: data.skill_properties,
            emp_silence_blocks: data
                .block_buff_category_groups
                .into_iter()
                .filter(|group| {
                    group.categories.iter().any(|tag| matches!(tag, 1 | 2 | 4 | 10))
                })
                .flat_map(|group| group.block_types)
                .collect(),
            damage,
            actions,
            hercules: HerculesCatalog::from_json(input)?,
            shield,
            direct_damage,
        })
    }

    /// Categories accepted by the recovered `[6, 9]` EMP child buff rows.
    pub(crate) fn emp_silence_affected(&self, block_type: u32) -> bool {
        self.emp_silence_blocks.contains(&block_type)
    }

    /// Resolve the logical weapon for a block from the recovered rows.
    ///
    /// The native scene uses the current gameplay's fight row: player and
    /// controlled-robot blocks use its `weapon_id`, autonomous robots use
    /// its `ai_weapon_id` first. Retain the previous private-server fallback
    /// for rows without a usable native id.
    fn weapon_type_id(
        &self,
        garage_mode: u32,
        block_type: u32,
        control: EquipmentControl,
    ) -> Option<u32> {
        let selected = self.fight_data(garage_mode, block_type)?;
        let base = self.base.get(&block_type);
        let garage = self
            .overrides
            .get(&garage_mode)
            .and_then(|table| table.get(&block_type));
        let own = self.skills.contains_key(&block_type).then_some(block_type);
        let candidates = match control {
            EquipmentControl::Player | EquipmentControl::ControlledRobot => [
                selected.weapon_id,
                own,
                base.and_then(|row| row.weapon_id),
                base.and_then(|row| row.ai_weapon_id),
                garage.and_then(|row| row.weapon_id),
                garage.and_then(|row| row.ai_weapon_id),
            ],
            EquipmentControl::AutonomousRobot => [
                selected.ai_weapon_id,
                selected.weapon_id,
                base.and_then(|row| row.ai_weapon_id),
                base.and_then(|row| row.weapon_id),
                own,
                garage.and_then(|row| row.ai_weapon_id),
            ],
        };
        candidates
            .into_iter()
            .flatten()
            .find(|weapon_id| self.skills.contains_key(weapon_id))
    }

    /// The single physical-variant lookup: a block selects its native skill id
    /// first, then that skill id selects exactly one recovered damage profile.
    /// Aliases only name equivalent skill ids; they never override a shared
    /// skill such as `4042 -> 1004041` with a different physical tier.
    pub fn weapon_variant(
        &self,
        garage_mode: u32,
        block_type: u32,
        control: EquipmentControl,
    ) -> Option<(u32, WeaponDamage)> {
        let weapon_type_id = self.weapon_type_id(garage_mode, block_type, control)?;
        let damage = self.damage_profile_for_skill(garage_mode, block_type, control, weapon_type_id)?;
        Some((weapon_type_id, damage))
    }

    fn damage_profile_for_skill(
        &self,
        garage_mode: u32,
        block_type: u32,
        control: EquipmentControl,
        weapon_type_id: u32,
    ) -> Option<WeaponDamage> {
        if let Some(damage) = self.damage.get(&weapon_type_id) {
            return Some(*damage);
        }
        if matches!(control, EquipmentControl::AutonomousRobot) {
            if let Some(base) = self
                .fight_data(garage_mode, block_type)
                .and_then(|row| row.weapon_id)
                && let Some(damage) = self.damage.get(&base)
            {
                // An autonomous robot can fire a candidate AI skill while the
                // shipped base row owns the only recovered profile.
                return Some(*damage);
            }
            if block_type == 4070
                && let Some(damage) = crate::arena::volley::mortar::compatibility_damage(4070)
            {
                return Some(WeaponDamage {
                    damage_vs_module: damage,
                    damage_vs_core: damage,
                    damage_vs_shield: None,
                    damage_vs_building: None,
                });
            }
        }
        None
    }

    pub fn weapon(
        &self,
        garage_mode: u32,
        block: &BlueprintBlock,
        control: EquipmentControl,
    ) -> Option<EquippedWeapon> {
        let weapon_type_id = self.weapon_type_id(garage_mode, block.block_type, control)?;
        let mut config = self.skills.get(&weapon_type_id)?.clone();
        if let Some(damage) =
            self.damage_profile_for_skill(garage_mode, block.block_type, control, weapon_type_id)
        {
            config.damage = Some(damage.damage_vs_module);
        }
        Some(EquippedWeapon {
            block_guid: block.id,
            weapon_type_id,
            config,
        })
    }

    /// Recovered HP damage profile for one weapon id (canonical or alias).
    pub fn weapon_damage(&self, weapon_id: u32) -> Option<WeaponDamage> {
        self.damage.get(&weapon_id).copied()
    }

    /// Absolute shield value consumed by one hit of `weapon_id`, recovered
    /// from the client's `attr_subshield_<weapon id>` action row.
    pub fn shield_damage(&self, weapon_id: u32) -> Option<u16> {
        self.shield.get(&weapon_id).copied()
    }

    /// Shield value for one concrete action, preserving charged tiers.
    ///
    /// Resolution follows the original action graph:
    ///
    /// 1. the reported row's own `shield_actions` list, e.g.
    ///    `emit_1004043 -> attr_subshield_1004041` (60);
    /// 2. the exact emitters of the row's weapon id
    ///    (`raycast_emit_<id>` / `fake_raycast_emit_<id>` / `emit_<id>`) when
    ///    they name one unique value. `damage_4004042` carries no list of its
    ///    own but resolves `raycast_emit_4004042 -> attr_subshield_4040` (66);
    ///    emitters that disagree (`1062`: 300 vs 330) stay unresolved;
    /// 3. `attr_subshield_<id>[_<tier>]`, which keeps the charged
    ///    `damage_3104010_0..3` tiers (150/200/300/1000).
    pub fn shield_damage_for_action(&self, action_type: &[u8]) -> Option<u16> {
        let name = std::str::from_utf8(action_type).ok()?;
        if let Some(value) = self.action_shield_attribute(name) {
            return Some(value);
        }
        // An `attr_subshield_*` name is already the concrete attribute row a
        // projectile's `shield_actions` list names; resolve it directly.
        if name.starts_with("attr_subshield_") {
            return self.attr_shield_value(name);
        }
        let rest = name
            .strip_prefix("raycast_emit_")
            .or_else(|| name.strip_prefix("emit_"))
            .or_else(|| name.strip_prefix("damage_"))?;
        let mut parts = rest.split('_');
        let weapon_type = parts.next()?.parse::<u32>().ok()?;
        let tier = parts.next();
        match self.emitter_shield_damage(weapon_type) {
            EmitterShield::Unique(value) => return Some(value),
            EmitterShield::Conflicting => return None,
            EmitterShield::Missing => {}
        }
        if let Some(value) = tier
            .and_then(|tier| self.attr_shield_value(&format!("attr_subshield_{weapon_type}_{tier}")))
        {
            return Some(value);
        }
        self.attr_shield_value(&format!("attr_subshield_{weapon_type}"))
            .or_else(|| self.shield_damage(weapon_type))
    }

    /// `attrs.shield_damage` of one concrete `attr_subshield_*` row.
    fn attr_shield_value(&self, name: &str) -> Option<u16> {
        self.actions
            .get(name)?
            .get("attrs")?
            .get("shield_damage")?
            .as_u64()
            .and_then(|value| u16::try_from(value).ok())
    }

    /// First `attr_subshield_*` child named by one action row's own
    /// `shield_actions` array.
    fn action_shield_attribute(&self, action: &str) -> Option<u16> {
        let child = self
            .actions
            .get(action)?
            .get("shield_actions")?
            .as_array()?
            .iter()
            .filter_map(serde_json::Value::as_str)
            .find(|child| child.starts_with("attr_subshield_"))?;
        self.attr_shield_value(child)
    }

    /// Shield value named by the exact emitter rows of one weapon id.
    ///
    /// Only the three exact names are consulted; tier-suffixed emitters keep
    /// using the `attr_subshield_<id>_<tier>` fallback instead.
    ///
    /// `client_perform = 0` rows are the server-performed half of an emitter
    /// pair: their action list names the `damage_*` row and server-emitter
    /// cleanup, while the `client_perform = 1` sibling only predicts the shot.
    /// When both exist, the server value wins (`1062`: 330 over the client's
    /// 300; `1065`: 400 over 300).
    fn emitter_shield_damage(&self, weapon_type: u32) -> EmitterShield {
        let mut server_values = BTreeSet::new();
        let mut client_values = BTreeSet::new();
        for name in [
            format!("raycast_emit_{weapon_type}"),
            format!("fake_raycast_emit_{weapon_type}"),
            format!("emit_{weapon_type}"),
        ] {
            let Some(row) = self.actions.get(&name) else {
                continue;
            };
            let Some(value) = self.action_shield_attribute(&name) else {
                continue;
            };
            if row.get("client_perform").and_then(serde_json::Value::as_u64) == Some(0) {
                server_values.insert(value);
            } else {
                client_values.insert(value);
            }
        }
        let values = if server_values.is_empty() {
            client_values
        } else {
            server_values
        };
        match values.len() {
            0 => EmitterShield::Missing,
            1 => EmitterShield::Unique(values.first().copied().expect("one value")),
            _ => EmitterShield::Conflicting,
        }
    }

    /// Shield attribute named by a projectile emitter's own
    /// `shield_actions` list.
    ///
    /// `emit_5104011` launches a body whose overlap action is inherited from
    /// `5104010`, so the hit action name cannot say which variant fired. The
    /// emitter row keeps the authoritative `attr_subshield_*` child; return
    /// that exact row so a 7020 hit spends the documented value.
    pub fn shield_action_for_emitter(&self, emitter: &str) -> Option<String> {
        self.actions
            .get(emitter)?
            .get("shield_actions")?
            .as_array()?
            .iter()
            .filter_map(serde_json::Value::as_str)
            .find(|child| {
                self.actions
                    .get(*child)
                    .and_then(|row| row.get("attrs"))
                    .and_then(|attrs| attrs.get("shield_damage"))
                    .is_some()
            })
            .map(str::to_owned)
    }

    /// Resolve the blast profile named by a native `damage_<weapon type>`
    /// action. A missing profile is not an error: callers keep the original
    /// single-block projectile settlement.
    pub fn grenade_blast(&self, action_type: &[u8]) -> Option<GrenadeBlast> {
        let name = std::str::from_utf8(action_type).ok()?;
        let block_type = name
            .strip_prefix("damage_")?
            .split('_')
            .next()?
            .parse::<u32>()
            .ok()?;
        let skill = self.skill_for_block(block_type)?;
        if skill.component() != Some("skill_bomb_projector")
            && skill.skill_type.as_deref() != Some("skill_bomb_projector")
        {
            return None;
        }
        Some(GrenadeBlast {
            radius: self.blast_radius(skill)?,
        })
    }

    /// Recovered 1091 铠鼠 launch. The action row `core_force_<type_id>` is
    /// the authoritative charge-to-impulse source; no jump values are invented
    /// when either the skill row or action row is absent.
    pub fn core_jump(&self, block_type: u32) -> Option<CoreJumpConfig> {
        let skill = self.skills.get(&block_type)?;
        if skill.skill_type.as_deref() != Some("skill_armadillo")
            && skill.component() != Some("skill_armadillo")
        {
            return None;
        }
        let action = self.actions.get(&format!("core_force_{block_type}"))?;
        let force = action.get("value").and_then(serde_json::Value::as_f64)? as f32;
        let min_force = action
            .get("min_value")
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32)
            .unwrap_or(force);
        let max_charge_time = skill.max_charge_time?;
        let max_distance = skill.max_distance?;
        let cooldown = skill.cd_2.or(skill.cd).unwrap_or(0.0);
        (force > 0.0 && min_force > 0.0 && max_charge_time > 0.0 && max_distance > 0.0).then_some(
            CoreJumpConfig {
                block_type,
                cooldown,
                max_charge_time,
                max_distance,
                force,
                min_force,
            },
        )
    }

    fn skill_for_block(&self, block_type: u32) -> Option<&SkillConfig> {
        if let Some(skill) = self.skills.get(&block_type) {
            return Some(skill);
        }
        let direct = self.base.get(&block_type);
        let overrides = self
            .overrides
            .values()
            .filter_map(|table| table.get(&block_type));
        // Action-only callers have no garage mode. Keep the same source order
        // as `weapon`: base row first, then the deterministic garage tables.
        for row in direct.into_iter().chain(overrides) {
            for weapon_id in [row.weapon_id, row.ai_weapon_id].into_iter().flatten() {
                if let Some(skill) = self.skills.get(&weapon_id) {
                    return Some(skill);
                }
            }
        }
        None
    }

    /// Action ids named by one skill row's `start_action`, in table order.
    fn start_action_ids(skill: &SkillConfig) -> Vec<&str> {
        fn append<'a>(value: &'a serde_json::Value, output: &mut Vec<&'a str>) {
            match value {
                serde_json::Value::String(action) => output.push(action.as_str()),
                serde_json::Value::Array(items) => {
                    for item in items {
                        append(item, output);
                    }
                }
                serde_json::Value::Object(items) => {
                    for item in items.values() {
                        append(item, output);
                    }
                }
                _ => {}
            }
        }
        let mut output = Vec::new();
        match &skill.start_action {
            serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                append(&skill.start_action, &mut output);
            }
            serde_json::Value::String(action) => output.push(action.as_str()),
            _ => {}
        }
        output
    }

    /// Recovered emitter rows named by one skill, in start-action order.
    ///
    /// Charge weapons store several levels in one map; all of them are
    /// returned so a caller can select the level it actually fired instead of
    /// silently taking the first.
    pub fn emitter_profiles(&self, skill: &SkillConfig) -> Vec<EmitterProfile> {
        let mut output = Vec::new();
        let mut action_ids: Vec<String> = Self::start_action_ids(skill)
            .into_iter()
            .map(str::to_owned)
            .collect();
        // 3204020 names no start_action; its emit row is the native
        // `emit_<type_id>` convention followed by that skill. 1004043 and
        // 5004041 name only `persist_*` but still have that emit row.
        if let Some(type_id) = skill.type_id
            && (action_ids.is_empty()
                || crate::arena::volley::player_projectile_emit_fallback(type_id))
        {
            action_ids.push(format!("emit_{type_id}"));
        }
        for id in action_ids {
            let Some(action) = self.actions.get(&id) else {
                continue;
            };
            let Some(template) = action.get("template").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let raycast = match template {
                "emit" => false,
                "raycast_emit" => true,
                _ => continue,
            };
            let number = |key: &str| {
                action
                    .get(key)
                    .and_then(serde_json::Value::as_f64)
                    .map(|value| value as f32)
                    .filter(|value| value.is_finite())
            };
            let force = if raycast {
                number("muzzle_velocity")
            } else {
                number("force")
            };
            let max_range = if raycast {
                number("distance")
            } else {
                number("max_distance")
            };
            let blast_radius = action
                .get("geom")
                .and_then(|geom| geom.get("size"))
                .and_then(serde_json::Value::as_array)
                .and_then(|size| {
                    size.iter()
                        .filter_map(serde_json::Value::as_f64)
                        .map(|value| value as f32)
                        .reduce(f32::max)
                })
                .filter(|value| *value > 0.0);
            let geom_type = action
                .get("geom")
                .and_then(|geom| geom.get("type"))
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok());
            if force.is_none()
                && max_range.is_none()
                && blast_radius.is_none()
                && number("lasting_time").is_none()
            {
                continue;
            }
            output.push(EmitterProfile {
                force: force.filter(|value| *value > 0.0),
                gravity: number("custom_gravity").filter(|value| *value >= 0.0),
                max_range: max_range.filter(|value| *value > 0.0),
                lifetime: number("lasting_time").filter(|value| *value > 0.0),
                blast_radius,
                geom_type,
                max_steering_v: number("max_steering_v").filter(|value| *value > 0.0),
                thrust: number("thrust").filter(|value| *value > 0.0),
                drag: number("drag_coefficient").filter(|value| *value > 0.0),
                mass: number("mass").filter(|value| *value > 0.0),
                sync_prediction: action
                    .get("sync_prediction")
                    .and_then(serde_json::Value::as_u64)
                    == Some(1),
                raycast,
            });
        }
        output
    }

    /// First recovered emitter row of one skill.
    pub fn emitter_profile(&self, skill: &SkillConfig) -> Option<EmitterProfile> {
        self.emitter_profiles(skill).into_iter().next()
    }

    /// Emitter action named by one skill row, including the `emit_<type_id>`
    /// convention used by rows without `start_action` (3204020) and the two
    /// persist-only projectile rows.
    pub(crate) fn emitter_action_id_for<'a>(
        &'a self,
        skill: &'a SkillConfig,
    ) -> Option<&'a str> {
        if let Some(action) = skill.emitter_action_id() {
            return Some(action);
        }
        let name = format!("emit_{}", skill.type_id?);
        self.actions.get_key_value(&name).map(|(key, _)| key.as_str())
    }

    /// First `damage_*` or `overlap_*` action in one emitter row's hit
    /// `action` map. The four recovered projectile rows without an HP number
    /// still name their exact native action: `damage_3204010` and
    /// `overlap_5104010_3` do not use the generated `damage_<type>_0` form.
    pub(crate) fn emitter_hit_action_id(&self, emitter: &str, block_type: u32) -> Option<String> {
        let action = self.actions.get(emitter)?;
        let damage_prefix = format!("damage_{block_type}");
        let mut output = None;
        fn scan(value: &serde_json::Value, output: &mut Option<String>, damage_prefix: &str) {
            match value {
                serde_json::Value::String(name)
                    if output.is_none()
                        && (name.starts_with(damage_prefix) || name.starts_with("overlap_")) =>
                {
                    *output = Some(name.clone());
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        scan(item, output, damage_prefix);
                    }
                }
                serde_json::Value::Object(items) => {
                    for item in items.values() {
                        scan(item, output, damage_prefix);
                    }
                }
                _ => {}
            }
        }
        scan(action.get("action")?, &mut output, &damage_prefix);
        output
    }

    /// First recovered projectile emitter row. Raycast skills stay on the
    /// client's native hit path and must not create a synthetic projectile.
    pub fn attack_emitter(&self, skill: &SkillConfig) -> Option<EmitterProfile> {
        self.emitter_profiles(skill)
            .into_iter()
            .find(|profile| !profile.raycast)
    }

    /// Recovered recoil of one equipped weapon.
    ///
    /// Only the official start-action row is used: `template == "recoil"`,
    /// `target == "_att_id"` and `value > 0`. Rows that name no recoil action
    /// (gatlin, firegun, bomb projector variants without `recoil_*`) stay at an
    /// empty result instead of receiving an invented impulse.
    pub fn recoil(&self, weapon: &EquippedWeapon) -> Option<RecoilImpulse> {
        Self::start_action_ids(&weapon.config)
            .into_iter()
            .find_map(|id| {
                let action = self.actions.get(id)?;
                if action.get("template").and_then(serde_json::Value::as_str) != Some("recoil") {
                    return None;
                }
                if action.get("target").and_then(serde_json::Value::as_str) != Some("_att_id") {
                    return None;
                }
                let value = action.get("value").and_then(serde_json::Value::as_f64)? as f32;
                (value.is_finite() && value > 0.0).then_some(RecoilImpulse { value })
            })
    }

    /// Velocity change of one recoil action, for a server-authoritative tank.
    ///
    /// The recovered row carries a force magnitude (`value`) and the barrel
    /// direction, nothing else. The server therefore applies it as a force of
    /// `value * force_unit` for the single frame that fired, divided by the
    /// tank mass, i.e. the same Newtonian conversion the recovered jet force
    /// rows use. `force_unit` is the private physics scale (10 scene units per
    /// table unit, matching `TANK_LEN_SCALE`).
    pub fn recoil_velocity(
        recoil: RecoilImpulse,
        mass: f32,
        direction: [f32; 3],
        dt: f32,
        force_unit: f32,
    ) -> [f32; 3] {
        if !(mass.is_finite() && mass > 0.0) || !dt.is_finite() || dt <= 0.0 {
            return [0.0; 3];
        }
        let length = direction
            .iter()
            .map(|value| value * value)
            .sum::<f32>()
            .sqrt();
        if !length.is_finite() || length <= 0.0 {
            return [0.0; 3];
        }
        let magnitude = recoil.value * force_unit / mass * dt;
        std::array::from_fn(|axis| -(direction[axis] / length) * magnitude)
    }

    /// Real `info_combat_actions` id for one weapon type: the exact
    /// `damage_<type>` row when it exists, otherwise the first numbered
    /// variant (`damage_<type>_0`). Private-server callers used to synthesise
    /// `damage_<type>`, which resolves in neither the damage table nor the
    /// client's `drop_impulse` lookup for numbered rows.
    pub fn damage_action_id(&self, weapon_type: u32) -> Option<&str> {
        let exact = format!("damage_{weapon_type}");
        if self.actions.contains_key(&exact) {
            return self
                .actions
                .get_key_value(&exact)
                .map(|(key, _)| key.as_str());
        }
        let prefix = format!("damage_{weapon_type}_");
        self.actions
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .min()
            .map(String::as_str)
    }

    /// Whether one reported `damage_*` row is reachable from the equipped
    /// weapon's native start actions and emitter hit list. The tier-3 4042
    /// emitter names its parent `damage_4040`, so the numeric id alone is not
    /// an ownership test.
    pub(crate) fn weapon_owns_damage_action(&self, skill: &SkillConfig, action: &str) -> bool {
        if !action.starts_with("damage_") {
            return false;
        }
        let mut visited = BTreeSet::new();
        let mut stack: Vec<String> = Self::start_action_ids(skill)
            .into_iter()
            .map(str::to_owned)
            .collect();
        if let Some(emitter) = self.emitter_action_id_for(skill) {
            stack.push(emitter.to_owned());
        }
        if let Some(weapon_type) = skill.type_id {
            for prefix in ["raycast_emit_", "fake_raycast_emit_", "emit_"] {
                let name = format!("{prefix}{weapon_type}");
                if self.actions.contains_key(&name) {
                    stack.push(name);
                }
            }
        }
        while let Some(id) = stack.pop() {
            if !visited.insert(id.clone()) {
                continue;
            }
            let Some(row) = self.actions.get(&id) else {
                continue;
            };
            let mut strings = Vec::new();
            Self::collect_action_strings(row, &mut strings);
            if strings.iter().any(|value| value == action) {
                return true;
            }
            for child in strings {
                if self.actions.contains_key(&child) && !visited.contains(&child) {
                    stack.push(child);
                }
            }
        }
        false
    }

    fn collect_action_strings(value: &serde_json::Value, output: &mut Vec<String>) {
        match value {
            serde_json::Value::String(value) => output.push(value.clone()),
            serde_json::Value::Array(values) => {
                for value in values {
                    Self::collect_action_strings(value, output);
                }
            }
            serde_json::Value::Object(values) => {
                for value in values.values() {
                    Self::collect_action_strings(value, output);
                }
            }
            _ => {}
        }
    }

    /// Weapon type named by a native damage action id (`damage_4050` and the
    /// numbered `damage_4050_0` form both resolve to `4050`).
    pub fn damage_weapon_type(action_type: &[u8]) -> Option<u32> {
        std::str::from_utf8(action_type)
            .ok()?
            .strip_prefix("damage_")?
            .split('_')
            .next()?
            .parse()
            .ok()
    }

    /// Native range of one client-reported `damage_*` action when its
    /// recovered action graph proves a straight single-target raycast.
    ///
    /// `None` is not an error: projectile, cone/area, persistent, server-only
    /// and mixed rows keep the existing 1033 settlement path. The returned
    /// range is the smaller of the native ray `distance` and the equipped
    /// skill's `max_distance`, because several rows (4020 35/35, 4040
    /// 1000/500, 4140 1000/250) use the skill column as the real weapon reach.
    pub(crate) fn direct_ray_damage_range(
        &self,
        block_type: u32,
        weapon_type: u32,
        action_type: &[u8],
    ) -> Option<f32> {
        let name = std::str::from_utf8(action_type).ok()?;
        let ray_distances = self.direct_damage.get(name)?;
        let exact = ray_distances
            .get(&weapon_type)
            .or_else(|| ray_distances.get(&block_type))
            .copied();
        let ray_distance = exact
            .unwrap_or_else(|| ray_distances.values().copied().fold(f32::INFINITY, f32::min));
        if !ray_distance.is_finite() {
            return None;
        }
        let skill_range = self
            .skills
            .get(&weapon_type)
            .or_else(|| self.skills.get(&block_type))
            .and_then(|skill| skill.max_distance)
            .filter(|value| value.is_finite() && *value > 0.0);
        let range = skill_range.map_or(ray_distance, |value| value.min(ray_distance));
        (range.is_finite() && range > 0.0).then_some(range)
    }

    /// `info_combat_actions.drop_impulse` of one weapon's damage row: the
    /// debris impulse the native client applies to a block that leaves a tank.
    pub fn drop_impulse(&self, weapon_type: u32) -> Option<f32> {
        let action = self.actions.get(self.damage_action_id(weapon_type)?)?;
        let value = action
            .get("drop_impulse")
            .and_then(serde_json::Value::as_f64)? as f32;
        (value.is_finite() && value > 0.0).then_some(value)
    }

    /// `destroy_actions` of the recovered emitter row named by
    /// `info_skill.start_action`. These are client-only presentation actions
    /// (`overlap_*`); the private server forwards them so observers play the
    /// same debris frame the original emitter does.
    pub fn emitter_destroy_actions(&self, weapon_type: u32) -> Vec<String> {
        let Some(skill) = self.skills.get(&weapon_type) else {
            return Vec::new();
        };
        let mut output = Vec::new();
        for id in Self::start_action_ids(skill) {
            let Some(action) = self.actions.get(id) else {
                continue;
            };
            if action.get("template").and_then(serde_json::Value::as_str) != Some("emit") {
                continue;
            }
            let Some(list) = action
                .get("destroy_actions")
                .and_then(serde_json::Value::as_array)
            else {
                continue;
            };
            for name in list.iter().filter_map(serde_json::Value::as_str) {
                // Presentation-only actions. A gameplay action id here would
                // change damage state on every client, so it is skipped.
                if name.starts_with("overlap_") && !output.iter().any(|seen| seen == name) {
                    output.push(name.to_owned());
                }
            }
        }
        output
    }

    /// Game1038 bodies for the official drop presentation of one destroyed
    /// block. The record keeps the native field order used by the existing
    /// `c_combat_action` forwarding: action id, attacker tank, emitter block,
    /// target tank, session and the two MsgPack envelopes.
    pub fn drop_effect_records(
        &self,
        attacker: u64,
        target_tank: u64,
        block_guid: u64,
        weapon_type: u32,
    ) -> Vec<Vec<u8>> {
        self.emitter_destroy_actions(weapon_type)
            .into_iter()
            .filter_map(|action| {
                let record = ActionRecord {
                    action_type: action.into_bytes(),
                    attacker,
                    block_guid,
                    emit_guid: 0,
                    target: target_tank,
                    session: 0,
                    // MsgPack empty map: the native action rows for the drop
                    // presentation carry no extra arguments or data.
                    extra_args: vec![0x80],
                    data: vec![0x80],
                };
                crate::arena_messages::combat_action(&record).ok()
            })
            .collect()
    }

    /// Owner-facing Game1038 for a hand-gun's recovered `persist_*` start
    /// action. The hand-gun rows have no emit body, so this frame gives the
    /// skill action an observable server acknowledgement without inventing a
    /// projectile or damage event.
    pub fn hand_gun_start_records(
        &self,
        attacker: u64,
        block_guid: u64,
        skill: &SkillConfig,
    ) -> Vec<Vec<u8>> {
        if skill.weapon_component.as_deref() != Some("weapon_hand_gun") {
            return Vec::new();
        }
        Self::start_action_ids(skill)
            .into_iter()
            .filter_map(|action_type| {
                let action = self.actions.get(action_type)?;
                if action.get("template").and_then(serde_json::Value::as_str)
                    != Some("persist")
                {
                    return None;
                }
                crate::arena_messages::combat_action(&ActionRecord {
                    action_type: action_type.as_bytes().to_vec(),
                    attacker,
                    block_guid,
                    emit_guid: 0,
                    target: 0,
                    session: 0,
                    extra_args: vec![0x80],
                    data: vec![0x80],
                })
                .ok()
            })
            .collect()
    }

    /// Recovered blast envelope of one weapon row: `explode_range` when the
    /// row carries it, otherwise the emit action's own collider size.
    pub(crate) fn blast_radius(&self, skill: &SkillConfig) -> Option<f32> {
        if let Some(value) = &skill.explode_range {
            let numeric = value.as_f64().or_else(|| {
                value
                    .as_object()?
                    .values()
                    .filter_map(serde_json::Value::as_f64)
                    .reduce(f64::max)
            });
            if let Some(radius) = numeric.filter(|radius| *radius > 0.0) {
                return Some(radius as f32);
            }
        }
        let action_ids: Vec<&str> = match &skill.start_action {
            serde_json::Value::Array(items) => {
                items.iter().filter_map(serde_json::Value::as_str).collect()
            }
            serde_json::Value::Object(items) => items
                .values()
                .filter_map(serde_json::Value::as_str)
                .collect(),
            serde_json::Value::String(action) => vec![action.as_str()],
            _ => Vec::new(),
        };
        for action_id in action_ids {
            let Some(action) = self.actions.get(action_id) else {
                continue;
            };
            if action.get("template").and_then(serde_json::Value::as_str) != Some("emit") {
                continue;
            }
            let Some(size) = action
                .get("geom")
                .and_then(|geom| geom.get("size"))
                .and_then(serde_json::Value::as_array)
            else {
                continue;
            };
            let radius = size
                .iter()
                .filter_map(serde_json::Value::as_f64)
                .reduce(f64::max)
                .unwrap_or(0.0);
            if radius > 0.0 {
                return Some(radius as f32);
            }
        }
        None
    }


}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CombatError;

impl std::fmt::Display for CombatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("malformed native combat request")
    }
}

impl std::error::Error for CombatError {}

#[derive(Clone, Debug, PartialEq)]
pub struct ForceWindow {
    pub block_guid: u64,
    pub force_id: u32,
    pub direction: [f32; 3],
    pub position: [f32; 3],
    pub decrease_rate: i32,
    pub frame_begin: u32,
    pub frame_end: u32,
    pub is_local: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarrelSnapshot {
    pub selected: i8,
    pub positions: Vec<[f32; 3]>,
    pub directions: Vec<[f32; 3]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActionRecord {
    pub action_type: Vec<u8>,
    pub attacker: u64,
    pub block_guid: u64,
    pub emit_guid: u64,
    pub target: u64,
    pub session: u32,
    pub extra_args: Vec<u8>,
    pub data: Vec<u8>,
}

/// Private-server HP baseline recovered from the official module listing; not a
/// live measurement. Some weapon rows without explicit damage use this value.
pub const DAMAGE_4020: u16 = 40;

pub(crate) fn reported_shot_damage(block_type: u32, configured: Option<u16>) -> Option<u16> {
    configured
        .or_else(|| {
            (block_type == 4071)
                .then(|| crate::arena::volley::mortar::compatibility_damage(4071))
                .flatten()
        })
        .or_else(|| {
            (!crate::arena::volley::tracker::is_tracker_block(block_type))
                .then_some(DAMAGE_4020)
        })
}

/// Private-server grenade HP calibration; the recovered action contains no damage value.
pub const BOT_GRENADE_DAMAGE: u16 = 40;

/// Minimum fuel delta worth a Game365 frame. Keeps the 30 Hz room tick from
/// spamming the owner while still showing drain and refill on the HUD.
const FUEL_SYNC_STEP: f32 = 0.5;

/// One applied HP hit on a single tank block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockHit {
    /// Native grid-position key, i.e. the `block_hash` field on the wire.
    pub block_hash: u32,
    pub before_hp: u16,
    pub after_hp: u16,
}

/// Recovered `share_const` wire values, sourced from the same module the
/// native client uses for Game302. The old 6/7/8 values were constant-table
/// indexes, not protocol values.
pub use crate::combat_hp_status::{
    DYING_HP_RATIO, HP_STATUS_DYING, HP_STATUS_FULL, HP_STATUS_NOT_FULL,
};

/// Recovered `xgame/basis/block_combat.py` `hp` setter:
/// `HP_STATUS_FULL` at full HP, `HP_STATUS_DYING` below
/// `max_hp * info_config.DYING_HP_RATIO`, otherwise `HP_STATUS_NOT_FULL`.
pub fn hp_status(hp: u16, max_hp: u16) -> u8 {
    crate::combat_hp_status::HpStatus::from_hp(hp, max_hp)
        .map(crate::combat_hp_status::HpStatus::wire)
        .unwrap_or(HP_STATUS_NOT_FULL)
}

impl BlockHit {
    /// This hit took the block from a live HP to zero.
    pub fn is_destroyed(&self) -> bool {
        self.before_hp > 0 && self.after_hp == 0
    }
}

/// Subtracts one hull hit from the block addressed by its native grid
/// position. Shield blocks are rejected at this primitive so no caller can
/// bypass their pool/energy routing and lower block HP.
pub fn apply_hit(
    blocks: &mut BTreeMap<u32, BlockHealth>,
    block_hash: u32,
    damage: u16,
) -> Option<BlockHit> {
    if block_hash & !BLOCK_POSITION_MASK != 0 {
        return None;
    }
    let block = blocks.get_mut(&block_hash)?;
    if block.hp == 0
        || is_shield_block(block.block_type)
        || is_ult_shield_block(block.block_type)
    {
        return None;
    }
    let before_hp = block.hp;
    block.hp = before_hp.saturating_sub(damage);
    Some(BlockHit {
        block_hash,
        before_hp,
        after_hp: block.hp,
    })
}

/// `extra_args.tgt_block_hash` names the block a native raycast damage action
/// hit.
pub fn target_block_hash(extra_args: &[u8]) -> Result<Option<u32>, CombatError> {
    let extra = unpack_message(extra_args)?;
    Ok(extra
        .as_map()
        .and_then(|entries| {
            entries
                .iter()
                .find(|(key, _)| key.as_str() == Some("tgt_block_hash"))
        })
        .and_then(|(_, value)| value.as_u64())
        .and_then(|value| u32::try_from(value).ok())
        .filter(|raw| raw & !BLOCK_POSITION_MASK == 0))
}

fn consider_ray_block(
    best: &mut Option<(f32, u64, u32)>,
    guid: u64,
    snapshot: crate::client_gameplay::ClientSnapshot,
    health: &BTreeMap<u32, BlockHealth>,
    origin: [f32; 3],
    direction: [f32; 3],
    reach: f32,
    radius_sq: f32,
) {
    for (block_hash, block) in health {
        if block.hp == 0 {
            continue;
        }
        let center = crate::arena::volley::block_world_position(snapshot, *block_hash);
        let offset: [f32; 3] = std::array::from_fn(|axis| center[axis] - origin[axis]);
        let projection = (0..3)
            .map(|axis| offset[axis] * direction[axis])
            .sum::<f32>();
        if !projection.is_finite() || projection < 0.0 || projection > reach {
            continue;
        }
        let closest = direction.map(|value| value * projection);
        let distance_sq = (0..3)
            .map(|axis| (offset[axis] - closest[axis]).powi(2))
            .sum::<f32>();
        if !distance_sq.is_finite() || distance_sq > radius_sq {
            continue;
        }
        if best.is_none_or(|(distance, _, _)| projection < distance) {
            *best = Some((projection, guid, *block_hash));
        }
    }
}

/// First live tank block whose centre lies inside one half-cell of a straight
/// ray. Unlike the enemy-only hitscan helper, every other tank blocks here:
/// a teammate's hull still stops a client ray. The shooter's own blocks are
/// excluded because the native ray originates at their muzzle.
fn first_tank_block_on_ray(
    room: &crate::arena::ArenaRoom,
    attacker: u64,
    origin: [f32; 3],
    direction: [f32; 3],
    reach: f32,
) -> Option<(u64, u32)> {
    let radius_sq = (crate::arena::volley::BLOCK_SIZE * 0.5).powi(2);
    let mut best = None;
    for member in room.members.values() {
        let guid = member.player.id.get() as u64;
        if guid == attacker || !member.entered || member.dismantled {
            continue;
        }
        if room.combat_alive.get(&guid) == Some(&false)
            || room
                .infinite
                .as_ref()
                .and_then(|rules| rules.competitor(guid))
                .is_some_and(|entry| !entry.alive)
        {
            continue;
        }
        consider_ray_block(
            &mut best,
            guid,
            member.snapshot,
            &member.health,
            origin,
            direction,
            reach,
            radius_sq,
        );
    }
    for guid in room.bots.guids() {
        if guid == attacker {
            continue;
        }
        let Some(actor) = room.bots.actor(guid) else {
            continue;
        };
        let Some(health) = room.bots.health(guid) else {
            continue;
        };
        if !actor.is_alive()
            || room.combat_alive.get(&guid) == Some(&false)
            || room
                .infinite
                .as_ref()
                .and_then(|rules| rules.competitor(guid))
                .is_some_and(|entry| !entry.alive)
        {
            continue;
        }
        consider_ray_block(
            &mut best,
            guid,
            actor.snapshot(),
            health,
            origin,
            direction,
            reach,
            radius_sq,
        );
    }
    best.map(|(_, guid, block_hash)| (guid, block_hash))
}

/// Validate the target of a proven straight-ray `damage_*` report.
///
/// The client still owns the native raycast, so the server only checks the
/// reported block against the same facts the original ray used: the weapon
/// range, the scene surface, and the first tank body on the segment. The
/// half-cell tolerance matches the existing shield preflight, letting the ray
/// enter the target block's volume without allowing a farther block through.
pub(crate) fn direct_ray_hit_allowed(
    room: &crate::arena::ArenaRoom,
    attacker: u64,
    origin: [f32; 3],
    target: u64,
    block_hash: u32,
    max_distance: f32,
) -> bool {
    let Some(center) = room.target_block_center(target, block_hash) else {
        return false;
    };
    if !origin
        .iter()
        .chain(center.iter())
        .all(|value| value.is_finite())
        || !max_distance.is_finite()
        || max_distance <= 0.0
    {
        return false;
    }
    let delta: [f32; 3] = std::array::from_fn(|axis| center[axis] - origin[axis]);
    let distance = delta.iter().map(|value| value * value).sum::<f32>().sqrt();
    if !distance.is_finite() {
        return false;
    }
    if distance > max_distance + crate::arena::volley::BLOCK_SIZE {
        return false;
    }
    if distance < 1e-4 {
        return true;
    }
    let direction = delta.map(|value| value / distance);
    if let Some(geometry) = room.geometry.as_deref()
        && let crate::arena_geometry::RaySample::Hit { distance: wall, .. } =
            geometry.raycast(origin, direction, distance)
        && wall.is_finite()
        && wall + crate::arena::volley::BLOCK_SIZE < distance
    {
        return false;
    }
    // `projection > reach` drops a centre that lands a few ULP past an exact
    // max-range ray. The half-cell tolerance that already validates the
    // reported block also applies to the first-block scan.
    first_tank_block_on_ray(
        room,
        attacker,
        origin,
        direction,
        distance + crate::arena::volley::BLOCK_SIZE,
    )
    .is_some_and(|first| first == (target, block_hash))
}

/// Geometry gate for one Game1033 `damage_*` report.
///
/// Only actions whose recovered native graph proves a straight single-target
/// raycast are checked. Every projectile, overlap/cone/area, persistent,
/// server-only or mixed row returns `true` and keeps its existing settlement
/// path.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reported_damage_hit_allowed(
    room: &crate::arena::ArenaRoom,
    attacker: u64,
    origin: [f32; 3],
    target: u64,
    block_hash: u32,
    block_type: u32,
    weapon_type: u32,
    action_type: &[u8],
    catalog: &CombatCatalog,
) -> bool {
    let Some(max_distance) =
        catalog.direct_ray_damage_range(block_type, weapon_type, action_type)
    else {
        return true;
    };
    direct_ray_hit_allowed(room, attacker, origin, target, block_hash, max_distance)
}

/// Muzzle origin for one Game1033 report. The selected `3040` barrel is the
/// native ray origin; a room robot falls back to its authoritative tank
/// position, and a member without a barrel snapshot uses the caller's
/// `attacker_pos`.
pub(crate) fn reported_hit_origin(
    room: &crate::arena::ArenaRoom,
    attacker: u64,
    block_guid: u64,
    fallback: [f32; 3],
) -> [f32; 3] {
    room.members
        .values()
        .find(|member| member.player.id.get() as u64 == attacker)
        .and_then(|member| {
            member.barrels.get(&block_guid).and_then(|barrel| {
                let selected = usize::try_from(barrel.selected).unwrap_or(usize::MAX);
                barrel
                    .positions
                    .get(selected)
                    .or_else(|| barrel.positions.first())
            })
        })
        .copied()
        .or_else(|| room.bots.actor(attacker).map(|actor| actor.snapshot().pos))
        .unwrap_or(fallback)
}

/// Game3020 `s_bullet_hit_target`: the native client reports the block a
/// projectile hit. The original server owns absolute HP, so this is the
/// projectile weapon's damage settlement input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BulletHit {
    pub weapon_block_type: u32,
    pub weapon_hash: u32,
    pub tank_guid: u64,
    pub block_hash: u32,
    pub hit_position: [f32; 3],
    pub hit_normal: [f32; 3],
    pub bullet_guid: u64,
}

pub fn decode_bullet_hit(payload: &[u8]) -> Result<BulletHit, CombatError> {
    fn take<'a>(rest: &mut &'a [u8], bytes: usize) -> Result<&'a [u8], CombatError> {
        if rest.len() < bytes {
            return Err(CombatError);
        }
        let (head, tail) = rest.split_at(bytes);
        *rest = tail;
        Ok(head)
    }
    let mut rest = payload;
    let weapon_block_type = fields::read_u32(take(&mut rest, 4)?).ok_or(CombatError)?.0;
    let weapon_hash = fields::read_u32(take(&mut rest, 4)?).ok_or(CombatError)?.0;
    let (_, emitter_len) = fields::read_string(rest).ok_or(CombatError)?;
    take(&mut rest, emitter_len)?;
    let tank_guid = fields::read_u64(take(&mut rest, 8)?).ok_or(CombatError)?.0;
    let block_hash = fields::read_u32(take(&mut rest, 4)?).ok_or(CombatError)?.0;
    let hit_position = [
        fields::read_f32(take(&mut rest, 4)?).ok_or(CombatError)?.0,
        fields::read_f32(take(&mut rest, 4)?).ok_or(CombatError)?.0,
        fields::read_f32(take(&mut rest, 4)?).ok_or(CombatError)?.0,
    ];
    let hit_normal = [
        fields::read_f32(take(&mut rest, 4)?).ok_or(CombatError)?.0,
        fields::read_f32(take(&mut rest, 4)?).ok_or(CombatError)?.0,
        fields::read_f32(take(&mut rest, 4)?).ok_or(CombatError)?.0,
    ];
    let bullet_guid = fields::read_u64(take(&mut rest, 8)?).ok_or(CombatError)?.0;
    if !rest.is_empty() {
        return Err(CombatError);
    }
    Ok(BulletHit {
        weapon_block_type,
        weapon_hash,
        tank_guid,
        block_hash,
        hit_position,
        hit_normal,
        bullet_guid,
    })
}

/// Game3023 `s_bullet_hit_shield`: the firing client reports which tank block
/// its projectile reached. The body carries no bullet id, so the block GUID is
/// the settlement address the original server can trust.
#[derive(Clone, Debug, PartialEq)]
pub struct ShieldHit {
    pub emitter_type: Vec<u8>,
    pub weapon_block_type: u32,
    pub weapon_hash: u32,
    pub tank_guid: u64,
    pub block_guid: u64,
    pub hit_pos: [f32; 3],
    pub hit_normal: [f32; 3],
}

pub fn decode_shield_hit(payload: &[u8]) -> Result<ShieldHit, CombatError> {
    let mut input = Reader(payload);
    let hit = ShieldHit {
        emitter_type: input.take(fields::read_string)?,
        weapon_block_type: input.take(fields::read_u32)?,
        weapon_hash: input.take(fields::read_u32)?,
        tank_guid: input.take(fields::read_u64)?,
        block_guid: input.take(fields::read_u64)?,
        hit_pos: input.vector()?,
        hit_normal: input.vector()?,
    };
    if !input.0.is_empty() {
        return Err(CombatError);
    }
    Ok(hit)
}

/// Game3030 `s_missile_fire`: the launcher's own spawn report. The body has no
/// bullet id; that id first appears in the Game3031 stream.
#[derive(Clone, Debug, PartialEq)]
pub struct MissileFire {
    pub weapon_type: u32,
    pub action_type: Vec<u8>,
    pub weapon_id: u64,
    pub absolute_pos: [f32; 3],
    pub rot: [f32; 4],
    pub action_obj_str: Vec<u8>,
}

pub fn decode_missile_fire(payload: &[u8]) -> Result<MissileFire, CombatError> {
    let mut input = Reader(payload);
    let fire = MissileFire {
        weapon_type: input.take(fields::read_u32)?,
        action_type: input.take(fields::read_string)?,
        weapon_id: input.take(fields::read_u64)?,
        absolute_pos: input.vector()?,
        rot: input.rotation()?,
        action_obj_str: input.take(fields::read_bytes)?,
    };
    if !input.0.is_empty() {
        return Err(CombatError);
    }
    Ok(fire)
}

/// Game3031 `s_missile_move`: the client's authoritative flight sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MissileMove {
    pub bullet_id: u64,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
}

pub fn decode_missile_move(payload: &[u8]) -> Result<MissileMove, CombatError> {
    let mut input = Reader(payload);
    let mv = MissileMove {
        bullet_id: input.take(fields::read_u64)?,
        pos: input.vector()?,
        rot: input.rotation()?,
    };
    if !input.0.is_empty() {
        return Err(CombatError);
    }
    Ok(mv)
}

/// Game3032 `s_missile_explode` carries only the bullet id: the blast point is
/// the last Game3031 sample of that bullet, and nothing else is on the wire.
pub fn decode_missile_explode(payload: &[u8]) -> Result<u64, CombatError> {
    let mut input = Reader(payload);
    let bullet_id = input.take(fields::read_u64)?;
    if !input.0.is_empty() {
        return Err(CombatError);
    }
    Ok(bullet_id)
}

#[derive(Clone, Debug, PartialEq)]
pub enum CombatRequest {
    SyncBarrel {
        block_guid: u64,
        snapshot: BarrelSnapshot,
    },
    Skill {
        tank_guid: u64,
        block_guid: u64,
        extra_kwargs: serde_json::Value,
    },
    LaunchJet {
        block_guid: u64,
    },
    Cancel {
        block_guid: u64,
    },
    WeaponState {
        block_guid: u64,
        state: u8,
    },
    Laser {
        block_guid: u64,
        state: u8,
    },
    Force(ForceWindow),
    ForceEnd {
        block_guid: u64,
        force_id: u32,
        frame_end: u32,
        is_local: u8,
    },
    ForceReply {
        force_id: u32,
        frame_cnt: u32,
        is_begin: u8,
    },
    Actions(Vec<ActionRecord>),
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<T>(
        &mut self,
        read: impl FnOnce(&[u8]) -> Option<(T, usize)>,
    ) -> Result<T, CombatError> {
        let (value, used) = read(self.0).ok_or(CombatError)?;
        self.0 = &self.0[used..];
        Ok(value)
    }
    fn vector(&mut self) -> Result<[f32; 3], CombatError> {
        let value = [
            self.take(fields::read_f32)?,
            self.take(fields::read_f32)?,
            self.take(fields::read_f32)?,
        ];
        value
            .iter()
            .all(|value| value.is_finite())
            .then_some(value)
            .ok_or(CombatError)
    }
    fn flag(&mut self) -> Result<u8, CombatError> {
        let value = self.take(fields::read_u8)?;
        (value <= 1).then_some(value).ok_or(CombatError)
    }
    fn rotation(&mut self) -> Result<[f32; 4], CombatError> {
        let value = [
            self.take(fields::read_f32)?,
            self.take(fields::read_f32)?,
            self.take(fields::read_f32)?,
            self.take(fields::read_f32)?,
        ];
        value
            .iter()
            .all(|value| value.is_finite())
            .then_some(value)
            .ok_or(CombatError)
    }
    fn vectors(&mut self) -> Result<Vec<[f32; 3]>, CombatError> {
        let count = self.take(fields::decode_uleb32)?;
        let mut values = Vec::new();
        for _ in 0..count {
            values.push(self.vector()?);
        }
        Ok(values)
    }
    fn array<T>(
        &mut self,
        read: impl Fn(&[u8]) -> Option<(T, usize)>,
    ) -> Result<Vec<T>, CombatError> {
        let count = self.take(fields::decode_uleb32)?;
        let mut values = Vec::new();
        for _ in 0..count {
            values.push(self.take(&read)?);
        }
        Ok(values)
    }
}

pub fn decode_request(id: u16, payload: &[u8]) -> Result<CombatRequest, CombatError> {
    let mut input = Reader(payload);
    let request = match id {
        3040 => {
            let block_guid = input.take(fields::read_u64)?;
            let selected = input.take(fields::read_i8)?;
            let positions = input.vectors()?;
            let directions = input.vectors()?;
            if positions.len() != directions.len() {
                return Err(CombatError);
            }
            CombatRequest::SyncBarrel {
                block_guid,
                snapshot: BarrelSnapshot {
                    selected,
                    positions,
                    directions,
                },
            }
        }
        3041 => {
            let tank_guid = input.take(fields::read_u64)?;
            let block_guid = input.take(fields::read_u64)?;
            let kwargs = input.take(fields::read_string)?;
            let extra_kwargs: serde_json::Value =
                serde_json::from_slice(&kwargs).map_err(|_| CombatError)?;
            if !extra_kwargs.is_object() {
                return Err(CombatError);
            }
            CombatRequest::Skill {
                tank_guid,
                block_guid,
                extra_kwargs,
            }
        }
        3034 => CombatRequest::LaunchJet {
            block_guid: input.take(fields::read_u64)?,
        },
        1036 => CombatRequest::Cancel {
            block_guid: input.take(fields::read_u64)?,
        },
        1035 => CombatRequest::WeaponState {
            block_guid: input.take(fields::read_u64)?,
            state: input.take(fields::read_u8)?,
        },
        3024 => CombatRequest::Laser {
            block_guid: input.take(fields::read_u64)?,
            state: input.flag()?,
        },
        1026 => CombatRequest::Force(ForceWindow {
            block_guid: input.take(fields::read_u64)?,
            force_id: input.take(fields::read_u32)?,
            direction: input.vector()?,
            position: input.vector()?,
            decrease_rate: input.take(fields::read_i32)?,
            frame_begin: input.take(fields::read_u32)?,
            frame_end: input.take(fields::read_u32)?,
            is_local: input.flag()?,
        }),
        1027 => CombatRequest::ForceEnd {
            block_guid: input.take(fields::read_u64)?,
            force_id: input.take(fields::read_u32)?,
            frame_end: input.take(fields::read_u32)?,
            is_local: input.flag()?,
        },
        1039 => CombatRequest::ForceReply {
            force_id: input.take(fields::read_u32)?,
            frame_cnt: input.take(fields::read_u32)?,
            is_begin: input.flag()?,
        },
        1033 => {
            let names = input.array(fields::read_string)?;
            let attackers = input.array(fields::read_u64)?;
            let blocks = input.array(fields::read_u64)?;
            let emitters = input.array(fields::read_u64)?;
            let targets = input.array(fields::read_u64)?;
            let sessions = input.array(fields::read_u32)?;
            let extras = input.array(fields::read_bytes)?;
            let data = input.array(fields::read_bytes)?;
            if [
                attackers.len(),
                blocks.len(),
                emitters.len(),
                targets.len(),
                sessions.len(),
                extras.len(),
                data.len(),
            ]
            .iter()
            .any(|count| *count != names.len())
            {
                return Err(CombatError);
            }
            let mut records = Vec::new();
            for (
                (
                    (((((action_type, attacker), block_guid), emit_guid), target), session),
                    extra_args,
                ),
                data,
            ) in names
                .into_iter()
                .zip(attackers)
                .zip(blocks)
                .zip(emitters)
                .zip(targets)
                .zip(sessions)
                .zip(extras)
                .zip(data)
            {
                unpack_message(&extra_args)?;
                unpack_message(&data)?;
                records.push(ActionRecord {
                    action_type,
                    attacker,
                    block_guid,
                    emit_guid,
                    target,
                    session,
                    extra_args,
                    data,
                });
            }
            CombatRequest::Actions(records)
        }
        _ => return Err(CombatError),
    };
    if !input.0.is_empty() {
        return Err(CombatError);
    }
    Ok(request)
}

pub fn unpack_message(input: &[u8]) -> Result<rmpv::Value, CombatError> {
    let mut cursor = Cursor::new(input);
    let value = rmpv::decode::read_value(&mut cursor).map_err(|_| CombatError)?;
    if cursor.position() as usize != input.len() {
        return Err(CombatError);
    }
    Ok(value)
}

#[derive(Clone, Debug)]
pub struct JetFuel {
    pub amount: f32,
    pub consuming: bool,
}

impl JetFuel {
    pub fn new(config: &HerculesJetConfig) -> Self {
        Self {
            amount: config.fuel_amount,
            consuming: false,
        }
    }
    pub fn advance(&mut self, seconds: f32, config: &HerculesJetConfig, consume_ratio: f32) {
        self.advance_rates(
            seconds,
            FuelRates {
                amount: config.fuel_amount,
                recover: config.fuel_recover_speed,
                consume: config.fuel_consume_speed,
                threshold: config.fuel_threshold,
            },
            consume_ratio,
        );
    }
    fn advance_rates(&mut self, seconds: f32, rates: FuelRates, consume_ratio: f32) {
        let delta = if self.consuming {
            -rates.consume * consume_ratio
        } else {
            rates.recover
        };
        self.amount = (self.amount + seconds * delta).clamp(0.0, rates.amount);
        if self.amount == 0.0 {
            self.consuming = false;
        }
    }
}

#[derive(Clone)]
pub struct SkillState {
    fuel: Option<JetFuel>,
    pub(crate) gatling: Option<crate::identity::identity_gatling::HeldGatling>,
    ammunition: Option<AmmunitionState>,
    missile_permit: Option<missile_action::MissilePermit>,
    config: SkillConfig,
    /// One block (for example a levitator whose jump button drives several
    /// legs) can own more than one live force window at a time, so every
    /// issued id is tracked instead of a single slot.
    active_force_ids: std::collections::BTreeSet<u32>,
    last_update: Instant,
    last_ammo: Instant,
    ready_at: Instant,
    emp_phase: Option<emp::Phase>,
    timed_skill_finish_at: Option<Instant>,
    /// `weapon_shield` toggles on each successful 3041. Observers receive the
    /// authoritative Game303 state; the owner's client has already toggled
    /// locally, so the same frame keeps every view consistent.
    shield_enabled: bool,
    /// `skill_shield_ult` energy ledger (`MAX_ULT_SKILL_ENERGY` units).
    /// Ordinary 7020-family shields keep `shield_enabled` only.
    shield: Option<crate::combat_shield::UltimateShieldLedger>,
}

#[derive(Clone)]
struct AmmunitionState {
    amount: f32,
    config: AmmunitionConfig,
}

#[derive(Default)]
pub struct CombatOutput {
    pub owner: Vec<Vec<u8>>,
    pub observers: Vec<Vec<u8>>,
    pub victim_frames: Vec<crate::arena_infinite::ArenaFrame>,
    /// HP settlements that still need the identity layer's central death,
    /// revival and activity flow. Normal presentation frames remain in
    /// `owner`/`observers`.
    pub hits: Vec<CombatHit>,
}

impl CombatOutput {
    fn apply_tether_frames(
        &mut self,
        owner: crate::arena::MemberId,
        frames: crate::arena_tether::TetherFrames,
    ) {
        for issue in frames.issues {
            eprintln!("tether request ended: {issue:?}");
        }
        // A local stop must arrive before the emitter deletion. Other
        // players see the emitter only, never receive the owner's force.
        self.owner.extend(
            frames.targeted.into_iter().filter_map(|frame| {
                (frame.owner == owner).then_some(frame.body)
            }),
        );
        self.owner.extend(frames.broadcast.iter().cloned());
        self.observers.extend(frames.broadcast);
    }
}

pub struct CombatHit {
    pub outcome: crate::arena::HitOutcome,
    pub attacker: u64,
    pub weapon_type: u32,
}

/// Immutable ownership facts for messages already queued when a human leaves.
/// These facts expire at the lobby scene ACK and never authorize a new action.
#[derive(Default)]
pub struct RetiredCombat {
    blocks: std::collections::BTreeSet<u64>,
    forces: BTreeMap<u32, u64>,
}

impl RetiredCombat {
    pub fn from_member(room: &crate::arena::ArenaRoom, ticket: crate::arena::MemberId) -> Self {
        Self {
            blocks: room.members[&ticket]
                .plan
                .plan
                .iter()
                .map(|block| block.id)
                .collect(),
            forces: room
                .forces
                .iter()
                .filter(|(_, force)| force.owner == ticket)
                .map(|(id, force)| (*id, force.block_guid))
                .collect(),
        }
    }

    pub fn accept(&self, request: CombatRequest) -> Result<CombatOutput, CombatError> {
        let force_telemetry = matches!(
            &request,
            CombatRequest::Force(_)
                | CombatRequest::ForceEnd { .. }
                | CombatRequest::ForceReply { .. }
        );
        let valid = match request {
            CombatRequest::Cancel { block_guid } => self.blocks.contains(&block_guid),
            CombatRequest::SyncBarrel { block_guid, .. } => self.blocks.contains(&block_guid),
            CombatRequest::Force(window) => {
                self.forces.get(&window.force_id) == Some(&window.block_guid)
                    && window.frame_begin <= window.frame_end
            }
            CombatRequest::ForceEnd {
                block_guid,
                force_id,
                ..
            } => self.forces.get(&force_id) == Some(&block_guid),
            CombatRequest::ForceReply { force_id, .. } => self.forces.contains_key(&force_id),
            _ => false,
        };
        if valid || force_telemetry {
            Ok(CombatOutput::default())
        } else {
            Err(CombatError)
        }
    }
}

pub(crate) fn block_message(id: u16, block: u64) -> Vec<u8> {
    let mut output = crate::wire::encode_message_id(id).expect("constant original message ID");
    output.extend(fields::encode_u64(block));
    output
}

/// One native button is the cadence group; an unbound block keeps the
/// weapon/component fallback so it never shares with another HUD button.
#[derive(Clone, Debug, PartialEq, Eq)]
enum CadenceGroup {
    Button(u8),
    Fallback {
        weapon_type_id: u32,
        component: Option<String>,
    },
}

fn cadence_group(
    plan: &BlueprintData,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
) -> CadenceGroup {
    let position = <[i16; 3]>::try_from(block.position.as_slice())
        .ok()
        .map(|position| position.map(f32::from));
    if let Some(position) = position
        && let Some(button) = plan.skill_plan.iter().find(|button| {
            button
                .block_positions
                .iter()
                .any(|candidate| *candidate == position)
        })
    {
        return CadenceGroup::Button(button.index);
    }
    CadenceGroup::Fallback {
        weapon_type_id: weapon.weapon_type_id,
        component: weapon.config.component().map(str::to_owned),
    }
}

/// Resolve the final skill plan's button membership for one 3041 block. The
/// tank/player identity is the containing `ArenaMember`, so the stored key is
/// the button index and this helper only scans that member's plan.
fn cadence_group_blocks(
    plan: &BlueprintData,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    catalog: &CombatCatalog,
) -> Vec<u64> {
    let group = cadence_group(plan, block, weapon);
    let garage = crate::blueprints::garage_mode(plan.id);
    plan.plan
        .iter()
        .filter(|candidate| {
            if candidate.id == block.id {
                return true;
            }
            let Some(candidate_weapon) =
                catalog.weapon(garage, candidate, EquipmentControl::Player)
            else {
                return false;
            };
            cadence_group(plan, candidate, &candidate_weapon) == group
        })
        .map(|candidate| candidate.id)
        .collect()
}

pub use crate::arena::volley::player_authoritative_projectile;
use crate::arena::volley::player_emitter_for_member;

fn is_player_sniper_hitscan(block_type: u32) -> bool {
    matches!(
        block_type,
        4050 | 4051 | 4052 | 4004052 | 1004050 | 1004051 | 1004052
    )
}

fn recovered_sniper_damage(
    catalog: &CombatCatalog,
    block_type: u32,
    weapon_type: u32,
) -> Option<u16> {
    catalog
        .weapon_damage(weapon_type)
        .or_else(|| match block_type {
            // These two AI-facing skill ids name the same recovered 4050
            // family. 1004052 already maps its native raycast action to 4050.
            1004050 | 1004052 => catalog.weapon_damage(4050),
            _ => None,
        })
        .map(|damage| damage.damage_vs_module)
}

fn recovered_sniper_action(
    catalog: &CombatCatalog,
    block_type: u32,
    weapon_type: u32,
) -> Option<String> {
    catalog
        .damage_action_id(weapon_type)
        .or_else(|| {
            (block_type == 1004052)
                .then(|| catalog.damage_action_id(4050))
                .flatten()
        })
        .map(str::to_owned)
}

pub(crate) fn room_settles_player_projectile_damage(block_type: u32) -> bool {
    crate::arena::volley::tracker::is_tracker_block(block_type)
        || is_player_sniper_hitscan(block_type)
        || player_authoritative_projectile(block_type)
        || missile_action::is_player_guided(block_type)
}

/// World position of the installed melee block under the owner's current pose.
fn melee_block_center(
    snapshot: crate::client_gameplay::ClientSnapshot,
    block: &BlueprintBlock,
) -> Option<[f32; 3]> {
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    Some(crate::arena::volley::block_world_position(
        snapshot,
        grid_position_key(grid),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MeleeTarget {
    Member(crate::arena::MemberId),
    Bot(u64),
}

/// Nearest live enemy block within melee reach and unobstructed by the scene.
/// Humans and room-owned robots use the same contact test.
fn melee_target(
    room: &crate::arena::ArenaRoom,
    attacker: u64,
    center: [f32; 3],
) -> Option<(MeleeTarget, u64, u32)> {
    let reach_squared = (crate::arena::volley::BLOCK_SIZE * 2.0).powi(2);
    let contact_distance = |snapshot, block_hash| {
        let position = crate::arena::volley::block_world_position(snapshot, block_hash);
        let distance_squared = (0..3)
            .map(|axis| (position[axis] - center[axis]).powi(2))
            .sum::<f32>();
        (distance_squared <= reach_squared
            && room.geometry.as_deref().is_none_or(|geometry| {
                geometry.line_of_sight(center, position) != Some(false)
            }))
        .then_some(distance_squared)
    };
    room.members
        .iter()
        .filter(|(_, member)| {
            let guid = member.player.id.get() as u64;
            member.entered
                && !member.dismantled
                && member.participation == crate::arena::Participation::Combat
                && !member
                    .protected_until
                    .is_some_and(|until| std::time::Instant::now() < until)
                && hitscan::targetable_enemy(room, attacker, guid)
        })
        .flat_map(|(ticket, member)| {
            let guid = member.player.id.get() as u64;
            member
                .health
                .iter()
                .filter(|(_, block)| block.hp > 0)
                .filter_map(move |(block_hash, _)| {
                    contact_distance(member.snapshot, *block_hash)
                        .map(|distance| (distance, MeleeTarget::Member(*ticket), guid, *block_hash))
                })
        })
        .chain(
            room.bots
                .guids()
                .into_iter()
                .filter(|guid| {
                    hitscan::targetable_enemy(room, attacker, *guid)
                        && !room.bots.is_protected(*guid)
                })
                .flat_map(|guid| {
                    let Some(actor) = room.bots.actor(guid) else {
                        return Vec::new();
                    };
                    if !actor.is_alive() {
                        return Vec::new();
                    }
                    let snapshot = actor.snapshot();
                    room.bots
                        .health(guid)
                        .into_iter()
                        .flat_map(|health| health.iter())
                        .filter(|(_, block)| block.hp > 0)
                        .filter_map(move |(block_hash, _)| {
                            contact_distance(snapshot, *block_hash).map(|distance| {
                                (
                                    distance,
                                    MeleeTarget::Bot(guid),
                                    guid,
                                    *block_hash,
                                )
                            })
                        })
                        .collect::<Vec<_>>()
                }),
        )
        .min_by(|left, right| left.0.total_cmp(&right.0))
        .map(|(_, target, guid, block_hash)| (target, guid, block_hash))
}

/// The human owns native physics; only a previously issued force id authorizes
/// a local force window. Observer reports are read-only and cannot settle it.
pub fn handle_request(
    room: &mut crate::arena::ArenaRoom,
    ticket: crate::arena::MemberId,
    catalog: &CombatCatalog,
    request: CombatRequest,
) -> Result<CombatOutput, CombatError> {
    let attacker = room
        .members
        .get(&ticket)
        .filter(|member| member.entered)
        .map(|member| member.player.id.get() as u64)
        .ok_or(CombatError)?;
    let attack_block = match &request {
        CombatRequest::Skill { block_guid, .. } | CombatRequest::Laser { block_guid, .. } => {
            Some(*block_guid)
        }
        _ => None,
    };
    if room.has_spec_perm(attacker, crate::combat_status::COMBAT_SPEC_INVISIBLE)
        && attack_block.is_some_and(|block_guid| {
            room.members
                .get(&ticket)
                .and_then(|member| {
                    member
                        .plan
                        .plan
                        .iter()
                        .find(|block| block.id == block_guid)
                        .and_then(|block| {
                            catalog.weapon(
                                crate::blueprints::garage_mode(member.plan.id),
                                block,
                                EquipmentControl::Player,
                            )
                        })
                })
                .is_some_and(|weapon| is_attack_skill(&weapon.config))
        })
    {
        // `player_fire.can_fire` rejects every attack trigger while the
        // shooter is invisible. Utility skills keep their own paths.
        return Ok(CombatOutput::default());
    }
    let tracker_target = crate::arena::volley::tracker::request_target(room, ticket, &request);
    let member = room
        .members
        .get_mut(&ticket)
        .filter(|member| member.entered)
        .ok_or(CombatError)?;
    // Every ultimate-shield block needs its tank-shared ledger before the
    // first 3041; otherwise a sibling created later would start empty.
    seed_ultimate_shields(member, catalog, Instant::now());
    let mut result = CombatOutput::default();
    let mut player_hitscan = None;
    let mut player_melee: Option<(u64, [f32; 3], u16, Vec<u8>, u32)> = None;
    match request {
        CombatRequest::SyncBarrel {
            block_guid,
            snapshot,
        } => {
            let block = member.plan.plan.iter().find(|block| block.id == block_guid);
            let weapon = block.and_then(|block| {
                catalog.weapon(
                    crate::blueprints::garage_mode(member.plan.id),
                    block,
                    EquipmentControl::Player,
                )
            });
            let Some(weapon) = weapon else {
                // Legs and cosmetic blocks resolve no player weapon at all.
                // Their barrel uplink is presentation noise.
                eprintln!("combat barrel sync ignored blockGuid={block_guid} unresolved weapon");
                return Ok(result);
            };
            if weapon.config.weapon_component.is_none() {
                // Jump legs and levitators have a skill but no muzzle barrel.
                // Their native input path may still send s_sync_barrel first;
                // acknowledging it as a no-op keeps the following 3041 alive.
                return Ok(result);
            }
            member.barrels.insert(block_guid, snapshot);
        }
        CombatRequest::WeaponState { block_guid, state } => {
            if member.plan.plan.iter().any(|block| block.id == block_guid) {
                result
                    .observers
                    .push(crate::arena_messages::weapon_using_state(block_guid, state));
            }
        }
        CombatRequest::Force(window) => {
            let Some(force) = room.forces.get_mut(&window.force_id) else {
                // Delayed presentation reports, including reports for
                // server-owned robot forces, never change authoritative state.
                return Ok(result);
            };
            if force.block_guid != window.block_guid || window.frame_begin > window.frame_end {
                // Native physics reuses small force ids for its own local
                // windows, so a report can name an unrelated authoritative
                // force. It stays telemetry instead of dropping the link.
                eprintln!(
                    "combat force window ignored forceId={} blockGuid={} authoritativeBlockGuid={}",
                    window.force_id, window.block_guid, force.block_guid
                );
                return Ok(result);
            }
            // The owner applied the jet locally. Keep its window for the
            // owner's scene re-entry. Other players receive pose updates.
            if window.is_local == 1 && force.ended_at.is_none() && force.owner == ticket {
                force.window = Some(window);
            }
        }
        CombatRequest::ForceEnd {
            block_guid,
            force_id,
            frame_end,
            is_local,
        } => {
            let Some(force) = room.forces.get(&force_id) else {
                return Ok(result);
            };
            if force.block_guid != block_guid {
                eprintln!(
                    "combat force end ignored forceId={force_id} blockGuid={block_guid} authoritativeBlockGuid={}",
                    force.block_guid
                );
                return Ok(result);
            }
            if is_local == 1 && force.owner == ticket {
                room.forces.get_mut(&force_id).unwrap().ended_at = Some(frame_end);
                let mut remaining = None;
                if let Some(state) = member.skills.get_mut(&block_guid) {
                    // Each issued id settles on its own; sibling windows of the
                    // same block (other jump legs) keep running.
                    state.active_force_ids.remove(&force_id);
                    if state.active_force_ids.is_empty() {
                        remaining = member
                            .plan
                            .plan
                            .iter()
                            .find(|block| block.id == block_guid)
                            .and_then(|block| {
                                catalog.weapon(
                                    crate::blueprints::garage_mode(member.plan.id),
                                    block,
                                    EquipmentControl::Player,
                                )
                            });
                    }
                }
                if let Some(weapon) = remaining
                    && let Some(state) = member.skills.get_mut(&block_guid)
                {
                    state.stop(&weapon.config, Instant::now());
                    let body = crate::arena_messages::weapon_using_state(block_guid, 0);
                    result.owner.push(body.clone());
                    result.observers.push(body);
                }
            }
        }
        CombatRequest::ForceReply {
            force_id,
            frame_cnt,
            is_begin,
        } => {
            let frames = room.tethers.force_reply(
                ticket, force_id, frame_cnt, is_begin == 1, Instant::now(),
            );
            result.apply_tether_frames(ticket, frames);
        }
        CombatRequest::Skill { block_guid, .. }
        | CombatRequest::LaunchJet { block_guid }
        | CombatRequest::Cancel { block_guid }
        | CombatRequest::Laser { block_guid, .. } => {
            if let CombatRequest::Skill { tank_guid, .. } = &request
                && *tank_guid != member.player.id.get() as u64
            {
                return Err(CombatError);
            }
            let block = member
                .plan
                .plan
                .iter()
                .find(|block| block.id == block_guid)
                .ok_or(CombatError)?;
            let weapon = catalog
                .weapon(
                    crate::blueprints::garage_mode(member.plan.id),
                    block,
                    EquipmentControl::Player,
                )
                .ok_or(CombatError)?;
            if matches!(request, CombatRequest::Cancel { .. }) && emp::manages(&weapon.config) {
                // EMP's recovered row cannot be manually cancelled. A cancel
                // packet must not restart its automatically timed cooldown.
                return Ok(result);
            }
            let barrel = member.barrels.get(&block_guid).cloned();
            // `weapon_shield` rows name no component, so `component()` falls
            // back to `skill_type`. Game303 carries the packed block hash of
            // the shield block inside the tank plan. The ultimate shield has
            // its own skill type but the same native toggle state.
            let shield_hash = if matches!(
                weapon.config.component(),
                Some("skill_shield" | "skill_shield_ult")
            ) {
                member
                    .health
                    .iter()
                    .find(|(_, block)| block.block_guid == block_guid)
                    .map(|(hash, _)| *hash)
            } else {
                None
            };
            // Game376 carries the same block hash and is the observer copy of
            // the native drilling/melee toggle. The local client already runs
            // its own animation on 3041; observers need this state frame.
            let melee_hash = if weapon.config.weapon_component.as_deref() == Some("weapon_melee") {
                member
                    .health
                    .iter()
                    .find(|(_, block)| block.block_guid == block_guid)
                    .map(|(hash, _)| *hash)
            } else {
                None
            };
            let player_guid = member.player.id.get() as u64;
            if !matches!(request, CombatRequest::Cancel { .. } | CombatRequest::Laser { state: 0, .. })
                && room.emp_silence.is_silenced(player_guid, block_guid, Instant::now())
            {
                result.owner.push(block_message(1046, block_guid));
                return Ok(result);
            }
            if let CombatRequest::Laser { state, .. } = request {
                if weapon.config.weapon_component.as_deref() != Some("weapon_laser") {
                    return Err(CombatError);
                }
                let mut body = block_message(1027, block_guid);
                body.push(state);
                result.owner.push(body.clone());
                result.observers.push(body);
                return Ok(result);
            }
            if matches!(request, CombatRequest::Skill { .. })
                && weapon.config.component() == Some("skill_jet")
            {
                result.owner.push(block_message(1047, block_guid));
                return Ok(result);
            }
            let is_skill = matches!(&request, CombatRequest::Skill { .. });
            let prepared_quantum = if is_skill && quantum::manages(weapon.weapon_type_id) {
                let Some(prepared) = quantum::prepare(catalog, member, block, &weapon, &request)
                else {
                    result.owner.push(block_message(1046, block_guid));
                    return Ok(result);
                };
                Some(prepared)
            } else {
                None
            };
            let prepared_shock = if is_skill && shock::manages(weapon.weapon_type_id) {
                let Some(prepared) = shock::prepare(catalog, member, block, &weapon, &request)
                else {
                    result.owner.push(block_message(1046, block_guid));
                    return Ok(result);
                };
                Some(prepared)
            } else {
                None
            };
            let prepared_mine = if is_skill && mines::manages(weapon.weapon_type_id) {
                let team = u32::from(room.combat_teams.get(&player_guid).copied().unwrap_or(0));
                let Some(prepared) = mines::prepare(catalog, member, block, &weapon, &request, team) else {
                    result.owner.push(block_message(1046, block_guid));
                    return Ok(result);
                };
                Some(prepared)
            } else {
                None
            };
            let is_bomb_plane = bomb_plane::manages(block.block_type, weapon.weapon_type_id);
            let prepared_flash = if is_skill
                && crate::identity::identity_flash::manages(weapon.weapon_type_id)
            {
                let team = u32::from(room.combat_teams.get(&player_guid).copied().unwrap_or(0));
                let Some(prepared) = crate::identity::identity_flash::prepare(
                    catalog, member, block, &weapon, &request, team, Instant::now(),
                ) else {
                    result.owner.push(block_message(1046, block_guid));
                    return Ok(result);
                };
                Some(prepared)
            } else {
                None
            };
            let prepared_emp_trap = if is_skill
                && emp_trap::manages(block.block_type, weapon.weapon_type_id)
            {
                let team = u32::from(room.combat_teams.get(&player_guid).copied().unwrap_or(0));
                match emp_trap::prepare(
                    catalog, member, block, &weapon, &request, team, Instant::now(),
                ) {
                    Ok(prepared) => Some(prepared),
                    Err(error) => {
                        eprintln!("emp trap {block_guid} failed to prepare: {error:?}");
                        result.owner.push(block_message(1046, block_guid));
                        return Ok(result);
                    }
                }
            } else {
                None
            };
            let is_venture_emp = emp_trap::venture::manages(block.block_type, weapon.weapon_type_id);
            let prepared_venture_emp = if is_skill && is_venture_emp {
                let team = u32::from(room.combat_teams.get(&player_guid).copied().unwrap_or(0));
                match emp_trap::venture::prepare(
                    catalog, member, block, &weapon, &request, team, Instant::now(),
                ) {
                    Ok(prepared) => Some(prepared),
                    Err(error) => {
                        eprintln!("venture emp trap {block_guid} failed to prepare: {error:?}");
                        result.owner.push(block_message(1046, block_guid));
                        return Ok(result);
                    }
                }
            } else {
                None
            };
            let plane_timing = if is_skill && is_bomb_plane {
                let Some(timing) = bomb_plane::PlaneTiming::from_config(&weapon.config)
                    .filter(|_| room.bomb_planes.get(ticket).is_none())
                else {
                    result.owner.push(block_message(1046, block_guid));
                    return Ok(result);
                };
                Some(timing)
            } else {
                None
            };
            let rope = weapon.config.component() == Some("skill_rope");
            let tether_launch = is_skill && rope;
            let railgun = charge_ray_runtime::manages(block.block_type, weapon.weapon_type_id);
            let prepared_charge = if is_skill && railgun {
                let Some(charge) = charge_ray_runtime::prepare(
                    player_guid,
                    block,
                    &weapon,
                    &member.plan,
                    member.snapshot,
                    barrel.as_ref(),
                    &request,
                )
                .filter(|_| {
                    room.geometry.is_some()
                        && !room.charge_rays.contains(ticket, block_guid)
                }) else {
                    result.owner.push(block_message(1046, block_guid));
                    return Ok(result);
                };
                Some(charge)
            } else {
                None
            };
            let tracker = match tracker_target {
                crate::arena::volley::tracker::TargetRequest::Invalid => {
                    result.owner.push(block_message(1046, block_guid));
                    return Ok(result);
                }
                crate::arena::volley::tracker::TargetRequest::Single(target) => {
                    let Some(prepared) = crate::arena::volley::tracker::prepare(
                        catalog, &weapon, barrel.as_ref(), block, &member.plan,
                        member.snapshot, &request, player_guid, target,
                    ) else {
                        result.owner.push(block_message(1046, block_guid));
                        return Ok(result);
                    };
                    Some(prepared)
                }
                _ => None,
            };
            let mortar = if is_skill
                && crate::arena::volley::mortar::is_mortar_block(block.block_type)
            {
                let Some(prepared) = crate::arena::volley::mortar::prepare(
                    catalog, &weapon, barrel.as_ref(), block, &member.plan,
                    member.snapshot, &request, player_guid,
                ) else {
                    result.owner.push(block_message(1046, block_guid));
                    return Ok(result);
                };
                Some(prepared)
            } else {
                None
            };
            let guided_missile = is_skill && missile_action::is_player_guided(block.block_type);
            let authoritative = is_skill && player_authoritative_projectile(block.block_type);
            let emitter = player_emitter_for_member(
                player_guid,
                catalog,
                &weapon,
                barrel.as_ref(),
                block,
                member.snapshot,
                authoritative || tether_launch,
            );
            if (authoritative || tether_launch) && emitter.is_none() {
                // A 3041 with no usable 3040 cannot launch a room projectile.
                // Reject before consuming ammunition or starting cooldown.
                eprintln!("projectile fire rejected: no valid barrel for blockGuid={block_guid}");
                result.owner.push(block_message(1046, block_guid));
                return Ok(result);
            }
            let shooter_team = room.combat_teams.get(&player_guid).copied();
            let visual = crate::arena::volley::player_emitter_visual(
                authoritative,
                catalog,
                block,
                &member.plan,
                &weapon,
                &request,
                member.snapshot.frame_cnt,
            );
            let cadence_blocks =
                is_skill.then(|| cadence_group_blocks(&member.plan, block, &weapon, catalog));
            let cadence_ready_at = cadence_blocks.as_ref().and_then(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block_guid| member.skills.get(block_guid))
                    .map(|state| state.ready_at)
                    .max()
            });
            let now = Instant::now();
            // The official s4 trace syncs every 3307010 block of one tank to
            // the same status (two-block and ten-block blueprints). Activation
            // spends the switch cost once and mirrors the resulting tank-level
            // energy onto the remaining blocks of the same block type.
            let ult_siblings: Vec<u64> = if is_skill && is_ult_shield_block(block.block_type) {
                member
                    .skills
                    .keys()
                    .copied()
                    .filter(|guid| *guid != block_guid)
                    .filter(|guid| {
                        member.plan.plan.iter().any(|sibling| {
                            sibling.id == *guid && sibling.block_type == block.block_type
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let mut ult_pending: Option<(f32, f32, bool)> = None;
            // Ordinary shields report the recovered per-block pool fraction on
            // every Game303, including the 3041 toggle. The pool is seeded from
            // the live block table on first use.
            let ordinary_shield_status = if is_skill && shield_hash.is_some() {
                let blocks: Vec<(u32, u32)> = member
                    .health
                    .iter()
                    .map(|(hash, block)| (*hash, block.block_type))
                    .collect();
                member.shields.sync_blocks(blocks);
                shield_hash.and_then(|hash| member.shields.get(hash).map(|pool| pool.status()))
            } else {
                None
            };
            let state = member
                .skills
                .entry(block_guid)
                .or_insert_with(|| SkillState::new(&weapon.config, now));
            if let Some(ready_at) = cadence_ready_at {
                state.ready_at = state.ready_at.max(ready_at);
            }
            let mut accepted_cooldown = None;
            let mut shield_sync = None;
            if matches!(request, CombatRequest::Cancel { .. }) {
                if is_bomb_plane && !room.bomb_planes.stop(ticket, block_guid) {
                    return Ok(result);
                }
                state.stop(&weapon.config, now);
                room.fireguns.stop(ticket, block_guid);
                if balloon_bomb::manages(block.block_type, weapon.weapon_type_id) {
                    room.balloon_bombs.stop(ticket, block_guid);
                }
                if railgun && let Some(body) = room.charge_rays.cancel(ticket, block_guid) {
                    result.owner.push(body.clone());
                    result.observers.push(body);
                }
                if rope {
                    let frames = room.tethers.cancel(ticket, block_guid, member.snapshot.frame_cnt, now);
                    result.apply_tether_frames(ticket, frames);
                }
                if let Some(block_hash) = shield_hash {
                    let sync = state.deactivate_shield();
                    if state.is_ultimate_shield() {
                        ult_pending = Some((
                            state.shield.as_ref().map(|ledger| ledger.energy()).unwrap_or(0.0),
                            sync.status.unwrap_or(0.0),
                            sync.enabled,
                        ));
                    }
                    let body = crate::arena_messages::combat_sync_shield(
                        player_guid,
                        block_hash,
                        sync.enabled,
                        sync.status.unwrap_or(0.0),
                    );
                    result.owner.push(body.clone());
                    result.observers.push(body);
                }
                if let Some(block_hash) = melee_hash {
                    let body =
                        crate::arena_messages::combat_sync_melee(player_guid, block_hash, false);
                    result.owner.push(body.clone());
                    result.observers.push(body);
                    // Game1213 is the GUID-keyed companion of Game376: the
                    // recovered client calls `weapon_melee.set_state` on it.
                    let state = crate::arena_messages::melee_weapon_state(block_guid, 0);
                    result.owner.push(state.clone());
                    result.observers.push(state);
                }
                result.owner.push(block_message(345, block_guid));
                if weapon.config.component() == Some("skill_jet") {
                    let body = crate::arena_messages::weapon_using_state(block_guid, 0);
                    result.owner.push(body.clone());
                    result.observers.push(body);
                } else {
                    result.observers.push(block_message(367, block_guid));
                }
                if let Some(cd) = weapon.config.release_cooldown() {
                    let mut body = block_message(1044, block_guid);
                    body.extend(fields::encode_f32(cd));
                    result.owner.push(body);
                }
            } else {
                if matches!(request, CombatRequest::LaunchJet { .. })
                    && weapon.config.component() != Some("skill_jet")
                {
                    return Err(CombatError);
                }
                let previous = (authoritative || tracker.is_some() || guided_missile || tether_launch)
                    .then(|| state.clone());
                if !state.start(&weapon.config, now) {
                    result.owner.push(block_message(1046, block_guid));
                    if let Some(body) = state.fuel_message(block_guid) {
                        result.owner.push(body);
                    }
                    return Ok(result);
                }
                // `combat_utils.can_perform_ult_skill` gates the ultimate
                // shield before the success frames: `cur >=
                // energy_consume_switch` AND `cur >= ready_to_use_per * 100`.
                // The failed branch reuses the existing Game1046 rejection and
                // leaves HP untouched.
                if is_skill && shield_hash.is_some() && state.is_ultimate_shield() {
                    match state.activate_shield() {
                        Ok(sync) => {
                            ult_pending = Some((
                                state
                                    .shield
                                    .as_ref()
                                    .map(|ledger| ledger.energy())
                                    .unwrap_or(0.0),
                                sync.status.unwrap_or(0.0),
                                sync.enabled,
                            ));
                            shield_sync = Some(sync);
                        }
                        Err(error) => {
                            eprintln!("ultimate shield rejected: {error}");
                            result.owner.push(block_message(1046, block_guid));
                            if let Some(body) = state.fuel_message(block_guid) {
                                result.owner.push(body);
                            }
                            return Ok(result);
                        }
                    }
                }
                // After an accepted activation, resolve the nearest enemy
                // block in the room's melee contact range.
                if is_skill
                    && weapon.config.weapon_component.as_deref() == Some("weapon_melee")
                    && let Some(damage) = weapon.config.damage.filter(|damage| *damage > 0)
                    && let Some(center) = melee_block_center(member.snapshot, block)
                {
                    let action_type = catalog
                        .damage_action_id(weapon.weapon_type_id)
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("damage_{}", weapon.weapon_type_id))
                        .into_bytes();
                    player_melee = Some((
                        player_guid,
                        center,
                        damage,
                        action_type,
                        weapon.weapon_type_id,
                    ));
                }
                let guided_frame = if guided_missile {
                    let Some((frame, permit)) = missile_action::owner_action(
                        catalog, &weapon, barrel.as_ref(), block, &member.plan,
                        member.snapshot, &request, player_guid, now,
                    ) else {
                        *state = previous.clone().expect("missile state saved");
                        result.owner.push(block_message(1046, block_guid));
                        return Ok(result);
                    };
                    state.missile_permit = Some(permit);
                    Some(frame)
                } else {
                    None
                };
                let tether_frames = if let CombatRequest::Skill { extra_kwargs, .. } = &request
                    && tether_launch
                {
                    let (muzzle, direction, _) = emitter.as_ref().expect("validated tether barrel");
                    let launch_speed = weapon.config.muzzle_velocity.or_else(|| {
                        catalog.attack_emitter(&weapon.config).and_then(|emitter| emitter.force)
                    });
                    let cast = catalog.emitter_action_id_for(&weapon.config)
                        .zip(weapon.config.max_distance)
                        .zip(launch_speed)
                        .map(|((action_id, max_distance), launch_speed)| crate::arena_tether::TetherCast {
                            owner: ticket,
                            player_guid,
                            block_guid,
                            weapon_type: weapon.weapon_type_id,
                            action_id: action_id.to_owned(),
                            skin_type: crate::arena_skills::block_skin_type(&member.plan, block_guid),
                            muzzle: *muzzle,
                            direction: *direction,
                            max_distance,
                            launch_speed,
                            frame_cnt: member.snapshot.frame_cnt,
                            button_aggregate: extra_kwargs.get("button_aggregate").and_then(serde_json::Value::as_bool),
                        });
                    let frames = cast
                        .ok_or(crate::arena_tether::TetherError::InvalidCast)
                        .and_then(|cast| {
                            let mesh = room.geometry.as_deref()
                                .and_then(|geometry| room.munitions.ensure_mesh(geometry))
                                .ok_or(crate::arena_tether::TetherError::OutsideScene)?;
                            room.tethers.cast(&mesh, cast, now)
                        });
                    match frames {
                        Ok(frames) => Some(frames),
                        Err(error) => {
                            *state = previous.expect("tether state saved");
                            eprintln!("tether cast rejected for blockGuid={block_guid}: {error:?}");
                            result.owner.push(block_message(1046, block_guid));
                            return Ok(result);
                        }
                    }
                } else {
                    None
                };
                let mut observer_visual = None;
                if authoritative {
                    let (position, direction, _) = emitter.as_ref().expect("validated barrel");
                    match crate::arena::volley::fire_player_munition(
                        &mut room.munitions,
                        catalog,
                        &weapon,
                        player_guid,
                        shooter_team,
                        *position,
                        *direction,
                        visual,
                    ) {
                        Ok(frames) => observer_visual = frames,
                        Err(field) => {
                            *state = previous.clone().expect("authoritative state saved");
                            eprintln!(
                                "projectile fire rejected: {field} for blockGuid={block_guid}"
                            );
                            result.owner.push(block_message(1046, block_guid));
                            return Ok(result);
                        }
                    }
                }
                let tracker_frames = if let Some(prepared) = tracker {
                    match crate::arena::volley::tracker::fire(&mut room.munitions, prepared, shooter_team) {
                        Ok(frames) => Some(frames),
                        Err(_) => {
                            *state = previous.expect("tracker state saved");
                            result.owner.push(block_message(1046, block_guid));
                            return Ok(result);
                        }
                    }
                } else {
                    None
                };
                let mortar_frame = mortar.map(|prepared| {
                    crate::arena::volley::mortar::fire(&mut room.munitions, prepared)
                });
                accepted_cooldown = Some(state.ready_at);
                if is_skill && weapon.config.weapon_component.as_deref() == Some("weapon_gatlin") {
                    let aggregate = match &request {
                        CombatRequest::Skill { extra_kwargs, .. } => extra_kwargs
                            .get("button_aggregate")
                            .and_then(serde_json::Value::as_bool),
                        _ => None,
                    };
                    state.gatling = Some(crate::identity::identity_gatling::HeldGatling::new(
                        now, weapon.config.prepare_time.unwrap_or(0.0), aggregate,
                    ));
                }
                if matches!(request, CombatRequest::LaunchJet { .. }) {
                    let force_id = room.next_force_id;
                    room.next_force_id = force_id.checked_add(1).ok_or(CombatError)?;
                    room.forces.insert(
                        force_id,
                        crate::arena::ActiveForce {
                            owner: ticket,
                            block_guid,
                            window: None,
                            ended_at: None,
                        },
                    );
                    state.active_force_ids.insert(force_id);
                    result
                        .owner
                        .push(crate::bot_ai::encode_launch_jet_1104(block_guid, force_id));
                    let body = crate::arena_messages::weapon_using_state(block_guid, 3);
                    result.owner.push(body.clone());
                    result.observers.push(body);
                } else {
                    result.owner.push(block_message(1047, block_guid));
                    result.observers.push(block_message(366, block_guid));
                    if let Some(timing) = plane_timing {
                        // The native aircraft starts its own socket sync after
                        // activation. Never keep the previous sortie's aim.
                        member.barrels.remove(&block_guid);
                        room.bomb_planes.begin(ticket, block_guid, timing, now);
                    }
                    if is_skill && firegun::manages(block.block_type, weapon.weapon_type_id) {
                        room.fireguns.begin(ticket, block_guid, now);
                    }
                    if is_skill && balloon_bomb::manages(block.block_type, weapon.weapon_type_id) {
                        room.balloon_bombs.begin(ticket, player_guid, block_guid, now);
                    }
                    if let CombatRequest::Skill { extra_kwargs, .. } = &request {
                        match emp::cast_presentation(
                            catalog,
                            player_guid,
                            block,
                            &weapon,
                            &member.plan,
                            member.snapshot,
                            extra_kwargs,
                        ) {
                            Ok(Some(body)) => {
                                result.owner.push(body.clone());
                                result.observers.push(body);
                            }
                            Ok(None) => {}
                            Err(error) => eprintln!(
                                "EMP cast presentation unavailable for blockGuid={block_guid}: {error}"
                            ),
                        }
                    }
                    if let Some(frames) = tether_frames {
                        result.apply_tether_frames(ticket, frames);
                    }
                    if let Some(charge) = prepared_charge {
                        for body in room.charge_rays.begin(ticket, charge, &weapon.config, now) {
                            result.owner.push(body.clone());
                            result.observers.push(body);
                        }
                    }
                    if let Some((flight, frames)) = prepared_quantum {
                        room.quantum.flights.push(flight);
                        result.owner.extend(frames.iter().cloned());
                        result.observers.extend(frames);
                    }
                    if let Some((projectile, frames)) = prepared_shock {
                        room.shock_projectiles.push(projectile);
                        result.owner.extend(frames.iter().cloned());
                        result.observers.extend(frames);
                    }
                    if let Some((projectile, frames)) = prepared_mine {
                        room.minelayers.flight.push(projectile);
                        result.owner.extend(frames.iter().cloned());
                        result.observers.extend(frames);
                    }
                    if let Some((projectile, frames)) = prepared_emp_trap {
                        room.emp_projectiles.push(projectile);
                        result.owner.extend(frames.iter().cloned());
                        result.observers.extend(frames);
                    }
                    if let Some(launches) = prepared_venture_emp {
                        for (projectile, frames) in launches {
                            room.emp_projectiles.push(projectile);
                            result.owner.extend(frames.iter().cloned());
                            result.observers.extend(frames);
                        }
                    }
                    if let Some((projectile, frames)) = prepared_flash {
                        room.flash_projectiles.push(projectile);
                        result.owner.extend(frames.iter().cloned());
                        result.observers.extend(frames);
                    }
                    result.owner.extend(catalog.hand_gun_start_records(
                        player_guid,
                        block_guid,
                        &weapon.config,
                    ));
                    if let Some(frame) = guided_frame {
                        result.owner.push(frame);
                    }
                    if let Some(frame) = mortar_frame {
                        result.owner.push(frame.clone());
                        result.observers.push(frame);
                    }
                    if let Some((create, initial_physics, muzzle)) = tracker_frames {
                        result.owner.push(create.clone());
                        result.observers.push(create);
                        result.owner.push(initial_physics.clone());
                        result.observers.push(initial_physics);
                        result.owner.push(muzzle.clone());
                        result.observers.push(muzzle);
                    }
                    if is_skill
                        && let Some(action) = raycast::sniper_action(
                            catalog,
                            &weapon,
                            barrel.as_ref(),
                            block,
                            &member.plan,
                            member.snapshot,
                            &request,
                            player_guid,
                        )
                    {
                        result.owner.push(action.frame.clone());
                        result.observers.push(action.frame);
                        let damage = recovered_sniper_damage(
                            catalog,
                            block.block_type,
                            weapon.weapon_type_id,
                        );
                        let action_type = recovered_sniper_action(
                            catalog,
                            block.block_type,
                            weapon.weapon_type_id,
                        );
                        if let (Some(damage), Some(action_type), Some(max_distance)) =
                            (damage, action_type, action.max_distance)
                        {
                            player_hitscan = Some((
                                player_guid,
                                action.muzzle,
                                action.direction,
                                max_distance,
                                damage,
                                action_type.into_bytes(),
                                weapon.weapon_type_id,
                            ));
                        }
                    }
                    if let Some((_, _, body)) = emitter.filter(|_| {
                        !guided_missile && !tether_launch && !is_venture_emp && !skill_emitter::manages(weapon.weapon_type_id)
                    }) {
                        result.owner.push(body.clone());
                        if let Some((create, initial_physics)) = observer_visual {
                            result.owner.push(create.clone());
                            result.owner.push(initial_physics.clone());
                            result.observers.push(create);
                            result.observers.push(initial_physics);
                        } else {
                            result.observers.push(body);
                        }
                    }
                    if weapon.config.delay_cd == 0
                        && let Some(cd) = weapon.config.cd
                    {
                        let mut body = block_message(1044, block_guid);
                        body.extend(fields::encode_f32(cd));
                        result.owner.push(body);
                    }
                    if let Some(body) = state.ammunition_message(block_guid) {
                        result.owner.push(body);
                    }
                }
                if let Some(block_hash) = melee_hash {
                    let body =
                        crate::arena_messages::combat_sync_melee(player_guid, block_hash, true);
                    result.owner.push(body.clone());
                    result.observers.push(body);
                    // Same start edge as Game376, delivered as Game1213 with
                    // the block GUID and the uint64 melee state.
                    let state = crate::arena_messages::melee_weapon_state(block_guid, 1);
                    result.owner.push(state.clone());
                    result.observers.push(state);
                }
                if let Some(block_hash) = shield_hash {
                    // The native shield component registers the local toggle
                    // through `s_toggle_shield` in `on_perform_success`; that
                    // name is absent from the shipped client2game table, so
                    // the authoritative state is published with Game303.
                    // Ultimate shields already ran their admission gate and
                    // paid `energy_consume_switch`; the 7020 family flips here.
                    let sync = if let Some(sync) = shield_sync {
                        sync
                    } else if state.is_ultimate_shield() {
                        state.shield_sync()
                    } else {
                        let mut sync = state.activate_shield().unwrap_or_else(|_| state.shield_sync());
                        if let Some(status) = ordinary_shield_status {
                            sync.status = Some(status);
                            sync.enabled = sync.enabled && status > 0.0;
                        }
                        sync
                    };
                    let body = crate::arena_messages::combat_sync_shield(
                        player_guid,
                        block_hash,
                        sync.enabled,
                        sync.status.unwrap_or(0.0),
                    );
                    result.owner.push(body.clone());
                    result.observers.push(body);
                }
            }
            if let Some(body) = state.fuel_message(block_guid) {
                result.owner.push(body);
            }
            if let Some((energy, status, enabled)) = ult_pending {
                for sibling in ult_siblings {
                    if let Some(state) = member.skills.get_mut(&sibling) {
                        state.mirror_ultimate_state(energy, enabled);
                    }
                    if let Some(block_hash) = member
                        .health
                        .iter()
                        .find(|(_, block)| block.block_guid == sibling)
                        .map(|(hash, _)| *hash)
                    {
                        let body = crate::arena_messages::combat_sync_shield(
                            player_guid,
                            block_hash,
                            enabled,
                            status,
                        );
                        result.owner.push(body.clone());
                        result.observers.push(body);
                    }
                }
            }
            if let (Some(ready_at), Some(blocks)) = (accepted_cooldown, cadence_blocks) {
                for sibling in blocks {
                    if let Some(state) = member.skills.get_mut(&sibling) {
                        state.ready_at = state.ready_at.max(ready_at);
                    }
                }
            }
        }
        CombatRequest::Actions(_) => return Err(CombatError),
    }
    let break_core = !room
        .infinite
        .as_ref()
        .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Running);
    if let Some((
        shooter,
        muzzle,
        direction,
        max_distance,
        damage,
        action_type,
        weapon_type,
    )) = player_hitscan
        && let Some(settled) = hitscan::fire(
            room,
            shooter,
            muzzle,
            direction,
            max_distance,
            damage,
            &action_type,
            break_core,
            catalog,
        )
    {
        result.hits.push(CombatHit {
            outcome: settled.outcome,
            attacker: shooter,
            weapon_type,
        });
    }
    if let Some((shooter, center, damage, action_type, weapon_type)) = player_melee
        && let Some((target, target_guid, block_hash)) = melee_target(room, shooter, center)
        && let Some(outcome) = match target {
            MeleeTarget::Member(ticket) => room.resolve_member_hit(
                ticket,
                block_hash,
                damage,
                &action_type,
                shooter,
                center,
                break_core,
                catalog,
            ),
            MeleeTarget::Bot(guid) => room.resolve_bot_hit_from(
                shooter,
                guid,
                block_hash,
                damage,
                &action_type,
                break_core,
                catalog,
            ),
        }
    {
        room.reveal_after_damage(target_guid);
        result.hits.push(CombatHit {
            outcome,
            attacker: shooter,
            weapon_type,
        });
    }
    Ok(result)
}

/// Advance every human `skill_shield_ult` ledger in one room and return the
/// Game303 frames that are due.
///
/// A member that has never pressed 3041 still needs a ledger, because
/// `energy_inc_per_sec` accrues from spawn; the first call seeds one per
/// planned ultimate-shield block. Ordinary 7020 shields are left untouched.
pub fn tick_ultimate_shields(
    room: &mut crate::arena::ArenaRoom,
    catalog: &CombatCatalog,
    now: Instant,
) -> Vec<crate::arena_infinite::ArenaFrame> {
    let mut frames = Vec::new();
    for member in room
        .members
        .values_mut()
        .filter(|member| member.entered && !member.dismantled)
    {
        seed_ultimate_shields(member, catalog, now);
        if !member
            .skills
            .values()
            .any(SkillState::is_ultimate_shield)
        {
            continue;
        }
        let guid = member.player.id.get() as u64;
        let hashes: BTreeMap<u64, u32> = member
            .health
            .iter()
            .map(|(block_hash, block)| (block.block_guid, *block_hash))
            .collect();
        for (block_guid, state) in member.skills.iter_mut() {
            let Some(sync) = state.tick_ultimate_shield(now) else {
                continue;
            };
            let Some(status) = sync.status else {
                continue;
            };
            let Some(block_hash) = hashes.get(block_guid) else {
                continue;
            };
            frames.push(crate::arena_infinite::ArenaFrame {
                to: None,
                body: crate::arena_messages::combat_sync_shield(
                    guid,
                    *block_hash,
                    sync.enabled,
                    status,
                ),
            });
        }
    }
    frames
}

fn seed_ultimate_shields(
    member: &mut crate::arena::ArenaMember,
    catalog: &CombatCatalog,
    now: Instant,
) {
    let candidates: Vec<u64> = member
        .plan
        .plan
        .iter()
        .filter(|block| {
            !member.skills.contains_key(&block.id) && is_ult_shield_block(block.block_type)
        })
        .map(|block| block.id)
        .collect();
    if candidates.is_empty() {
        return;
    }
    let garage = crate::blueprints::garage_mode(member.plan.id);
    for block_guid in candidates {
        let config = member
            .plan
            .plan
            .iter()
            .find(|block| block.id == block_guid)
            .and_then(|block| {
                catalog
                    .weapon(garage, block, EquipmentControl::Player)
                    .map(|weapon| weapon.config)
            });
        let Some(config) = config else {
            continue;
        };
        if crate::combat_shield::ultimate_shield_type(config.component(), config.type_id)
            .is_none()
        {
            continue;
        }
        member
            .skills
            .insert(block_guid, SkillState::new(&config, now));
    }
}

impl SkillState {
    pub fn new(config: &SkillConfig, now: Instant) -> Self {
        let shield = crate::combat_shield::ultimate_shield_type(
            config.component(),
            config.type_id,
        )
        .and_then(|type_id| crate::combat_shield::UltimateShieldLedger::new(type_id, now));
        // `weapon_shield` opens on model load (`Component.on_add_to_tank`) and
        // the official s4 entry trace syncs `enable=1,status=1.0` for every
        // 7020 block. The ultimate switch starts closed until 3041.
        let ordinary_shield_on = matches!(
            config.component(),
            Some("weapon_shield" | "skill_shield")
        );
        Self {
            fuel: config.fuel().map(|rates| JetFuel {
                amount: rates.amount,
                consuming: false,
            }),
            gatling: None,
            ammunition: config.ammunition().map(|config| AmmunitionState {
                amount: f32::from(config.amount),
                config,
            }),
            missile_permit: None,
            config: config.clone(),
            active_force_ids: std::collections::BTreeSet::new(),
            last_update: now,
            last_ammo: now,
            ready_at: now,
            emp_phase: None,
            timed_skill_finish_at: None,
            shield_enabled: ordinary_shield_on,
            shield,
        }
    }
    pub fn start(&mut self, config: &SkillConfig, now: Instant) -> bool {
        self.update(config, now);
        if now < self.ready_at {
            return false;
        }
        let emp_cycle = if emp::manages(config) {
            let Some(phase) = emp::Phase::from_cast(config, now) else {
                return false;
            };
            let Some(ready_at) = phase.ready_at() else {
                return false;
            };
            Some((phase, ready_at))
        } else {
            None
        };
        if self
            .ammunition
            .as_ref()
            .is_some_and(|ammunition| ammunition.amount < 1.0)
        {
            return false;
        }
        if let (Some(fuel), Some(rates)) = (&mut self.fuel, config.fuel()) {
            if fuel.consuming || fuel.amount < rates.threshold {
                return false;
            }
            fuel.consuming = true;
        }
        if let Some(ammunition) = &mut self.ammunition {
            ammunition.amount = (ammunition.amount - 1.0).max(0.0);
        }
        if let Some((phase, ready_at)) = emp_cycle {
            self.emp_phase = Some(phase);
            self.ready_at = ready_at;
        } else if config.delay_cd == 0
            && let Some(cd) = config.cd
        {
            self.ready_at = now + std::time::Duration::from_secs_f32(cd);
        }
        // `info_skill.interval` is the native fire cadence of every row that
        // carries one: melee (1.0 s), bomb projector / energy cannon (0.8 s),
        // minelayer (0.9 s), emp trap (0.8 s), railgun (1.5 s). Those rows have
        // no `cd`, so without this gate a held trigger re-triggered 3041 every
        // frame and the second shot depended on the client's own timer.
        if let Some(interval) = config.fire_cadence() {
            let next = now + std::time::Duration::from_secs_f32(interval);
            self.ready_at = self.ready_at.max(next);
        }
        true
    }
    /// Direct placement requests (3053/3045/5000) bypass 3041. Apply the same
    /// cooldown/ammunition gate here so those modules cannot be spammed or
    /// bypass their recovered base values.
    pub fn direct_start(&mut self, config: &SkillConfig, now: Instant) -> bool {
        self.update(config, now);
        if now < self.ready_at {
            return false;
        }
        if self
            .ammunition
            .as_ref()
            .is_some_and(|ammunition| ammunition.amount < 1.0)
        {
            return false;
        }
        if let Some(ammunition) = &mut self.ammunition {
            ammunition.amount = (ammunition.amount - 1.0).max(0.0);
        }
        if config.delay_cd == 0
            && let Some(cd) = config.cd
        {
            self.ready_at = now + std::time::Duration::from_secs_f32(cd.max(0.0));
        }
        if let Some(interval) = config.fire_cadence() {
            let next = now + std::time::Duration::from_secs_f32(interval);
            self.ready_at = self.ready_at.max(next);
        }
        true
    }
    pub fn cd_seconds(&self, config: &SkillConfig, now: Instant) -> f32 {
        if config.delay_cd != 0 {
            return 0.0;
        }
        config
            .cd
            .filter(|cd| cd.is_finite() && *cd > 0.0)
            .map(|cd| (self.ready_at - now).as_secs_f32().clamp(0.0, cd))
            .unwrap_or(0.0)
    }

    /// `skill_shield_ult` blocks carry the recovered energy ledger; the 7020
    /// family keeps the boolean toggle.
    pub fn is_ultimate_shield(&self) -> bool {
        self.shield.is_some()
    }

    /// Whether this block's ultimate energy has reached the recovered
    /// `max(energy_consume_switch, ready_to_use_per * MAX_ULT_SKILL_ENERGY)`
    /// gate. Blocks without an energy ledger are never "ready" here; the
    /// private server does not invent an energy value for them.
    pub fn ultimate_ready(&self) -> bool {
        self.shield
            .as_ref()
            .is_some_and(crate::combat_shield::UltimateShieldLedger::is_ready)
    }

    /// `ready_at` still in the future: either a recovered `cd` or a fire
    /// cadence interval. Game379 only reports the recovery edge, so the room
    /// tick compares this flag frame to frame.
    pub fn in_cooldown(&self, now: Instant) -> bool {
        now < self.ready_at
    }

    pub(crate) fn start_timed_skill_phase(&mut self, finish_at: Instant) {
        self.timed_skill_finish_at = Some(finish_at);
    }

    pub(crate) fn take_timed_skill_finish(&mut self, now: Instant) -> bool {
        if self.timed_skill_finish_at.is_some_and(|finish_at| now >= finish_at) {
            self.timed_skill_finish_at = None;
            return true;
        }
        false
    }

    /// The archived EMP cast starts its HUD cooldown after the phase ends.
    /// Recovery itself uses the room's existing Game379 edge.
    pub(crate) fn take_emp_cooldown_start(&mut self, now: Instant, block: u64) -> Option<Vec<u8>> {
        let phase = self.emp_phase.filter(|phase| now >= phase.ends_at)?;
        self.emp_phase = None;
        if now >= self.ready_at {
            return None;
        }
        self.ready_at = self.ready_at.max(now.checked_add(phase.cooldown)?);
        Some(crate::arena_messages::skill_cd_start(
            block,
            phase.cooldown.as_secs_f32(),
        ))
    }

    /// Current Game303 state. Ordinary shields have no recovered status while
    /// on and keep the previous `1.0` presentation.
    pub fn shield_sync(&self) -> crate::combat_shield::ShieldSync {
        if let Some(shield) = &self.shield {
            return shield.sync();
        }
        crate::combat_shield::ShieldSync {
            enabled: self.shield_enabled,
            destroyed: false,
            status: Some(if self.shield_enabled { 1.0 } else { 0.0 }),
            low_energy: None,
        }
    }

    pub fn shield_status(&self) -> Option<f32> {
        self.shield_sync().status
    }

    /// 3041 on a shield block: the ultimate ledger runs its admission gate and
    /// spends `energy_consume_switch`; the ordinary family only flips.
    pub fn activate_shield(
        &mut self,
    ) -> Result<crate::combat_shield::ShieldSync, crate::combat_shield::ShieldError> {
        if let Some(shield) = &mut self.shield {
            let sync = shield.activate()?;
            self.shield_enabled = sync.enabled;
            return Ok(sync);
        }
        self.shield_enabled = !self.shield_enabled;
        Ok(self.shield_sync())
    }

    /// Game345 cancel: turn the shield off without spending energy.
    pub fn deactivate_shield(&mut self) -> crate::combat_shield::ShieldSync {
        if let Some(shield) = &mut self.shield {
            let sync = shield.deactivate();
            self.shield_enabled = sync.enabled;
            return sync;
        }
        self.shield_enabled = false;
        self.shield_sync()
    }

    /// Advance the ultimate ledger. `None` for ordinary shields or when the
    /// recovered sync step has not been reached.
    pub fn tick_ultimate_shield(
        &mut self,
        now: Instant,
    ) -> Option<crate::combat_shield::ShieldSync> {
        let sync = self.shield.as_mut()?.advance(now)?;
        self.shield_enabled = sync.enabled;
        Some(sync)
    }

    /// `energy_inc_per_dmg * damage + energy_inc_per_kill * kills`.
    pub fn grant_ultimate_shield(
        &mut self,
        damage: f32,
        kills: u32,
    ) -> Option<crate::combat_shield::ShieldSync> {
        let sync = self.shield.as_mut()?.grant_hit(damage, kills)?;
        self.shield_enabled = sync.enabled;
        Some(sync)
    }

    /// Mirror the tank-shared ultimate energy onto a sibling barrier block.
    /// The official s4 trace syncs every 3307010 block of one tank to the same
    /// Game303 status; activation pays the switch cost only once.
    pub fn mirror_ultimate_state(&mut self, energy: f32, enabled: bool) {
        if let Some(shield) = &mut self.shield {
            shield.mirror_state(energy, enabled);
            self.shield_enabled = shield.enabled();
        }
    }

    pub fn stop(&mut self, config: &SkillConfig, now: Instant) {
        self.update(config, now);
        self.gatling = None;
        self.active_force_ids.clear();
        if let Some(fuel) = &mut self.fuel {
            fuel.consuming = false;
        }
        if let Some(cd) = config.release_cooldown() {
            self.ready_at = now + std::time::Duration::from_secs_f32(cd);
        }
    }
    fn update(&mut self, config: &SkillConfig, now: Instant) {
        if let (Some(fuel), Some(rates)) = (&mut self.fuel, config.fuel()) {
            fuel.advance_rates(
                now.duration_since(self.last_update).as_secs_f32(),
                rates,
                1.0,
            );
        }
        if let Some(ammunition) = &mut self.ammunition {
            let elapsed = now.duration_since(self.last_ammo).as_secs_f32();
            ammunition.amount = (ammunition.amount + elapsed / ammunition.config.interval)
                .min(f32::from(ammunition.config.amount));
            self.last_ammo = now;
        }
        self.last_update = now;
    }

    /// Advance the ammunition clock and return Game1048 `c_skill_update_ammunition`
    /// when the client-visible count grows. Firing only emits the Game346 consume
    /// frame, so without this the client's magazine stays empty forever.
    pub fn recover_ammunition(&mut self, now: Instant, block_guid: u64) -> Option<Vec<u8>> {
        let ammunition = self.ammunition.as_mut()?;
        let elapsed = now.duration_since(self.last_ammo).as_secs_f32();
        if elapsed <= 0.0 {
            return None;
        }
        self.last_ammo = now;
        let before = ammunition.amount.floor() as u8;
        ammunition.amount = (ammunition.amount + elapsed / ammunition.config.interval)
            .min(f32::from(ammunition.config.amount));
        let after = ammunition.amount.floor() as u8;
        (after > before).then(|| crate::arena_messages::skill_ammunition(1048, block_guid, after))
    }

    /// Fuel-driven weapons (gatlin, firegun, jet) report their meter through
    /// Game365. The activation frame alone is not enough: while a gatlin keeps
    /// firing the client has to see the tank drain, and an empty tank has to
    /// come back or the weapon looks single-use. Emit only on a meaningful
    /// change so a 30 Hz room tick does not flood the owner.
    pub fn tick_fuel(
        &mut self,
        config: &SkillConfig,
        now: Instant,
        block_guid: u64,
    ) -> Option<Vec<u8>> {
        let rates = config.fuel()?;
        let fuel = self.fuel.as_mut()?;
        let elapsed = now.duration_since(self.last_update).as_secs_f32();
        if elapsed <= 0.0 {
            return None;
        }
        let before_amount = fuel.amount;
        let before_consuming = fuel.consuming;
        fuel.advance_rates(elapsed, rates, 1.0);
        self.last_update = now;
        let changed = fuel.consuming != before_consuming
            || (fuel.amount - before_amount).abs() >= FUEL_SYNC_STEP
            || fuel.amount <= 0.0
            || fuel.amount >= rates.amount;
        changed.then(|| {
            crate::bot_ai::encode_skill_fuel_update_365(
                block_guid,
                fuel.amount,
                u8::from(fuel.consuming),
                1.0,
            )
        })
    }
    pub fn fuel_message(&self, block_guid: u64) -> Option<Vec<u8>> {
        self.fuel.as_ref().map(|fuel| {
            crate::bot_ai::encode_skill_fuel_update_365(
                block_guid,
                fuel.amount,
                u8::from(fuel.consuming),
                1.0,
            )
        })
    }
    pub(crate) fn is_active_jet(&self) -> bool {
        self.config.component() == Some("skill_jet")
            && (self.is_consuming_fuel() || !self.active_force_ids.is_empty())
    }

    pub(crate) fn is_consuming_fuel(&self) -> bool {
        self.fuel.as_ref().is_some_and(|fuel| fuel.consuming)
    }
    pub fn ammunition_message(&self, block_guid: u64) -> Option<Vec<u8>> {
        self.ammunition.as_ref().map(|ammunition| {
            crate::arena_messages::skill_ammunition(
                346,
                block_guid,
                ammunition.amount.floor() as u8,
            )
        })
    }
}


