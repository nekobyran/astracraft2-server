//! Original-client scene entry and player entity construction.

use crate::fields::FieldError;
use crate::game_messages::{self, EnterScene, TankHeroAttr};
use crate::players::Player;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone)]
pub struct SceneConfig {
    scene_id: u64,
    match_type: u32,
    position: [f32; 3],
    direction: f32,
    rotation: [f32; 4],
    weather: Vec<u8>,
    start_game_hour: u8,
    season_id: u32,
    party_config: Vec<u8>,
    run_side: u8,
    collision_id: u32,
    enable_master: u8,
    enable_team: u8,
}

#[derive(Debug)]
pub enum WorldError {
    Config(&'static str),
    Field(FieldError),
}

impl fmt::Display for WorldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(name) => write!(f, "invalid scene configuration field: {name}"),
            Self::Field(_) => f.write_str("scene message field encoding failed"),
        }
    }
}

impl std::error::Error for WorldError {}

impl From<FieldError> for WorldError {
    fn from(error: FieldError) -> Self {
        Self::Field(error)
    }
}

fn integer<T: TryFrom<u64>>(value: &Value, key: &'static str) -> Result<T, WorldError> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|n| T::try_from(n).ok())
        .ok_or(WorldError::Config(key))
}

fn vector<const N: usize>(value: &Value, key: &'static str) -> Result<[f32; N], WorldError> {
    let values = value
        .get(key)
        .and_then(Value::as_array)
        .ok_or(WorldError::Config(key))?;
    if values.len() != N {
        return Err(WorldError::Config(key));
    }
    let mut result = [0.0; N];
    for (target, input) in result.iter_mut().zip(values) {
        *target = input.as_f64().ok_or(WorldError::Config(key))? as f32;
    }
    Ok(result)
}

impl SceneConfig {
    pub fn from_json(value: &Value) -> Result<Self, WorldError> {
        let party = value
            .get("party_config")
            .filter(|v| v.is_object())
            .ok_or(WorldError::Config("party_config"))?;
        let weather = value
            .get("weather")
            .and_then(Value::as_str)
            .ok_or(WorldError::Config("weather"))?;
        Ok(Self {
            scene_id: integer(value, "scene_id")?,
            match_type: integer(value, "match_type")?,
            position: vector(value, "position")?,
            rotation: vector(value, "rotation")?,
            direction: value
                .get("direction")
                .and_then(Value::as_f64)
                .ok_or(WorldError::Config("direction"))? as f32,
            weather: weather.as_bytes().to_vec(),
            start_game_hour: integer(value, "start_game_hour")?,
            season_id: integer(value, "season_id")?,
            party_config: serde_json::to_vec(party)
                .map_err(|_| WorldError::Config("party_config"))?,
            run_side: integer(value, "run_side")?,
            collision_id: integer(value, "collision_id")?,
            enable_master: integer(value, "enable_master")?,
            enable_team: integer(value, "enable_team")?,
        })
    }
}

pub struct World {
    config: SceneConfig,
    initial_time: Option<u64>,
}

/// Native tank centre height above the surface it rests on, recovered from the
/// observed 603 settle: the tank holds y=85.343 on playable ground at y=66.0.
pub const TANK_REST_CLEARANCE: f32 = 19.343;

/// A recorded entrance further than this from the surface beneath it is a
/// camera/editor point rather than a tank pose. Recovered entrances differ
/// from their scene surface by up to several thousand units, and spawning
/// there leaves the tank in the air instead of on the ground.
pub const SPAWN_SNAP_DISTANCE: f32 = 40.0;

impl World {
    pub fn new(config: SceneConfig) -> Self {
        Self {
            config,
            initial_time: None,
        }
    }

    pub fn scene_id(&self) -> u64 {
        self.config.scene_id
    }

    /// Season carried by `Game45 c_enter_scene`. The original client reads it
    /// from the same field the admin panel now writes into `world.json`.
    pub fn season_id(&self) -> u32 {
        self.config.season_id
    }

    /// Apply an admin-selected season to the running configuration. Callers
    /// validate the id against the real `info_season_time` range first; this
    /// only records the value the next `Game45` and `Game702/705` will carry.
    pub fn set_season(&mut self, season_id: u32) -> bool {
        if self.config.season_id == season_id {
            return false;
        }
        self.config.season_id = season_id;
        true
    }

    /// Place the spawn pose on the scene surface once the room resolved it.
    ///
    /// `ground` is the model surface directly under the entrance, sampled from
    /// that scene's own geometry. An entrance already within
    /// `SPAWN_SNAP_DISTANCE` of a resting tank height is kept as recorded, but
    /// a more distant pose is replaced by the resting height.
    /// The change is logged because it moves every join and respawn of this room.
    pub fn settle_spawn_on(&mut self, ground: Option<f32>) -> Option<f32> {
        let ground = ground.filter(|height| height.is_finite())?;
        let resting = ground + TANK_REST_CLEARANCE;
        let entrance = self.config.position[1];
        if !entrance.is_finite() || (entrance - resting).abs() > SPAWN_SNAP_DISTANCE {
            eprintln!(
                "scene group {} spawn y={entrance} is not a resting pose on surface {ground}; using {resting}",
                self.config.scene_id & 0xFF
            );
            self.config.position[1] = resting;
        }
        Some(self.config.position[1])
    }

    pub fn initial_snapshot(&self) -> crate::client_gameplay::ClientSnapshot {
        // `grounded`/`in_contact` are the native client's own physics result
        // (Game1028). The server only seeds a pose here, so it reports "not
        // simulated yet" instead of claiming the tank already stands.
        crate::client_gameplay::ClientSnapshot {
            frame_cnt: 0,
            pos: self.config.position,
            rotation: self.config.rotation,
            velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            grounded: 0,
            in_contact: 0,
        }
    }

    /// Return original protocol bodies. The connection owns their save
    /// sequence. `is_login` is the client's
    /// `scene_obj.is_reconnect` flag: 1 for the first lobby entry, 0 for a
    /// stage or lobby entry that is not a reconnect.
    pub fn enter(
        &mut self,
        player: &Player,
        now_millis: u64,
        is_login: u8,
        starter_skill_blueprint: Option<u32>,
    ) -> Result<Vec<Vec<u8>>, WorldError> {
        self.enter_with_player_pose(player, now_millis, is_login, starter_skill_blueprint, None)
    }

    pub fn enter_with_player_pose(
        &mut self,
        player: &Player,
        now_millis: u64,
        is_login: u8,
        starter_skill_blueprint: Option<u32>,
        player_pose: Option<([f32; 3], [f32; 4])>,
    ) -> Result<Vec<Vec<u8>>, WorldError> {
        let initial_time = *self.initial_time.get_or_insert(now_millis);
        let c = &self.config;
        let (position, rotation) = player_pose.unwrap_or((c.position, c.rotation));
        let party_config = if let Some(blueprint_id) = starter_skill_blueprint {
            let mut party: Value =
                serde_json::from_slice(&c.party_config).expect("validated scene party object");
            party["private_server_starter_skill_plan"] =
                serde_json::json!({"blueprint_id": blueprint_id});
            serde_json::to_vec(&party).expect("scene party JSON")
        } else {
            c.party_config.clone()
        };
        let enter = game_messages::encode_enter_scene(&EnterScene {
            scene_id: c.scene_id,
            match_type: c.match_type,
            init_time: initial_time,
            x: position[0],
            z: position[2],
            dir: c.direction,
            is_login,
            start_real_timestamp: now_millis / 1000,
            start_game_hour: c.start_game_hour,
            random_weather: c.weather.clone(),
            scene_party_config: party_config,
            season_id: c.season_id,
        })?;
        let hero = game_messages::encode_create_tank_hero(&TankHeroAttr {
            guid: player.id.get() as u64,
            name: player.name.as_bytes().to_vec(),
            pos: position,
            dir: rotation,
            run_side: c.run_side,
            col_id: c.collision_id,
            enable_master: c.enable_master,
            enable_team: c.enable_team,
        })?;
        Ok(vec![enter, hero])
    }
}

/// Server-defined opaque scene instance id: the low byte is the scene group,
/// the high bits are this private server's own instance counter. The real
/// client's dynamic ids are not copied.
pub fn next_instance_scene_id(group: u8) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let counter = NEXT.fetch_add(1, Ordering::Relaxed);
    (counter << 8) | u64::from(group)
}

/// Base of this private server's block-entity GUID segment. It stays inside
/// the positive signed 63-bit range and far above the small local player/hero
/// ids, so an entity node can never share a name with a hero. This is only
/// this server's own allocation semantics; it does not claim the original
/// server's rule.
const ENTITY_GUID_BASE: u64 = 1u64 << 62;

/// Allocate the next block-entity GUID of this private server.
pub fn next_entity_guid() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    ENTITY_GUID_BASE + NEXT.fetch_add(1, Ordering::Relaxed)
}

/// 22 party values observed on the original client for stage scene 110.
fn stage_party_config() -> Value {
    serde_json::json!({
        "end_settle_type": null,
        "teammate_info_solution": "color",
        "block_fight_data_name": "stage",
        "block_drop_only": null,
        "aoi": null,
        "spectate_skill_icon_solution": 0,
        "spectate_info_solution": 1,
        "revive_position_control": null,
        "spectate_begin_time": 0,
        "client_module": "combat_scene",

        "show_hit_num": null,
        "skill_plan_mode": 1,
        "grade_report": null,
        "revive_shield_door_open_time": null,
        "if_safe": 0,
        "block_fight_data_by_garage": 0,
        "team_color_solution": 1,
        "enable_kill_self": null,
        "revive_shield_door_id": null,
        "tank_camera_arm_type": "info_camera_config",
        "is_die_join_observe": 1,
        "game_end_break_skill": null
    })
}

/// Yaw rotation as the quaternion the hero message carries.
fn yaw_quaternion(yaw: f32) -> [f32; 4] {
    [0.0, (yaw * 0.5).sin(), 0.0, (yaw * 0.5).cos()]
}

/// Recovered trial scene for every `info_stage` row. A missing entrance keeps
/// the stage playable at the origin while the scene group still selects the
/// original map resource and match type 800.
pub fn trial_scene(stage: u32) -> Option<SceneConfig> {
    let entry = crate::stages::trial_stage_entry(stage)?;
    let scene_group = entry.scene_group;
    let recovered = recovered_scene(scene_group);
    let position = recovered
        .and_then(|scene| scene.entrance_pos)
        .unwrap_or([0.0; 3]);
    let direction = recovered
        .and_then(|scene| scene.entrance_rot)
        .unwrap_or(0.0);
    Some(SceneConfig {
        scene_id: next_instance_scene_id((scene_group & 0xFF) as u8),
        match_type: 800,
        position,
        direction,
        rotation: yaw_quaternion(direction),
        weather: b"sunny".to_vec(),
        start_game_hour: 12,
        season_id: 0,
        party_config: serde_json::to_vec(&stage_party_config()).expect("constant stage party JSON"),
        run_side: 1,
        collision_id: 256,
        enable_master: 1,
        enable_team: 0,
    })
}

/// Party config for `COMBAT.INFINITE_ARENA`: the thirteen fields proven in
/// `arena-capture-contract-20261030.json` plus the `client_module` key that
/// `scene_mgr.enter` reads (stage 110 values are deliberately not reused).
fn arena_party_config() -> Value {
    serde_json::json!({
        "client_module": "combat_scene",
        // Private-server combat-zone policy: base_scene reads party["if_safe"].
        "if_safe": 0,

        "open_settle_blueprint": 0,
        "open_repair_kit_spawn": 0,
        "open_switch_combat_blueprint": 0,
        "open_select_combat_blueprint": 1,
        "open_combat_rank_sync": 0,
        "open_energy": 0,
        "open_kill_goal": 0,
        "open_tank_repair": 1,
        "open_scene_robots": 0,
        "open_portal": 0,
        "open_scene_cc": 1,
        "open_scene_area_cc": 0,
        "open_team_cc": 0
    })
}

/// Private scene config using the recovered ENERGY template values.
/// The tutorial disables the portal and team communication fields.
fn train_party_config(scene_cc: u8) -> Value {
    serde_json::json!({
        "client_module": "combat_scene", "if_safe": 0,
        "open_settle_blueprint": 0, "open_repair_kit_spawn": 0,
        "open_switch_combat_blueprint": 0, "open_select_combat_blueprint": 0,
        "open_combat_rank_sync": 0, "open_energy": 0, "open_kill_goal": 0,
        "open_tank_repair": 0, "open_scene_robots": 1, "open_portal": 0,
        "open_scene_cc": scene_cc, "open_scene_area_cc": 0, "open_team_cc": 0
    })
}

fn match_party_config(match_type: u16) -> Value {
    // 603 keeps the training scene flags because that entry uses the playable
    // training floor and robot layout. The observed interact_data_storage
    // `NoneType * float` error came from missing repair-kit reminder fields,
    // not from `open_energy`.
    if matches!(match_type, 300 | 301 | 400 | 401 | 603) {
        return train_party_config(1);
    }
    if match_type == 402 {
        return train_party_config(0);
    }
    if match_type == 612 {
        // Private-server score HUD policy for the implemented 612 team hunt.
        // The base template stays the recovered arena contract; only the
        // flags consumed by the death-match HUD/team channel are enabled.
        let mut value = arena_party_config();
        value["open_kill_goal"] = Value::from(1);
        value["open_portal"] = Value::from(1);
        value["open_team_cc"] = Value::from(1);
        return value;
    }
    if !matches!(match_type, 600..=611 | 1100 | 3013) {
        return arena_party_config();
    }
    let portal_and_team = u8::from(match_type != 603);
    serde_json::json!({
        "client_module": "combat_scene",
        "if_safe": 0,
        "open_settle_blueprint": 1,
        "open_repair_kit_spawn": 1,
        "open_switch_combat_blueprint": 1,
        "open_select_combat_blueprint": 1,
        "open_combat_rank_sync": 1,
        "open_energy": 1,
        "open_kill_goal": 0,
        "open_tank_repair": 1,
        "open_scene_robots": 0,
        "open_portal": portal_and_team,
        "open_scene_cc": 0,
        "open_scene_area_cc": 0,
        "open_team_cc": portal_and_team,
        // Recovered info_gameplay_3v3_const: the native interact filter reads
        // these party keys before offering Game4670 for a ready kit. Keep the
        // reminder distance and SFX aligned with the modes that actually spawn
        // repair kits.
        "repair_kit_trigger_dis": 175,
        "repair_kit_remind_dis": 175,
        "repair_kit_remind_sfx": 600,
        "is_hemisphere": 0
    })
}

pub(crate) const RECOVERED_WORLD_CATALOG: &str =
    include_str!("../defaults/catalog.json");

#[derive(Deserialize)]
struct RecoveredWorld {
    #[serde(rename = "sceneDefault")]
    scene_default: RecoveredScenes,
    #[serde(rename = "match")]
    matches: RecoveredMatches,
}

#[derive(Deserialize)]
struct RecoveredScenes {
    scene: BTreeMap<String, RecoveredScene>,
}

#[derive(Deserialize)]
struct RecoveredMatches {
    data: BTreeMap<String, RecoveredMatch>,
}

#[derive(Deserialize)]
struct RecoveredMatch {
    scene: Option<u16>,
    max_player_cnt: Option<u32>,
}

#[derive(Deserialize)]
struct RecoveredScene {
    entrance_pos: Option<[f32; 3]>,
    entrance_rot: Option<f32>,
}

fn recovered_world() -> Option<&'static RecoveredWorld> {
    static WORLD: OnceLock<Option<RecoveredWorld>> = OnceLock::new();
    WORLD
        .get_or_init(|| serde_json::from_str(RECOVERED_WORLD_CATALOG).ok())
        .as_ref()
}

fn recovered_scene(type_id: u16) -> Option<&'static RecoveredScene> {
    recovered_world()?
        .scene_default
        .scene
        .get(&type_id.to_string())
}

/// The entrance and room capacity recovered for one original match type.
fn recovered_match(match_type: u16) -> Option<(&'static RecoveredMatch, &'static RecoveredScene)> {
    let world = recovered_world()?;
    let index = match_type.to_string();
    let entry = world.matches.data.get(&index)?;
    let scene = crate::arena_messages::private_match_scene(match_type)?;
    if entry.scene != Some(scene) {
        return None;
    }
    let scene = recovered_scene(scene)?;
    (scene.entrance_pos.is_some() && scene.entrance_rot.is_some()).then_some((entry, scene))
}

#[derive(Deserialize)]
struct RecoveredTankCatalog {
    tank: RecoveredTankTable,
}

#[derive(Deserialize)]
struct RecoveredTankTable {
    #[serde(rename = "DATA")]
    data: BTreeMap<String, Vec<(u32, [i16; 3], u8)>>,
}

/// `info_tank_conf.DATA` preset for one tank template id. The original training
/// scene spawns its four scene robots with `type_id` 54000..54003, and the
/// client resolves the tank model from this same row.
pub fn recovered_tank_blueprint(id: u32) -> Option<crate::trial_messages::StaticBlueprintData> {
    static TANKS: OnceLock<Option<BTreeMap<String, Vec<(u32, [i16; 3], u8)>>>> = OnceLock::new();
    let tanks = TANKS.get_or_init(|| {
        serde_json::from_str::<RecoveredTankCatalog>(RECOVERED_WORLD_CATALOG)
            .ok()
            .map(|catalog| catalog.tank.data)
    });
    let blocks = tanks.as_ref()?.get(&id.to_string())?;
    Some(crate::trial_messages::StaticBlueprintData {
        id,
        name: Vec::new(),
        painting_plans: Vec::new(),
        plan: blocks
            .iter()
            .map(
                |(block_type, position, rotation)| crate::trial_messages::StaticBlueprintBlock {
                    block_type: *block_type,
                    rotation: *rotation,
                    position: position.to_vec(),
                },
            )
            .collect(),
        skill_plan: Vec::new(),
        skin_plans: Vec::new(),
        decal_plans: Vec::new(),
        trumpet_plans: Vec::new(),
    })
}

/// Collision id the observed stage 1010 scene entry carries. `create_tank_hero`
/// forwards it only to `col_tank.set_team_collision_id`, so it selects the
/// team-collision slot and never the physics group used against scene geometry.
pub const DEFAULT_ARENA_COLLISION_ID: u32 = 256;

/// Native custom-room map choices from `info_match[301].rotate_scene`.
pub const CREATIVE_CUSTOM_SCENES: [u16; 7] = [236, 220, 221, 222, 223, 245, 247];

/// Resolve Game4830's scene once at room creation; 0 is the native random item.
pub fn creative_custom_scene(requested: u64) -> Option<u16> {
    if requested == 0 {
        let mut bytes = [0; 4];
        getrandom::fill(&mut bytes).ok()?;
        let index = u32::from_le_bytes(bytes) as usize % CREATIVE_CUSTOM_SCENES.len();
        return Some(CREATIVE_CUSTOM_SCENES[index]);
    }
    let scene = u16::try_from(requested).ok()?;
    CREATIVE_CUSTOM_SCENES.contains(&scene).then_some(scene)
}

/// The scene entrance is a camera/editor point, not always a usable tank
/// centre. Scene 215's entrance is at y=145, but the original client's 603
/// tank settles at y=85.343 on the playable ground at y=66. Starting at the
/// raw entrance leaves the camera above the training-room ceiling until
/// physics drops it, and on the current client can leave the map obscured.
fn arena_spawn_position(match_type: u16, scene: u16, entrance: [f32; 3]) -> [f32; 3] {
    if match_type == 1201 && scene == 36 {
        // Private candidate beside the verified scene-model Box support.
        // The original entry is [0, 300, 0], not a recorded spawn here.
        [entrance[0], entrance[1], entrance[2] - 75.0]
    } else if match_type == 603 && scene == 215 {
        [entrance[0], 85.343, entrance[2]]
    } else {
        entrance
    }
}

/// Recovered scene for any match type with a static `info_scene` row.
///
/// `scene_id` is this private server's instance id whose low byte is the
/// recovered scene group. The spawn pose comes from that scene's
/// `entrance_pos`/`entrance_rot`; a missing entrance returns `None` instead of
/// falling back to an invented coordinate. Clock, weather and season remain
/// private-server policy values.
pub fn arena_scene(match_type: u16) -> Option<SceneConfig> {
    arena_scene_with_collision_id(match_type, DEFAULT_ARENA_COLLISION_ID)
}

/// The fixed public room uses the native party scene, separate from login.
pub fn lobby_party_scene() -> Option<SceneConfig> {
    let mut scene = arena_scene(crate::lobby_rooms::SOCIAL_PARTY_MATCH_TYPE)?;
    if scene.scene_id & 0xFF != u64::from(crate::lobby_rooms::SOCIAL_PARTY_SCENE) {
        return None;
    }
    let mut party_config = train_party_config(1);
    // The public room is not an authored party. The original 3002 return
    // button reads this key before skipping assessment for a null party id.
    party_config["party_id"] = Value::Null;
    scene.party_config = serde_json::to_vec(&party_config).expect("constant train party JSON");
    Some(scene)
}

/// Same recovered scene with an explicit team collision id.
///
/// The id is operator-visible so a scene entry can be compared against the
/// recovered default without a code change; it carries no physics-group
/// semantics of its own.
pub fn arena_scene_with_collision_id(match_type: u16, collision_id: u32) -> Option<SceneConfig> {
    if match_type == 1201 {
        let scene = crate::arena_messages::private_match_scene(match_type)?;
        return arena_scene_for_group(match_type, scene, collision_id);
    }
    if matches!(match_type, 1200 | 1202) {
        return pk_battle_scene(match_type, collision_id);
    }
    // Room creation calls this once, so the random pool choice is made here
    // for the whole room. 600/604 use the requested four-venue rotation,
    // 602/3013 keep their recovered `rotate_scene` pools, and 601/611 stay on
    // their single recovered scene 211.
    if let Some(map) = crate::capture_maps::select(match_type) {
        return Some(capture_scene(map, match_type, collision_id));
    }
    recovered_match(match_type)?;
    let scene = crate::arena_messages::private_match_scene(match_type)?;
    arena_scene_for_group(match_type, scene, collision_id)
}

/// A 301 custom room uses its chosen map and the same train configuration as
/// ordinary 301; all members of the room reuse this one constructed scene.
pub(crate) fn creative_custom_scene_config(scene: u16, collision_id: u32) -> Option<SceneConfig> {
    if !CREATIVE_CUSTOM_SCENES.contains(&scene) {
        return None;
    }
    arena_scene_for_group(301, scene, collision_id)
}

fn arena_scene_for_group(match_type: u16, scene: u16, collision_id: u32) -> Option<SceneConfig> {
    let recovered = recovered_scene(scene)?;
    let position = arena_spawn_position(match_type, scene, recovered.entrance_pos?);
    let direction = recovered.entrance_rot?;
    Some(SceneConfig {
        scene_id: next_instance_scene_id((scene & 0xFF) as u8),
        match_type: u32::from(match_type),
        position,
        direction,
        rotation: yaw_quaternion(direction),
        weather: b"sunny".to_vec(),
        start_game_hour: 12,
        season_id: 0,
        party_config: serde_json::to_vec(&match_party_config(match_type))
            .expect("constant match party JSON"),
        // Native run_side bit0 directly clears kinematic for the local hero.
        run_side: 1,
        collision_id,
        // The stage scene, which the client does drive, sets master and clears
        // the team flag; the local hero must own its input the same way.
        enable_master: 1,
        enable_team: 0,
    })
}

/// The exact scene entry for one recovered capture venue.
fn capture_scene(
    map: &crate::capture_maps::CaptureMap,
    match_type: u16,
    collision_id: u32,
) -> SceneConfig {
    SceneConfig {
        scene_id: next_instance_scene_id((map.scene & 0xFF) as u8),
        match_type: u32::from(match_type),
        position: map.entrance,
        direction: map.rotation,
        rotation: yaw_quaternion(map.rotation),
        weather: b"sunny".to_vec(),
        start_game_hour: 12,
        season_id: 0,
        party_config: serde_json::to_vec(&match_party_config(match_type))
            .expect("constant match party JSON"),
        run_side: 1,
        collision_id,
        enable_master: 1,
        enable_team: 0,
    }
}

/// Build the room scene for an explicitly selected capture venue group.
///
/// Custom-room rows must keep the scene chosen when the room was created; this
/// validates the group against that row's recovered pool instead of letting
/// the generic arena entry pick another pool member.
pub fn capture_scene_for_group(
    match_type: u16,
    scene: u16,
    collision_id: u32,
) -> Option<SceneConfig> {
    if !crate::capture_maps::pool(match_type).contains(&scene) {
        return None;
    }
    crate::capture_maps::map(scene).map(|map| capture_scene(map, match_type, collision_id))
}

/// `pk_battle` (1200-1202) normally runs `play_solo_1`. A previous entry on
/// that scene fell through the ground; its block-count probe was invalid.
/// The private server currently uses the infinite-arena map as a substitute
/// while the original scene's collision and entry sequence are investigated.
pub fn pk_battle_scene(match_type: u16, collision_id: u32) -> Option<SceneConfig> {
    let (_, recovered) = recovered_match(700)?;
    let scene = crate::arena_messages::private_match_scene(700)?;
    let position = recovered.entrance_pos?;
    let direction = recovered.entrance_rot?;
    Some(SceneConfig {
        scene_id: next_instance_scene_id((scene & 0xFF) as u8),
        match_type: u32::from(match_type),
        position,
        direction,
        rotation: yaw_quaternion(direction),
        weather: b"sunny".to_vec(),
        start_game_hour: 12,
        season_id: 0,
        party_config: serde_json::to_vec(&arena_party_config()).expect("constant arena party JSON"),
        run_side: 1,
        collision_id,
        enable_master: 1,
        enable_team: 0,
    })
}

/// Maximum member count from the recovered `info_match` row.
pub fn arena_room_capacity(match_type: u16) -> Option<usize> {
    let (entry, _) = recovered_match(match_type)?;
    entry
        .max_player_cnt
        .and_then(|count| usize::try_from(count).ok())
        .filter(|count| *count > 0)
}

