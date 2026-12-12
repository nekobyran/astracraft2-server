//! Server->client match messages for the arena entry sequence.
//!
//! Only the frames whose field layout is proven in
//! `ReferenceData/stage-entry-20261030/arena-capture-contract-20261030.json`
//! are encoded here: 520 `c_matching_prepare`, 521 `c_matching_start`,
//! 524 `c_matching_ready`, 525 `c_matching_clear`, 528 `c_match_queue` and
//! 532 `c_sync_match_open_status`.
//!
//! 532 carries three independent counted arrays in one body:
//! `match_type:uint16[]`, `match_is_open:uint8[]`, `match_tip:string[]`.
//!
//! 529 `c_match_game_sync(match_type:uint16)` already has its single
//! implementation in `trial_messages::encode_match_game_sync`; it is reused
//! rather than duplicated.

use crate::fields::{self, FieldError};
use crate::wire;

#[path = "arena_mass_center.rs"]
mod mass_center;

/// Game1000 mass floor and the existing vertical-center/inertia approximation.
/// A zero mass makes the client skip the tank physics reset.
pub(crate) const ARENA_TANK_MASS: f32 = 1.0;
pub(crate) const ARENA_TANK_MASS_CENTER: [f32; 3] = [0.0, -3.0, 0.0];
pub(crate) const ARENA_TANK_INERTIA: [f32; 3] = [400.0, 200.0, 400.0];

/// Summed mass of the 38-block recovered reference tank. Used when a blueprint
/// carries block types the combat catalog cannot price: falling back to a
/// unit-mass body makes the client build a near-weightless collision cell that
/// drops through the arena floor.
const ARENA_TANK_REFERENCE_MASS: f32 = 97.0;

/// Game520 `c_matching_prepare { match_type:uint16 }`.
pub fn encode_matching_prepare(match_type: u16) -> Vec<u8> {
    let mut out = message_id(520);
    out.extend(fields::encode_u16(match_type));
    out
}

/// Game521 `c_matching_start { match_type:uint16 }`.
pub fn encode_matching_start(match_type: u16) -> Vec<u8> {
    let mut out = message_id(521);
    out.extend(fields::encode_u16(match_type));
    out
}

/// Game524 `c_matching_ready {}`.
pub fn encode_matching_ready() -> Vec<u8> {
    message_id(524)
}

/// Game1310: the native countdown panel uses the server's finish time.
pub fn encode_prepare_finish_hint(state: u32, finish_time: f64) -> Vec<u8> {
    let mut out = message_id(1310);
    out.extend(fields::encode_u32(state));
    out.extend(fields::encode_f64(finish_time));
    out
}

/// Game1305 starts the native gameplay presentation.
pub fn encode_gameplay_start(finish_time: f64) -> Vec<u8> {
    let mut out = message_id(1305);
    out.extend(fields::encode_f64(finish_time));
    out
}

/// Game525 `c_matching_clear {}`.
pub fn encode_matching_clear() -> Vec<u8> {
    message_id(525)
}

/// Game1336 `c_create_occupy_area { key:string[], position:vector3[] }`.
///
/// The arrays are zipped by the native `energy_occupy` module. The key and
/// position are supplied by the private-server mode policy; the archived
/// scene does not contain a proven original tower coordinate.
pub fn encode_create_occupy_area(
    keys: &[&str],
    positions: &[[f32; 3]],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1336);
    out.extend(fields::encode_uleb32(keys.len()));
    for key in keys {
        out.extend(fields::encode_string(key.as_bytes())?);
    }
    out.extend(fields::encode_uleb32(positions.len()));
    for position in positions {
        out.extend(fields::encode_vector3(*position));
    }
    Ok(out)
}

/// Game1322 `c_occupy_tank_guids { key:string, guids:uint64[] }`.
pub fn encode_occupy_guids(key: &str, guids: &[u64]) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1322);
    out.extend(fields::encode_string(key.as_bytes())?);
    out.extend(fields::encode_uleb32(guids.len()));
    for guid in guids {
        out.extend(fields::encode_u64(*guid));
    }
    Ok(out)
}

/// Game1323 `c_occupy_progress { key, team_id, progress, contend_speed }`.
pub fn encode_occupy_progress(
    key: &str,
    team_id: u64,
    progress: f32,
    contend_speed: f32,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1323);
    out.extend(fields::encode_string(key.as_bytes())?);
    out.extend(fields::encode_u64(team_id));
    out.extend(fields::encode_f32(progress));
    out.extend(fields::encode_f32(contend_speed));
    Ok(out)
}

/// Game1326 `c_occupy_owner { key, team_id }`.
pub fn encode_occupy_owner(key: &str, team_id: u64) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1326);
    out.extend(fields::encode_string(key.as_bytes())?);
    out.extend(fields::encode_u64(team_id));
    Ok(out)
}

/// One Game1325 `team_victory_info` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TeamVictoryInfo {
    pub team_id: u16,
    pub progress: u32,
    pub tower_in_control: u16,
}

/// Game1325 `c_team_victory_info { team_victory_info:array }`.
pub fn encode_team_victory_info(entries: &[TeamVictoryInfo]) -> Vec<u8> {
    let mut out = message_id(1325);
    out.extend(fields::encode_uleb32(entries.len()));
    for entry in entries {
        out.extend(fields::encode_u16(entry.team_id));
        out.extend(fields::encode_u32(entry.progress));
        out.extend(fields::encode_u16(entry.tower_in_control));
    }
    out
}

/// Game1312 `c_team_info_sync { json_data:string }`.
///
/// The native `team_info` module parses
/// `{"1":{"guids":[...entity ids...]},"2":{"guids":[...]}}`; Game1325 rows
/// and Game1326 ownership resolve friend/foe through this roster, so a
/// re-entering client needs it alongside Game500.
///
/// `enemy_title._update_space_ui` reads `data[str(guid)][name]`, so every
/// roster guid also gets a per-guid object with the local player or BotActor
/// name. Numeric guids remain the authoritative membership arrays.
pub fn encode_team_info_sync(
    roster: &[(u8, Vec<u64>)],
    names: &[(u64, &[u8])],
) -> Result<Vec<u8>, FieldError> {
    let names: std::collections::BTreeMap<u64, &[u8]> = names.iter().copied().collect();
    let mut teams = serde_json::Map::new();
    for (team, guids) in roster {
        let mut entries = serde_json::Map::new();
        entries.insert("guids".to_string(), serde_json::json!(guids));
        for guid in guids {
            if let Some(name) = names.get(guid) {
                entries.insert(
                    guid.to_string(),
                    serde_json::json!({ "name": String::from_utf8_lossy(*name) }),
                );
            }
        }
        teams.insert(team.to_string(), serde_json::Value::Object(entries));
    }
    let mut out = message_id(1312);
    out.extend(fields::encode_string(
        serde_json::Value::Object(teams).to_string().as_bytes(),
    )?);
    Ok(out)
}

/// Game671 `c_ranklist_team { rl_id, guids[], ranks[], points[] }`.
///
/// The native lobby preview sends `s_ranklist_query_team` (1703) for the
/// competitive 600 row and keeps `_waiting_mem_info` set until this reply
/// arrives. The private server has no ranked ladder, so the team arrays stay
/// empty; the native handler still clears the wait and rebuilds the panel.
pub fn encode_ranklist_team(rl_id: u32, guids: &[u64], ranks: &[u32], points: &[f32]) -> Vec<u8> {
    let mut out = message_id(671);
    out.extend(fields::encode_u32(rl_id));
    out.extend(fields::encode_uleb32(guids.len()));
    for guid in guids {
        out.extend(fields::encode_u64(*guid));
    }
    out.extend(fields::encode_uleb32(ranks.len()));
    for rank in ranks {
        out.extend(fields::encode_u32(*rank));
    }
    out.extend(fields::encode_uleb32(points.len()));
    for point in points {
        out.extend(fields::encode_f32(*point));
    }
    out
}

/// Game528 `c_match_queue { queue_pos:uint32 }`.
pub fn encode_match_queue(queue_pos: u32) -> Vec<u8> {
    let mut out = message_id(528);
    out.extend(fields::encode_u32(queue_pos));
    out
}

/// One `c_sync_match_open_status` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchOpenEntry {
    pub match_type: u16,
    pub is_open: u8,
    pub tip: Vec<u8>,
}

/// Exact DATA keys recovered from info_match.nxs (2026-10-31).
/// Trial completion does not open a mode before its gameplay exists.
pub fn private_match_entries() -> Vec<MatchOpenEntry> {
    const ORIGINAL_MATCH_TYPES: &[u16] = &[
        100, 101, 102, 103, 200, 201, 202, 300, 301, 400, 401, 402, 500, 501, 502, 503, 504, 505,
        506, 600, 601, 602, 603, 604, 605, 606, 607, 608, 609, 610, 611, 612, 700, 701, 702, 703,
        704, 800, 900, 901, 902, 903, 1000, 1001, 1002, 1003, 1004, 1100, 1101, 1102, 1103, 1104,
        1105, 1106, 1107, 1108, 1109, 1110, 1111, 1112, 1113, 1200, 1201, 1202, 2000, 2001, 2002,
        3001, 3002, 3003, 3004, 3005, 3006, 3007, 3008, 3009, 3010, 3011, 3012, 3013, 3014, 3015,
        3016, 3017, 3018, 3019, 3020, 3021, 3022, 3023, 3024, 3025, 3026, 3027, 3028, 3029, 3030,
        3031, 3032, 3033, 3034, 3035, 3036, 3037, 3038, 3039, 3040, 3041, 3042, 3043, 3044, 3045,
        3046, 3047, 3048, 3049, 3050, 3051, 3052, 3053, 3054, 3055,
    ];
    ORIGINAL_MATCH_TYPES
        .iter()
        .map(|match_type| MatchOpenEntry {
            match_type: *match_type,
            // Private server: every original mode entry is unlocked. A mode
            // without implemented gameplay answers a matching clear instead of
            // dropping the connection.
            is_open: 1,
            // Non-empty native tips are parsed as five date fields by the client.
            tip: Vec::new(),
        })
        .collect()
}

/// `info_match.DATA[id].scene` recovered from the archived script tables:
/// 121 of the 122 modes carry a static `info_scene` key. `3020 party_test`
/// has no scene row in that table and is served without a preview.
const MATCH_SCENE: &[(u16, u16)] = &[
    (100, 197),
    (101, 234),
    (102, 198),
    (103, 197),
    (200, 196),
    (201, 235),
    (202, 199),
    (300, 204),
    (301, 236),
    (400, 203),
    (401, 216),
    (402, 217),
    (500, 212),
    (501, 237),
    (502, 219),
    (503, 12),
    (504, 233),
    (505, 238),
    (506, 239),
    (600, 211),
    (601, 211),
    (602, 243),
    (603, 215),
    (604, 211),
    (605, 200),
    (606, 200),
    (607, 200),
    (608, 200),
    (609, 200),
    (610, 200),
    (611, 211),
    (612, 163),
    (700, 224),
    (701, 226),
    (702, 240),
    (703, 241),
    (704, 224),
    (800, 203),
    (900, 225),
    (901, 229),
    (902, 242),
    (903, 225),
    (1000, 248),
    (1001, 249),
    (1002, 249),
    (1003, 249),
    (1004, 250),
    (1100, 163),
    (1101, 163),
    (1102, 163),
    (1103, 163),
    (1104, 163),
    (1105, 163),
    (1106, 163),
    (1107, 166),
    (1108, 166),
    (1109, 166),
    (1110, 166),
    (1111, 163),
    (1112, 163),
    (1113, 166),
    (1200, 35),
    (1201, 36),
    (1202, 36),
    (2000, 22),
    (2001, 251),
    (2002, 252),
    (3001, 252),
    (3002, 204),
    (3003, 212),
    (3004, 240),
    (3005, 252),
    (3006, 22),
    (3007, 253),
    (3008, 254),
    (3009, 255),
    (3010, 197),
    (3011, 212),
    (3012, 233),
    (3013, 211),
    (3014, 240),
    (3015, 225),
    (3016, 250),
    (3017, 250),
    (3018, 240),
    (3019, 156),
    (3021, 250),
    (3022, 233),
    (3023, 156),
    (3024, 250),
    (3025, 250),
    (3026, 156),
    (3027, 161),
    (3028, 240),
    (3029, 157),
    (3030, 156),
    (3031, 252),
    (3032, 161),
    (3033, 252),
    (3034, 250),
    (3035, 240),
    (3036, 157),
    (3037, 250),
    (3038, 252),
    (3039, 252),
    (3040, 252),
    (3041, 250),
    (3042, 250),
    (3043, 252),
    (3044, 250),
    (3045, 250),
    (3046, 250),
    (3047, 168),
    (3048, 250),
    (3049, 250),
    (3050, 250),
    (3051, 250),
    (3052, 252),
    (3053, 252),
    (3054, 240),
    (3055, 252),
];

/// Native preview scene for one original match type.
pub fn private_match_scene(match_type: u16) -> Option<u16> {
    MATCH_SCENE
        .iter()
        .find(|(id, _)| *id == match_type)
        .map(|(_, scene)| *scene)
}

/// Game532 `c_sync_match_open_status` with the three arrays written in order.
pub fn encode_match_open_status(entries: &[MatchOpenEntry]) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(532);
    out.extend(fields::encode_uleb32(entries.len()));
    for entry in entries {
        out.extend(fields::encode_u16(entry.match_type));
    }
    out.extend(fields::encode_uleb32(entries.len()));
    for entry in entries {
        out.push(entry.is_open);
    }
    out.extend(fields::encode_uleb32(entries.len()));
    for entry in entries {
        out.extend(fields::encode_string(&entry.tip)?);
    }
    Ok(out)
}

/// Game526 `c_match_sync { participate_types:uint32[], match_types:uint32[],
/// finish_counts:uint32[] }`. The native mode preview reads
/// `has_match_type_participated(603)` directly from `participate_types`; the
/// other two arrays are left empty because this server has no finish counts.
pub fn encode_match_sync(
    participate_types: &[u32],
    match_types: &[u32],
    finish_counts: &[u32],
) -> Vec<u8> {
    let mut out = message_id(526);
    for values in [participate_types, match_types, finish_counts] {
        out.extend(fields::encode_uleb32(values.len()));
        for value in values {
            out.extend(fields::encode_u32(*value));
        }
    }
    out
}

/// Game1299 `c_create_repair_kit`.
pub fn encode_create_repair_kit(guid: u64, pos: [f32; 3], rot: [f32; 4], status: u8) -> Vec<u8> {
    let mut out = message_id(1299);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_vector3(pos));
    out.extend(fields::encode_rotation(rot));
    out.push(status);
    out
}

/// Game1306 `c_create_shield_door { guid:uint64, pos:vector3, rot:rotation }`.
///
/// The native scene builds model 182 with a ColBuilder collision from this
/// pose; the body carries no model id of its own. The private server uses it
/// for the 600/604 preparation gate and removes the entity with Game21.
pub fn encode_create_shield_door(guid: u64, pos: [f32; 3], rot: [f32; 4]) -> Vec<u8> {
    let mut out = message_id(1306);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_vector3(pos));
    out.extend(fields::encode_rotation(rot));
    out
}

/// Game206 directly updates the native tank's position and rotation.
pub fn update_pos(guid: u64, pos: [f32; 3], rotation: [f32; 4]) -> Vec<u8> {
    let mut out = message_id(206);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_vector3(pos));
    out.extend(fields::encode_rotation(rotation));
    out
}

/// Game1301 `c_start_repair`.
pub fn encode_start_repair(guid: u64, delay_time: f32) -> Vec<u8> {
    let mut out = message_id(1301);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_f32(delay_time));
    out
}

/// Game1302 `c_cancel_repair`.
pub fn encode_cancel_repair(guid: u64) -> Vec<u8> {
    let mut out = message_id(1302);
    out.extend(fields::encode_u64(guid));
    out
}

/// Game1303 `c_finish_repair`.
pub fn encode_finish_repair(guid: u64) -> Vec<u8> {
    let mut out = message_id(1303);
    out.extend(fields::encode_u64(guid));
    out
}

/// Game1318 `c_sync_repair_kit_status`.
pub fn encode_repair_kit_status(guid: u64, status: u8) -> Vec<u8> {
    let mut out = message_id(1318);
    out.extend(fields::encode_u64(guid));
    out.push(status);
    out
}

/// Game1332 `c_repair_kit_info { repair_infos: repair_icon_data[] }`.
pub fn encode_repair_kit_info(infos: &[(u64, [f32; 3], f32, u8)]) -> Vec<u8> {
    let mut out = message_id(1332);
    out.extend(fields::encode_uleb32(infos.len()));
    for (guid, pos, cooled_time, status) in infos {
        out.extend(fields::encode_u64(*guid));
        out.extend(fields::encode_vector3(*pos));
        out.extend(fields::encode_f32(*cooled_time));
        out.push(*status);
    }
    out
}

/// Game500 `c_game_team_init`.
pub fn encode_game_team_init(match_type: u16, team_id: u32, guids: &[u64]) -> Vec<u8> {
    let mut out = message_id(500);
    out.extend(fields::encode_u16(match_type));
    out.extend(fields::encode_u32(team_id));
    out.extend(fields::encode_uleb32(guids.len()));
    for guid in guids {
        out.extend(fields::encode_u64(*guid));
    }
    out
}

/// Game501 `c_game_team_member_name`.
pub fn encode_game_team_member_name(index: u8, name: &[u8]) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(501);
    out.push(index);
    out.extend(fields::encode_string(name)?);
    Ok(out)
}

/// Game502 `c_game_team_member_hp`.
pub fn encode_game_team_member_hp(index: u8, hp: u16) -> Vec<u8> {
    let mut out = message_id(502);
    out.push(index);
    out.extend(fields::encode_u16(hp));
    out
}

/// Game509 `c_game_team_member_weight`: the teammate HUD's load value.
pub fn encode_game_team_member_weight(index: u8, weight: u32) -> Vec<u8> {
    let mut out = message_id(509);
    out.push(index);
    out.extend(fields::encode_u32(weight));
    out
}

/// Game505 `c_game_team_member_online_state`; 0 is PLAYING.
pub fn encode_game_team_member_online_state(index: u8, state: u8) -> Vec<u8> {
    let mut out = message_id(505);
    out.push(index);
    out.push(state);
    out
}

/// Game503 `c_game_team_member_health_state`; 0 healthy, 1 dead.
pub fn encode_game_team_member_health_state(index: u8, state: u8) -> Vec<u8> {
    let mut out = message_id(503);
    out.push(index);
    out.push(state);
    out
}

/// Game504 `c_game_team_member_pos`.
pub fn encode_game_team_member_pos(index: u8, pos: [f32; 3], dir: f32) -> Vec<u8> {
    let mut out = message_id(504);
    out.push(index);
    out.extend(fields::encode_vector3(pos));
    out.extend(fields::encode_f32(dir));
    out
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoveredBlockWeights {
    base_block_data: std::collections::BTreeMap<u32, RecoveredBlockWeight>,
    #[serde(default)]
    garage_block_overrides:
        std::collections::BTreeMap<u32, std::collections::BTreeMap<u32, RecoveredBlockWeight>>,
}

#[derive(serde::Deserialize)]
struct RecoveredBlockWeight {
    weight: u32,
}

/// Native `block_mgr.weight`: the sum of the selected garage's recovered
/// `info_base_blk_ft_data.weight` rows. This is distinct from physical mass
/// and is what Game509 displays in the teammate load HUD.
pub fn recovered_plan_weight(plan: &crate::trial_messages::BlueprintData) -> u32 {
    static WEIGHTS: std::sync::OnceLock<RecoveredBlockWeights> = std::sync::OnceLock::new();
    let weights = WEIGHTS.get_or_init(|| {
        serde_json::from_slice(include_bytes!("../defaults/combat-runtime-catalog-20261031.json"))
        .expect("embedded combat catalog has a valid weight table")
    });
    let garage = crate::blueprints::garage_mode(plan.id);
    let overrides = weights.garage_block_overrides.get(&garage);
    plan.plan
        .iter()
        .map(|block| {
            overrides
                .and_then(|table| table.get(&block.block_type))
                .or_else(|| weights.base_block_data.get(&block.block_type))
                .map_or(0, |row| row.weight)
        })
        .sum()
}

fn message_id(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("constant original message ID")
}

/// Game208 tank_player_attr, using this room member's current scene pose.
pub fn remote_tank(
    member: &crate::arena::ArenaMember,
    catalog: &crate::arena::combat::CombatCatalog,
) -> Result<Vec<Vec<u8>>, FieldError> {
    let mut out = message_id(208);
    out.extend(fields::encode_u64(member.player.id.get() as u64));
    out.extend(fields::encode_string(member.player.name.as_bytes())?);
    out.extend(fields::encode_vector3(member.snapshot.pos));
    out.extend(fields::encode_rotation(member.snapshot.rotation));
    out.extend(fields::encode_u32(0));
    out.extend([0, 1]);
    Ok(vec![
        out,
        update_tank(
            member,
            plan_mass(catalog, &member.plan),
            crate::trial_messages::TankUpdateSource::Init3,
            catalog,
        )?,
    ])
}

pub fn update_tank(
    member: &crate::arena::ArenaMember,
    mass: f32,
    source: crate::trial_messages::TankUpdateSource,
    catalog: &crate::arena::combat::CombatCatalog,
) -> Result<Vec<u8>, FieldError> {
    update_tank_plan(
        member.player.id.get() as u64,
        &member.plan,
        mass,
        source,
        catalog,
        crate::blueprints::garage_mode(member.plan.id),
    )
}

pub fn update_tank_plan(
    guid: u64,
    plan: &crate::trial_messages::BlueprintData,
    mass: f32,
    source: crate::trial_messages::TankUpdateSource,
    catalog: &crate::arena::combat::CombatCatalog,
    garage_mode: u32,
) -> Result<Vec<u8>, FieldError> {
    let mass = if mass.is_finite() && mass >= ARENA_TANK_MASS {
        mass
    } else {
        ARENA_TANK_MASS
    };
    let mut center = ARENA_TANK_MASS_CENTER;
    match mass_center::centers(catalog, garage_mode, plan) {
        Ok(Some(mass_center)) => {
            let [x, z] = mass_center.horizontal;
            center[0] = x;
            center[2] = z;
            match mass_center.vertical {
                Ok(y) => center[1] = y,
                Err(error) => eprintln!("Game1000 vertical mass center unavailable: {error}"),
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!("Game1000 mass center unavailable: {error}"),
    }
    crate::trial_messages::encode_update_tank(
        guid,
        source,
        plan,
        mass,
        center,
        [
            ARENA_TANK_INERTIA[0] * mass,
            ARENA_TANK_INERTIA[1] * mass,
            ARENA_TANK_INERTIA[2] * mass,
        ],
    )
}

/// Blueprint mass used for Game1000. Falls back to the recovered reference
/// value when a block type is missing from the combat catalog.
pub fn plan_mass(
    combat: &crate::arena::combat::CombatCatalog,
    plan: &crate::trial_messages::BlueprintData,
) -> f32 {
    match combat.total_mass(crate::blueprints::garage_mode(plan.id), plan) {
        Ok(mass) if mass.is_finite() && mass >= ARENA_TANK_MASS => mass,
        _ => ARENA_TANK_REFERENCE_MASS,
    }
}

/// Reuse the Game1000 center calculation on the player's surviving plan.
pub(crate) fn broken_plan_center(
    catalog: &crate::arena::combat::CombatCatalog,
    plan: &crate::trial_messages::BlueprintData,
) -> [f32; 3] {
    let mut center = ARENA_TANK_MASS_CENTER;
    match mass_center::centers(catalog, crate::blueprints::garage_mode(plan.id), plan) {
        Ok(Some(value)) => {
            center[0] = value.horizontal[0];
            center[2] = value.horizontal[1];
            match value.vertical {
                Ok(y) => center[1] = y,
                Err(error) => eprintln!("post-break vertical mass center unavailable: {error}"),
            }
        }
        Ok(None) => {},
        Err(error) => eprintln!("post-break mass center unavailable: {error}"),
    }
    center
}

/// Game1033 `c_cleanup_self`: the scene module's dismantle acknowledgement.
/// The combat module uses the same wire id for its action array; the two
/// modules are active in different scenes, so the client routes this body by
/// scene context.
pub fn cleanup_self(
    player_id: u64,
    mass: f32,
    mass_center: [f32; 3],
    inertia_tensor: [f32; 3],
) -> Vec<u8> {
    let mut out = wire::encode_message_id(1033).expect("constant original message ID");
    out.extend(fields::encode_u64(player_id));
    out.extend(fields::encode_f32(mass));
    out.extend(fields::encode_vector3(mass_center));
    out.extend(fields::encode_vector3(inertia_tensor));
    out
}

/// Game108 is explicitly unsaved in the original IDL.
pub fn physics(player: u64, pose: &crate::client_gameplay::ClientSnapshot) -> Vec<u8> {
    physics_pose(108, player, pose, 1)
}

/// Game108 with an explicit native jitter-buffer interval. The capture squad
/// publishes unsaved poses every second 30 Hz tick, so `sync_interval` is 2
/// and the client interpolates the resulting 15 Hz stream. Entry Game110 and
/// every non-capture room keep interval 1.
pub fn physics_interval(
    player: u64,
    pose: &crate::client_gameplay::ClientSnapshot,
    sync_interval: u8,
) -> Vec<u8> {
    physics_pose(108, player, pose, sync_interval.max(1))
}

/// Game110 `c_sync_physics_data_full`. Same wire layout as 108; the original
/// server sends it once at scene entry so the client starts local simulation
/// from the spawn pose it already rendered.
pub fn physics_full(player: u64, pose: &crate::client_gameplay::ClientSnapshot) -> Vec<u8> {
    physics_pose(110, player, pose, 1)
}

fn physics_pose(
    id: u16,
    player: u64,
    pose: &crate::client_gameplay::ClientSnapshot,
    sync_interval: u8,
) -> Vec<u8> {
    let mut out = message_id(id);
    out.extend(fields::encode_u64(player));
    out.extend(fields::encode_u32(pose.frame_cnt));
    out.extend([sync_interval, 0]); // native sync interval and no rollback
    out.extend(fields::encode_vector3(pose.pos));
    out.extend(fields::encode_rotation(pose.rotation));
    out.extend(fields::encode_vector3(pose.velocity));
    out.extend(fields::encode_vector3(pose.angular_velocity));
    out.extend([pose.grounded, pose.in_contact]);
    out
}

/// Game103 `c_sync_physics_frame_cnt { frame_count }`. The original server
/// emits it alongside the one-second heartbeat.
pub fn physics_frame_cnt(frame: u32) -> Vec<u8> {
    let mut out = message_id(103);
    out.extend(fields::encode_u32(frame));
    out
}

/// Game111's raw flag is negated by the client before setting `enable_client_sync`.
pub fn toggle_simulate(frame: u32, local_sync_enabled: bool) -> Vec<u8> {
    let mut out = message_id(111);
    out.extend(fields::encode_u32(frame));
    out.extend([u8::from(!local_sync_enabled), 1]);
    out
}

/// Game104 `c_sync_kinematic { frame_count, kinematic }`. The IDL describes it
/// as "影响客户端单独模拟，不可以丢包": kinematic=1 hands the hero to the
/// server, 0 gives it back to the native wheel simulation. The original server
/// sends the 0 release right after seeding the owner's pose, so a levitator is
/// never left server-driven (and therefore grounded) on scene entry.
pub fn client_kinematic(frame: u32, kinematic: u8) -> Vec<u8> {
    let mut out = message_id(104);
    out.extend(fields::encode_u32(frame));
    out.push(kinematic);
    out
}

pub fn selected_blueprint(id: u32) -> Vec<u8> {
    let mut out = message_id(1255);
    out.extend(fields::encode_u32(id));
    out
}

/// Game1300 `c_select_combat_blueprint`.
pub fn select_combat_blueprint(modes: &[u32], finish_time: f64) -> Vec<u8> {
    let mut out = message_id(1300);
    out.extend(fields::encode_uleb32(modes.len()));
    for mode in modes {
        out.extend(fields::encode_u32(*mode));
    }
    out.extend(fields::encode_f64(finish_time));
    out
}

pub fn observe_start() -> Vec<u8> {
    let mut out = message_id(1461);
    out.extend([1, 0, 1]);
    out
}

pub fn observe_target(guid: u64, name: &[u8]) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1460);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_string(name)?);
    out.extend([1, 0]);
    Ok(out)
}

pub fn observe_end() -> Vec<u8> {
    message_id(1462)
}

pub fn combat_blueprint_updated() -> Vec<u8> {
    message_id(1602)
}

pub fn editor_close() -> Vec<u8> {
    let mut out = message_id(1017);
    out.push(0);
    out
}

pub fn combat_hp(tank: u64, block: u32, hp: u16) -> Vec<u8> {
    let mut out = message_id(301);
    out.extend(fields::encode_u64(tank));
    out.extend(fields::encode_u32(block));
    out.extend(fields::encode_u16(hp));
    out
}

/// Game302 `c_combat_sync_hp_status`: the native handler
/// (`net/game_server_call_func.c_combat_sync_hp_status`) resolves
/// `tank_ent.block_mgr.get_block_instance(block_hash)` and stores `status` into
/// `block_inst.combat.hp_status`. The recovered status values live in
/// `share/share_const` (`HP_STATUS_FULL=0`, `HP_STATUS_NOT_FULL=1`,
/// `HP_STATUS_DYING=2`); see [`crate::arena::combat::hp_status`].
pub fn combat_hp_status(tank: u64, block: u32, status: u8) -> Vec<u8> {
    let mut out = message_id(302);
    out.extend(fields::encode_u64(tank));
    out.extend(fields::encode_u32(block));
    out.push(status);
    out
}

/// Splits a Game301 body built by [`combat_hp`] back into its fields. Callers
/// use it to pair a status frame with every HP frame already in a tick.
pub fn combat_hp_body_parts(body: &[u8]) -> Option<(u64, u32, u16)> {
    let (id, used) = wire::decode_message_id(body)?;
    if id != 301 || body.len() != used + 14 {
        return None;
    }
    let fields = &body[used..];
    let tank = u64::from_be_bytes(fields[0..8].try_into().ok()?);
    let block = u32::from_be_bytes(fields[8..12].try_into().ok()?);
    let hp = u16::from_be_bytes(fields[12..14].try_into().ok()?);
    Some((tank, block, hp))
}

/// Caller-supplied Game1042 fields.  The pose and action-specific extra_args
/// must come from a validated launch; this type does not infer their semantics.
pub struct EmitterCreate<'a> {
    pub guid: u64,
    pub owner_id: u64,
    pub weapon_id: u64,
    pub weapon_type: u32,
    pub skin_type: u32,
    pub action_type_id: &'a [u8],
    pub combat_type: i16,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub extra_args: &'a [u8],
}

/// Game1042 `c_create_emitter`, in the order and widths of the recovered IDL.
pub fn create_emitter(emitter: &EmitterCreate<'_>) -> Result<Vec<u8>, fields::FieldError> {
    let mut out = message_id(1042);
    out.extend(fields::encode_u64(emitter.guid));
    out.extend(fields::encode_u64(emitter.owner_id));
    out.extend(fields::encode_u64(emitter.weapon_id));
    out.extend(fields::encode_u32(emitter.weapon_type));
    out.extend(fields::encode_u32(emitter.skin_type));
    out.extend(fields::encode_string(emitter.action_type_id)?);
    out.extend(fields::encode_i16(emitter.combat_type));
    out.extend(fields::encode_vector3(emitter.pos));
    out.extend(fields::encode_rotation(emitter.rot));
    out.extend(fields::encode_bytes(emitter.extra_args)?);
    Ok(out)
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum EmitterDestroyReason {
    Removed = 0,
    SelfBomb = 1,
    Hit = 2,
}

/// Game510 `c_del_emitter`, with the reason consumed by the native emitter.
pub fn delete_emitter(guid: u64, weapon_type: u32, reason: EmitterDestroyReason) -> Vec<u8> {
    let mut out = message_id(510);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_u32(weapon_type));
    out.push(reason as u8);
    out
}

/// Game1037 `c_missile_fire`: the native handler
/// (`xgame/system/bullet_missile.on_missile_fire`) resolves the player and the
/// launcher block entity, takes the skin from the weapon entity, and calls
/// `scene.create_bullet_missile`. Observers therefore build the missile body
/// from this frame; without it only the HP settlement is visible.
#[allow(clippy::too_many_arguments)]
pub fn missile_fire(
    player: u64,
    bullet: u64,
    weapon: u64,
    weapon_type: u32,
    action: &[u8],
    pos: [f32; 3],
    rot: [f32; 4],
    action_obj: &[u8],
) -> Result<Vec<u8>, fields::FieldError> {
    let mut out = crate::wire::encode_message_id(1037).expect("original message ID");
    out.extend(fields::encode_u64(player));
    out.extend(fields::encode_u64(bullet));
    out.extend(fields::encode_u64(weapon));
    out.extend(fields::encode_u64(u64::from(weapon_type)));
    out.extend(fields::encode_string(action)?);
    out.extend(fields::encode_vector3(pos));
    out.extend(fields::encode_rotation(rot));
    out.extend(fields::encode_bytes(action_obj)?);
    Ok(out)
}

/// Game377 `c_missile_enter_aoi`: the missile crosses into the observer's AOI.
///
/// Field order and widths are the IDL order proven by the s4 capture
                                                                             /// player/bullet ids, the launcher block GUID, the launcher block type, the
/// `action_obj_str` envelope (same MsgPack shape as Game1038), the spawn pose,
/// then the launcher skin and the team-collision slot.
pub fn missile_enter_aoi(
    player: u64,
    bullet: u64,
    weapon: u64,
    weapon_type: u32,
    action_obj: &[u8],
    pos: [f32; 3],
    rot: [f32; 4],
    skin_type: u32,
    team_collision_id: u32,
) -> Result<Vec<u8>, fields::FieldError> {
    let mut out = message_id(377);
    out.extend(fields::encode_u64(player));
    out.extend(fields::encode_u64(bullet));
    out.extend(fields::encode_u64(weapon));
    out.extend(fields::encode_u64(u64::from(weapon_type)));
    out.extend(fields::encode_bytes(action_obj)?);
    out.extend(fields::encode_vector3(pos));
    out.extend(fields::encode_rotation(rot));
    out.extend(fields::encode_u32(skin_type));
    out.extend(fields::encode_u32(team_collision_id));
    Ok(out)
}

/// Game1039 `c_missile_out_aoi`: `xgame/system/bullet_missile.missile_out_aoi`
/// destroys the missile entity and, when `is_dead`, plays the explosion sound.
pub fn missile_out_aoi(bullet: u64, is_dead: bool) -> Vec<u8> {
    let mut out = message_id(1039);
    out.extend(fields::encode_u64(bullet));
    out.push(u8::from(is_dead));
    out
}

/// Game1038 `c_combat_action`: the observer copy of one client2game Game1033
/// `s_combat_action` record. `xgame/system/combat.perform_combat_action` feeds
/// the same eight positional fields into `module.action.perform_action`.
///
/// Position sfx data reads `pos`, `dir` and `skin_type` from its MsgPack map
/// (`xgame/combat/atms/sfx._get_rot_and_pos_from_data`). The official s4 frames
/// for `sfx_410003` carry all three keys. A detached 1038 record can lack the
/// externally resolved `pos`; fill that one key from `extra_args.pos` when the
/// existing sfx data already carries `dir`.
pub fn combat_action(
    record: &crate::arena::combat::ActionRecord,
) -> Result<Vec<u8>, fields::FieldError> {
    let data = sfx_action_data(record);
    let mut out = message_id(1038);
    out.extend(fields::encode_string(&record.action_type)?);
    out.extend(fields::encode_u64(record.attacker));
    out.extend(fields::encode_u64(record.block_guid));
    out.extend(fields::encode_u64(record.emit_guid));
    out.extend(fields::encode_u64(record.target));
    out.extend(fields::encode_u32(record.session));
    out.extend(fields::encode_bytes(&record.extra_args)?);
    out.extend(fields::encode_bytes(&data)?);
    Ok(out)
}

/// The collision values already settled by the room's authoritative munition.
pub(crate) struct BombProjectorImpact {
    pub attacker: u64,
    pub block: u64,
    pub emitter: u64,
    pub weapon_type: u32,
    pub skin_type: u32,
    pub point: [f32; 3],
    pub normal: [f32; 3],
    pub target: Option<(u64, u32)>,
}

/// Observer-only impact presentation for a real 410x collision.
pub(crate) fn bomb_projector_impact_actions(
    impact: &BombProjectorImpact,
) -> Result<[Vec<u8>; 2], fields::FieldError> {
    fn vector(value: [f32; 3]) -> rmpv::Value {
        rmpv::Value::Map(vec![
            ("custom_packb_type".into(), "vector".into()),
            (
                "value".into(),
                rmpv::Value::Array(
                    value
                        .into_iter()
                        .map(|axis| rmpv::Value::F64(f64::from(axis)))
                        .collect(),
                ),
            ),
        ])
    }

    fn pack(fields: Vec<(rmpv::Value, rmpv::Value)>) -> Vec<u8> {
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, &rmpv::Value::Map(fields))
            .expect("writing MsgPack to Vec cannot fail");
        bytes
    }

    let mut extra = vec![
        ("weapon_type".into(), impact.weapon_type.into()),
        ("skin_type".into(), impact.skin_type.into()),
        ("hit_pos".into(), vector(impact.point)),
        ("hit_normal".into(), vector(impact.normal)),
    ];
    if let Some((_, block_hash)) = impact.target {
        extra.push(("tgt_block_hash".into(), block_hash.into()));
    }
    // The owner's native 1020 has its own session. These two observer actions
    // share an independent, nonzero per-emitter session instead of inventing
    // an association with the owner's muzzle action.
    let session = (impact.emitter % u64::from(u32::MAX)) as u32 + 1;
    let mut action = crate::arena::combat::ActionRecord {
        action_type: b"sfx_410003".to_vec(),
        attacker: impact.attacker,
        block_guid: impact.block,
        emit_guid: impact.emitter,
        target: impact.target.map_or(0, |(target, _)| target),
        session,
        extra_args: pack(extra),
        data: pack(vec![
            ("pos".into(), vector(impact.point)),
            // This action's configured external dir_y is +Y, independently of
            // the actual impact normal retained in extra_args.
            ("dir".into(), vector([0.0, 1.0, 0.0])),
            ("skin_type".into(), impact.skin_type.into()),
        ]),
    };
    let sfx = combat_action(&action)?;
    action.action_type = b"sound_410001".to_vec();
    action.data = pack(vec![
        ("pos".into(), vector(impact.point)),
        ("skin_type".into(), impact.skin_type.into()),
    ]);
    Ok([sfx, combat_action(&action)?])
}

fn sfx_action_data(record: &crate::arena::combat::ActionRecord) -> Vec<u8> {
    if !record.action_type.starts_with(b"sfx_") {
        return record.data.clone();
    }
    let mut data_reader = record.data.as_slice();
    let data = rmpv::decode::read_value(&mut data_reader).expect("validated 1033 data MsgPack");
    let rmpv::Value::Map(mut data_fields) = data else {
        return record.data.clone();
    };
    let has_dir = data_fields
        .iter()
        .any(|(key, _)| key.as_str() == Some("dir"));
    let has_pos = data_fields
        .iter()
        .any(|(key, _)| key.as_str() == Some("pos"));
    if !has_dir || has_pos {
        return record.data.clone();
    }
    let mut extra_reader = record.extra_args.as_slice();
    let extra =
        rmpv::decode::read_value(&mut extra_reader).expect("validated 1033 extra_args MsgPack");
    let Some(pos) = extra
        .as_map()
        .and_then(|fields| fields.iter().find(|(key, _)| key.as_str() == Some("pos")))
        .map(|(_, value)| value.clone())
    else {
        return record.data.clone();
    };
    data_fields.insert(0, (rmpv::Value::String("pos".into()), pos));
    let mut encoded = Vec::new();
    rmpv::encode::write_value(&mut encoded, &rmpv::Value::Map(data_fields))
        .expect("writing MsgPack to Vec cannot fail");
    encoded
}

/// Game1030 `c_tank_hero_damage`: the victim's own "被攻击" presentation. The
/// native handler is `net/game_server_call_func.c_tank_hero_damage`, which only
/// emits `events.hero_damage(attacker_id, source_type, attacker_pos)`.
pub fn hero_damage(attacker: u64, source_type: u16, attacker_pos: [f32; 3]) -> Vec<u8> {
    let mut out = message_id(1030);
    out.extend(fields::encode_u64(attacker));
    out.extend(fields::encode_u16(source_type));
    out.extend(fields::encode_vector3(attacker_pos));
    out
}

/// Uses the same private-server mass approximation as the existing Game1000 path.
pub fn block_destroy(tank: u64, block: u32, mass: f32) -> Vec<u8> {
    block_destroy_with_center(tank, block, mass, ARENA_TANK_MASS_CENTER)
}

pub(crate) fn block_destroy_with_center(
    tank: u64,
    block: u32,
    mass: f32,
    center: [f32; 3],
) -> Vec<u8> {
    let mut out = message_id(1021);
    out.extend(fields::encode_u64(tank));
    out.extend(fields::encode_u32(block));
    out.extend(fields::encode_f32(mass));
    out.extend(fields::encode_vector3(center));
    out.extend(fields::encode_vector3(
        ARENA_TANK_INERTIA.map(|value| value * mass),
    ));
    out
}

/// Game1022 `c_block_drop`: the debris presentation for a block that left the
/// tank. The native handler (`xgame/system/tank_update.nxs` `block_drop`) only
/// plays a drop sound, emits the `block_drop` event and schedules the same
/// `tank_update_finish` timer as `block_destroy`. Its drop event causes
/// `isolated_block` to remove each listed instance and may spawn debris.
pub fn block_drop(
    tank: u64,
    block: u32,
    action_type: &[u8],
    hit_core: u8,
    mass: f32,
) -> Result<Vec<u8>, FieldError> {
    block_drop_with_center(tank, &[block], action_type, hit_core, mass, ARENA_TANK_MASS_CENTER)
}

pub(crate) fn block_drop_with_center(
    tank: u64,
    blocks: &[u32],
    action_type: &[u8],
    hit_core: u8,
    mass: f32,
    center: [f32; 3],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1022);
    out.extend(fields::encode_u64(tank));
    out.extend(fields::encode_uleb32(blocks.len()));
    for &block in blocks {
        out.extend(fields::encode_u32(block));
    }
    out.extend(fields::encode_string(action_type)?);
    out.push(hit_core);
    out.extend(fields::encode_f32(mass));
    out.extend(fields::encode_vector3(center));
    out.extend(fields::encode_vector3(
        ARENA_TANK_INERTIA.map(|value| value * mass),
    ));
    Ok(out)
}

/// Game1020 creates a native projectile on observers from the actual weapon entity.
///
/// The s3/s4 official captures contain no Game1020 broadcast, so the coordinate
/// space of `relative_pos` is not established. Keep the prior zero value rather
/// than inventing an entity-relative offset.
pub fn projectile_fire(
    player: u64,
    weapon_type: u32,
    action: &str,
    weapon: u64,
    position: [f32; 3],
    impulse: [f32; 3],
) -> Result<Vec<u8>, fields::FieldError> {
    let mut out = crate::wire::encode_message_id(1020).expect("original message ID");
    out.extend(fields::encode_u64(player));
    out.extend(fields::encode_u64(u64::from(weapon_type)));
    out.extend(fields::encode_string(action.as_bytes())?);
    out.extend(fields::encode_u64(weapon));
    out.extend(fields::encode_vector3([0.0; 3]));
    out.extend(fields::encode_vector3(position));
    out.extend(fields::encode_vector3(impulse));
    Ok(out)
}

pub fn normal_fire(player: u64, firing: u8) -> Vec<u8> {
    let mut out = message_id(1028);
    out.extend(fields::encode_u64(player));
    out.push(firing);
    out
}

/// Game363 changes the weapon's native presentation state on each client.
pub fn weapon_using_state(block: u64, state: u8) -> Vec<u8> {
    let mut out = message_id(363);
    out.extend(fields::encode_u64(block));
    out.push(state);
    out
}

/// Game323 `c_combat_sync_buff_player { guid:uint64, type_ids:uint32[] }`.
///
/// `share_protocol/game2client.nxs` declares `type_ids` as a `uint32` array;
/// the official s4 trace body proves the width: one 13-byte frame
/// `guid=0x00000000c7b036a7, count=1, type=0x00002b16 (11030)`. `net/
/// game_server_call_func.nxs` forwards it to `buff.sync(guid, types)`, so this
/// is the entry-time snapshot of one tank's active Buff ids.
pub fn combat_sync_buff_player(guid: u64, type_ids: &[u32]) -> Vec<u8> {
    let mut out = message_id(323);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_uleb32(type_ids.len()));
    for type_id in type_ids {
        out.extend(fields::encode_u32(*type_id));
    }
    out
}

/// Game360 `c_update_skill_plan { player_guid:uint64, skill_plan:skill_button[],
/// update_on_damage:uint8, only_core_left:uint8 }`.
///
/// `skill_button` is the same nested struct `c_update_tank` serializes:
/// `{ index:uint8, block_positions:vector3[], btn_props:float[],
/// key_index:uint8 }`. The official s4 frames only carry the empty array
/// (`count=0, update_on_damage=1, only_core_left=0`), so the element layout is
/// taken from the IDL instead of guessed from that sample.
pub fn update_skill_plan(
    player_guid: u64,
    skill_plan: &[crate::trial_messages::SkillButton],
    update_on_damage: u8,
    only_core_left: u8,
) -> Vec<u8> {
    let mut out = message_id(360);
    out.extend(fields::encode_u64(player_guid));
    out.extend(fields::encode_uleb32(skill_plan.len()));
    for button in skill_plan {
        out.push(button.index);
        out.extend(fields::encode_uleb32(button.block_positions.len()));
        for position in &button.block_positions {
            out.extend(fields::encode_vector3(*position));
        }
        out.extend(fields::encode_uleb32(button.btn_props.len()));
        for prop in &button.btn_props {
            out.extend(fields::encode_f32(*prop));
        }
        out.push(button.key_index);
    }
    out.push(update_on_damage);
    out.push(only_core_left);
    out
}

/// Game371 `c_skill_ult_ready_state_sync { guid:uint64, blocks:uint64[],
/// is_ready:uint8 }`.
///
/// The s4 bodies prove a ULEB-counted uint64 GUID array: `18` bytes for one
/// block (`guid, count=1, block=0x102d4943d14d8006, is_ready=0`) and `10`
/// bytes for the empty list. `net/game_server_call_func.nxs` looks every block
/// up as `weapon_ult` and calls `update_ready_state`, so this is the tank's
/// ultimate-button block set plus its single readiness flag.
pub fn skill_ult_ready_state_sync(guid: u64, blocks: &[u64], is_ready: u8) -> Vec<u8> {
    let mut out = message_id(371);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_uleb32(blocks.len()));
    for block in blocks {
        out.extend(fields::encode_u64(*block));
    }
    out.push(is_ready);
    out
}

/// Game379 `c_weapon_cd_state { player_id:uint64, block_id:uint64,
/// in_cd:uint8 }`. The s4 downlink has 110 of these and every one carries
/// `in_cd=0`, right around a cooldown/cadence end; the field order is the
/// client IDL's.
pub fn weapon_cd_state(player_id: u64, block_id: u64, in_cd: u8) -> Vec<u8> {
    let mut out = message_id(379);
    out.extend(fields::encode_u64(player_id));
    out.extend(fields::encode_u64(block_id));
    out.push(in_cd);
    out
}

/// Game390 `c_add_server_continuous_force { force_id:uint32, dir:vector3,
/// pos:vector3, decrease_rate:int32, lasting_frame:uint32 }`.
/// `xgame/system/input_sync.nxs:on_add_server_continuous_force` applies the
/// force to the recipient's local tank and replies with Game1039. `dir` is the
/// force vector, including magnitude. `lasting_frame` is the window length.
pub fn add_server_continuous_force(
    force_id: u32,
    direction: [f32; 3],
    position: [f32; 3],
    decrease_rate: i32,
    lasting_frame: u32,
) -> Vec<u8> {
    let mut out = message_id(390);
    out.extend(fields::encode_u32(force_id));
    out.extend(fields::encode_vector3(direction));
    out.extend(fields::encode_vector3(position));
    out.extend(fields::encode_i32(decrease_rate));
    out.extend(fields::encode_u32(lasting_frame));
    out
}

/// Game391 `c_del_server_continuous_force { force_id:uint32,
/// old_frame_end:uint32, frame_end:uint32 }`. These are the previous and new
/// end frames of the recipient's local force window.
pub fn del_server_continuous_force(force_id: u32, old_frame_end: u32, frame_end: u32) -> Vec<u8> {
    let mut out = message_id(391);
    out.extend(fields::encode_u32(force_id));
    out.extend(fields::encode_u32(old_frame_end));
    out.extend(fields::encode_u32(frame_end));
    out
}

/// Game392 `c_sync_server_continuous_force { force_id:uint32, dir:vector3,
/// pos:vector3, decrease_rate:int32, frame_begin:uint32, frame_end:uint32 }`.
///
/// Same window as Game390 but with both frame bounds instead of
/// `lasting_frame`; `xgame/system/input_sync.nxs:on_sync_server_continuous_force`
/// re-applies a force that is still running, e.g. when a tank re-enters the
/// scene. s4 produced no sample, so the 40-byte body follows the IDL order
/// untouched.
pub fn sync_server_continuous_force(
    force_id: u32,
    direction: [f32; 3],
    position: [f32; 3],
    decrease_rate: i32,
    frame_begin: u32,
    frame_end: u32,
) -> Vec<u8> {
    let mut out = message_id(392);
    out.extend(fields::encode_u32(force_id));
    out.extend(fields::encode_vector3(direction));
    out.extend(fields::encode_vector3(position));
    out.extend(fields::encode_i32(decrease_rate));
    out.extend(fields::encode_u32(frame_begin));
    out.extend(fields::encode_u32(frame_end));
    out
}

/// Game1213 `c_melee_weapon_state { guid:uint64, state:uint64 }`.
///
/// The IDL types `state` as `uint64` and the s4 bodies agree (16 bytes per
/// frame). `net/game_server_call_func.nxs` hands it to
/// `weapon_melee.set_state`: `1` enters the melee swing, `0` ends it.
pub fn melee_weapon_state(guid: u64, state: u64) -> Vec<u8> {
    let mut out = message_id(1213);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_u64(state));
    out
}

/// Game1215 `c_weapon_state_sync { block_guid:uint64, state_data_str:string }`.
/// Native `xgame/system/skill.nxs:weapon_state_sync` parses the string as JSON
/// and forwards it to both `weapon.sync_weapon_state` and the local skill's
/// `_sync_skill_state`; it is a separate channel from Game363's `using_state`.
pub fn weapon_state_sync(block: u64, state_data: &[u8]) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1215);
    out.extend(fields::encode_u64(block));
    out.extend(fields::encode_string(state_data)?);
    Ok(out)
}

/// Game378 `c_player_jump`. Native observers index the blueprint by the packed
/// grid position; native `1025 s_input_sync.jump_block_ids` also carries these
/// packed positions even though its field name says IDs.
/// When `use_all_legs` is set, the native leg module enumerates every leg from
/// `all_legs_block_ent` itself, so an empty hash list is the expected body.
pub fn player_jump(player: u64, use_all_legs: u8, block_hashs: &[u32]) -> Vec<u8> {
    let mut out = message_id(378);
    out.extend(fields::encode_u64(player));
    out.push(u8::from(use_all_legs != 0));
    out.extend(fields::encode_uleb32(block_hashs.len()));
    for block_hash in block_hashs {
        out.extend(fields::encode_u64(u64::from(*block_hash)));
    }
    out
}

/// Game346 `c_skill_consume_ammunition` and Game1048
/// `c_skill_update_ammunition` share this body. The native client assigns
/// `ammunition_amount` as the remaining count, then restarts recovery when it
/// is below the configured maximum.
pub fn skill_ammunition(id: u16, block: u64, amount: u8) -> Vec<u8> {
    let mut out = message_id(id);
    out.extend(fields::encode_u64(block));
    out.push(amount);
    out
}

/// Game1044 `c_skill_cd_start { block_id:uint64, cd_time:float }`. Direct
/// placement skills (ice wall/projection/builder) never pass through 3041, so
/// this is the only frame that starts their client-side cooldown.
pub fn skill_cd_start(block: u64, cd: f32) -> Vec<u8> {
    let mut out = message_id(1044);
    out.extend(fields::encode_u64(block));
    out.extend(fields::encode_f32(if cd.is_finite() && cd > 0.0 {
        cd
    } else {
        0.0
    }));
    out
}

/// Game1046 `c_skill_fail { block_guid:uint64 }`.
pub fn skill_fail(block: u64) -> Vec<u8> {
    let mut out = message_id(1046);
    out.extend(fields::encode_u64(block));
    out
}

/// Game1047 `c_skill_success { block_guid:uint64 }`, owner-facing.
pub fn skill_success(block: u64) -> Vec<u8> {
    let mut out = message_id(1047);
    out.extend(fields::encode_u64(block));
    out
}

/// Game366 `c_skill_othr_ply_pfm_succ { block_id:uint64 }`, observer-facing.
pub fn skill_other_success(block: u64) -> Vec<u8> {
    let mut out = message_id(366);
    out.extend(fields::encode_u64(block));
    out
}

pub fn delete_entity(player: u64) -> Vec<u8> {
    let mut out = message_id(21);
    out.extend(fields::encode_u64(player));
    out
}

/// Game396 `c_create_summon { summon_guid:uint64, owner_guid:uint64,
/// weapon_type:uint32, skin_type:uint32, summon_id:uint32, cur_hp:float,
/// pos:vector3, rot:rotation }`. The scene's `create_summon` builds the model
/// from `info_summon.DATA[summon_id]` and sets `hp = cur_hp`, so placed objects
/// (ice wall icicles) exist only when this body reaches the client.
pub fn create_summon(
    summon_guid: u64,
    owner_guid: u64,
    weapon_type: u32,
    skin_type: u32,
    summon_id: u32,
    cur_hp: f32,
    pos: [f32; 3],
    rot: [f32; 4],
) -> Vec<u8> {
    let mut out = message_id(396);
    out.extend(fields::encode_u64(summon_guid));
    out.extend(fields::encode_u64(owner_guid));
    out.extend(fields::encode_u32(weapon_type));
    out.extend(fields::encode_u32(skin_type));
    out.extend(fields::encode_u32(summon_id));
    out.extend(fields::encode_f32(if cur_hp.is_finite() {
        cur_hp
    } else {
        0.0
    }));
    out.extend(fields::encode_vector3(pos));
    out.extend(fields::encode_rotation(rot));
    out
}

/// Game397 `c_del_summon { summon_id:uint64, is_dead:uint8 }`. The body names
/// the summon GUID, not the `info_summon` row id.
pub fn delete_summon(summon_guid: u64, is_dead: bool) -> Vec<u8> {
    let mut out = message_id(397);
    out.extend(fields::encode_u64(summon_guid));
    out.push(u8::from(is_dead));
    out
}

/// Game406 `c_sync_hostile_relation_summon { guid:uint64, is_hostile:uint8 }`.
/// The client reuses one summon model for both teams; this frame tells the
/// receiving client whether the placed object is hostile to its own tank.
pub fn sync_hostile_summon(guid: u64, is_hostile: bool) -> Vec<u8> {
    let mut out = message_id(406);
    out.extend(fields::encode_u64(guid));
    out.push(u8::from(is_hostile));
    out
}

/// Game2051 `c_play_trumpet_sound { guid:uint64, play_sound_id:uint32,
/// block_id:uint64, sfx_sound_type:uint32 }`. The sound id and sound type
/// come from the lobby-item row selected by the block's trumpet setting.
/// The receiving client obtains the block skin separately for its effect.
pub fn encode_play_trumpet_sound(
    guid: u64,
    play_sound_id: u32,
    block_id: u64,
    sfx_sound_type: u32,
) -> Vec<u8> {
    let mut out = message_id(2051);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_u32(play_sound_id));
    out.extend(fields::encode_u64(block_id));
    out.extend(fields::encode_u32(sfx_sound_type));
    out
}

/// Game2052 `c_stop_trumpet_sound { guid:uint64, stop_sound_id:uint32,
/// block_id:uint64 }`. The stop id is the same sound id used by 2051.
pub fn encode_stop_trumpet_sound(guid: u64, stop_sound_id: u32, block_id: u64) -> Vec<u8> {
    let mut out = message_id(2052);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_u32(stop_sound_id));
    out.extend(fields::encode_u64(block_id));
    out
}

/// Game405 `c_space_beacon_state { guid:uint64, create_time:float,
/// sync_time:float }`.
pub fn encode_space_beacon_state(guid: u64, create_time: f32, sync_time: f32) -> Vec<u8> {
    let mut out = message_id(405);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_f32(create_time));
    out.extend(fields::encode_f32(sync_time));
    out
}

/// Game382 `c_detector_find_target { target_guid:uint64, owner_guid:uint64,
/// detector_guid:uint64, weapon_type:uint32, skin_type:uint32,
/// on_enter_sight:uint8 }`.
pub fn encode_detector_find_target(
    target_guid: u64,
    owner_guid: u64,
    detector_guid: u64,
    weapon_type: u32,
    skin_type: u32,
    on_enter_sight: bool,
) -> Vec<u8> {
    let mut out = message_id(382);
    out.extend(fields::encode_u64(target_guid));
    out.extend(fields::encode_u64(owner_guid));
    out.extend(fields::encode_u64(detector_guid));
    out.extend(fields::encode_u32(weapon_type));
    out.extend(fields::encode_u32(skin_type));
    out.push(u8::from(on_enter_sight));
    out
}

/// Game383 `c_clear_detector_spot { target_guid:uint64, owner_guid:uint64,
/// detector_guid:uint64 }`.
pub fn encode_clear_detector_spot(
    target_guid: u64,
    owner_guid: u64,
    detector_guid: u64,
) -> Vec<u8> {
    let mut out = message_id(383);
    out.extend(fields::encode_u64(target_guid));
    out.extend(fields::encode_u64(owner_guid));
    out.extend(fields::encode_u64(detector_guid));
    out
}

/// Game387 `c_sync_race_magnet_data { sync_type:uint8, src_block_ids:uint64[],
/// dst_tank_ids:uint64[] }`. `sync_type=1` creates the link, `2` clears it with
/// an empty `dst_tank_ids`. The counted arrays use the same ULEB count as the
/// other original arrays.
pub fn encode_race_magnet_data(
    sync_type: u8,
    src_block_ids: &[u64],
    dst_tank_ids: &[u64],
) -> Vec<u8> {
    let mut out = message_id(387);
    out.push(sync_type);
    out.extend(fields::encode_uleb32(src_block_ids.len()));
    for guid in src_block_ids {
        out.extend(fields::encode_u64(*guid));
    }
    out.extend(fields::encode_uleb32(dst_tank_ids.len()));
    for guid in dst_tank_ids {
        out.extend(fields::encode_u64(*guid));
    }
    out
}

/// Game516 `c_sync_ejection_state { guid:uint64, state:uint8 }`.
pub fn sync_ejection_state(guid: u64, state: u8) -> Vec<u8> {
    let mut out = message_id(516);
    out.extend(fields::encode_u64(guid));
    out.push(state);
    out
}

/// Game303 `c_combat_sync_shield { tank_guid:uint64, block_hash:uint32,
/// shield_enable:uint8, shield_status:float }`.
pub fn combat_sync_shield(tank: u64, block_hash: u32, enable: bool, status: f32) -> Vec<u8> {
    let mut out = message_id(303);
    out.extend(fields::encode_u64(tank));
    out.extend(fields::encode_u32(block_hash));
    out.push(u8::from(enable));
    out.extend(fields::encode_f32(status));
    out
}

/// Game376 `c_combat_sync_melee { tank_guid:uint64, block_hash:uint32,
/// melee_enable:uint8 }`. The native melee/drill component switches its
/// observer-visible cutting state through this frame; the player's own client
/// already ran the local 3041 animation.
pub fn combat_sync_melee(tank: u64, block_hash: u32, enable: bool) -> Vec<u8> {
    let mut out = message_id(376);
    out.extend(fields::encode_u64(tank));
    out.extend(fields::encode_u32(block_hash));
    out.push(u8::from(enable));
    out
}

/// Game2162 updates the native gravity gun's controlled target list.
pub fn gravity_gun_targets(tank: u64, block: u64, targets: &[u64]) -> Vec<u8> {
    let mut out = message_id(2162);
    out.extend(fields::encode_u64(tank));
    out.extend(fields::encode_u64(block));
    out.extend(fields::encode_uleb32(targets.len()));
    for &target in targets {
        out.extend(fields::encode_u64(target));
    }
    out
}

/// Game2170 `c_gravity_gun_shoot { tank_guid:uint64, block_guid:uint64 }`.
pub fn gravity_gun_shoot(tank: u64, block: u64) -> Vec<u8> {
    let mut out = message_id(2170);
    out.extend(fields::encode_u64(tank));
    out.extend(fields::encode_u64(block));
    out
}

/// Game1040 `c_aim_threat_player { source_id:uint64, weapon_id:uint64,
/// begin:uint8 }`. Game3035 is the tracker module's outbound request; the
/// aimed client uses this body to raise or clear its lock warning.
pub fn aim_threat_player(source: u64, weapon: u64, begin: u8) -> Vec<u8> {
    let mut out = message_id(1040);
    out.extend(fields::encode_u64(source));
    out.extend(fields::encode_u64(weapon));
    out.push(u8::from(begin != 0));
    out
}

/// Game540 `c_create_robot { info:robot_attr, painting_plans:painting_data[] }`.
/// `master_guid` non-zero makes the scene call `init_subordinate_robot` and
/// register the entity in `module.projection_tank`; `phantom=0` gives it the
/// real tank collision group used by the deployed turret.
#[allow(clippy::too_many_arguments)]
pub fn create_robot(
    guid: u64,
    name: &[u8],
    type_id: u32,
    pos: [f32; 3],
    rot: [f32; 4],
    master_guid: u64,
    team_id: u32,
    col_id: u32,
    phantom: bool,
    skin_type: u64,
    ctrl_type: u8,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(540);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_string(name)?);
    out.extend(fields::encode_u32(type_id));
    out.extend(fields::encode_vector3(pos));
    out.extend(fields::encode_rotation(rot));
    out.extend(fields::encode_u64(0)); // npc_id: player-robot initialization
    out.extend(fields::encode_u64(master_guid));
    out.extend(fields::encode_u32(team_id));
    out.push(u8::from(phantom));
    out.extend(fields::encode_u64(skin_type));
    out.extend(fields::encode_u32(col_id));
    out.push(1); // enable_master
    out.push(1); // enable_team
    out.push(ctrl_type);
    out.extend(fields::encode_uleb32(0)); // painting_plans
    Ok(out)
}

/// Game1620 `c_create_build_block { block_guid:uint64, coord:vector3,
/// rotation:rotation, block_type:uint8, player_guid:uint64 }`. The builder
/// system registers the collider and plays the create SFX from this body.
pub fn create_build_block(
    block_guid: u64,
    coord: [f32; 3],
    rotation: [f32; 4],
    block_type: u8,
    player_guid: u64,
) -> Vec<u8> {
    let mut out = message_id(1620);
    out.extend(fields::encode_u64(block_guid));
    out.extend(fields::encode_vector3(coord));
    out.extend(fields::encode_rotation(rotation));
    out.push(block_type);
    out.extend(fields::encode_u64(player_guid));
    out
}

/// Game1622 `c_del_build_block { block_guid:uint64, block_hash:uint64,
/// is_destroyed:uint8 }`. The native builder unregisters the cell from
/// `block_hash` and destroys the entity named by `block_guid`.
pub fn delete_build_block(block_guid: u64, block_hash: u64, is_destroyed: bool) -> Vec<u8> {
    let mut out = message_id(1622);
    out.extend(fields::encode_u64(block_guid));
    out.extend(fields::encode_u64(block_hash));
    out.push(u8::from(is_destroyed));
    out
}

/// Game1624 `c_sync_block_hp { block_hash:uint64, hp:uint32 }`. The native
/// builder writes mid-life block HP through this frame; the initial value
/// comes from the scene's `block_hp`, not from Game1620.
pub fn sync_build_block_hp(block_hash: u64, hp: u32) -> Vec<u8> {
    let mut out = message_id(1624);
    out.extend(fields::encode_u64(block_hash));
    out.extend(fields::encode_u32(hp));
    out
}

/// Game404 `c_icicle_state { guid:uint64, hp:uint32 }`. One ice-wall segment
/// reports its remaining HP under the summon GUID created by Game396.
pub fn icicle_state(guid: u64, hp: u32) -> Vec<u8> {
    let mut out = message_id(404);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_u32(hp));
    out
}

/// Game373 `c_auto_gun_performance { attacker_guid:uint64,
/// be_hit_tank_guid:uint64, be_hit_block_hash:uint64, is_shield:uint64 }`.
/// Observers play the turret tracer and hit marker from this body; the owner
/// already has its local muzzle effects.
pub fn auto_gun_performance(
    attacker: u64,
    hit_tank: u64,
    hit_block_hash: u64,
    is_shield: bool,
) -> Vec<u8> {
    let mut out = message_id(373);
    out.extend(fields::encode_u64(attacker));
    out.extend(fields::encode_u64(hit_tank));
    out.extend(fields::encode_u64(hit_block_hash));
    out.extend(fields::encode_u64(u64::from(is_shield)));
    out
}


