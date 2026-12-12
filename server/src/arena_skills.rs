//! Room-owned state for player skill modules that place scene objects.
//!
//! The native client resolves these modules itself and sends a direct request
//! instead of `s_perform_skill` (3041):
//! * 3053 `s_ice_wall_skill_perform`
//! * 3045 `s_tank_projection_skill_perform`
//! * 5000 `s_create_build_block`
//!
//! The server still owns the matching cooldown/ammunition, the lifetime of the
//! placed entity, the per-tank maintain cap and the hostile relation used by
//! every observing client.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::arena::combat::{self, CombatCatalog, SkillConfig};
use crate::arena_messages;
use crate::trial_messages::TankUpdateSource;

/// Server-created scene objects use their own high GUID range so they can not
/// collide with client hashed entity ids.
const PLACED_GUID_BASE: u64 = 0x7a00_0000_0000_0000;

pub fn next_placed_guid() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    PLACED_GUID_BASE | NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlacedKind {
    /// One Game396 `c_create_summon` entity (ice wall segment).
    Summon { summon_id: u32 },
    /// One Game540 robot with `master_guid` set (deployed turret).
    Projection { tank_type: u32 },
    /// One Game1620 builder cell.
    BuildBlock { block_type: u8 },
}

#[derive(Clone, Debug)]
pub struct PlacedItem {
    pub guid: u64,
    pub owner: u64,
    /// Equipped module block that produced this object.
    pub block_guid: u64,
    pub kind: PlacedKind,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub hp: f32,
    pub max_hp: f32,
    pub block_hash: Option<u32>,
    pub created: Instant,
}

pub struct PlacedHit {
    pub item: PlacedItem,
    pub before_hp: f32,
    pub after_hp: f32,
}

impl PlacedItem {
    pub fn is_transient(&self) -> bool {
        !matches!(self.kind, PlacedKind::BuildBlock { .. })
    }

    pub fn delete_frame(&self) -> Vec<u8> {
        match self.kind {
            PlacedKind::Summon { .. } => arena_messages::delete_summon(self.guid, false),
            PlacedKind::Projection { .. } => arena_messages::delete_entity(self.guid),
            PlacedKind::BuildBlock { .. } => arena_messages::delete_build_block(
                self.guid,
                u64::from(self.block_hash.unwrap_or(0)),
                false,
            ),
        }
    }

    /// Removal caused by damage, not by replacement or owner cleanup.
    pub fn destroy_frame(&self) -> Vec<u8> {
        match self.kind {
            PlacedKind::Summon { .. } => arena_messages::delete_summon(self.guid, true),
            PlacedKind::Projection { .. } => arena_messages::delete_entity(self.guid),
            PlacedKind::BuildBlock { .. } => arena_messages::delete_build_block(
                self.guid,
                u64::from(self.block_hash.unwrap_or(0)),
                true,
            ),
        }
    }
}

#[derive(Default)]
pub struct PlacedSkills {
    items: BTreeMap<u64, PlacedItem>,
}

impl PlacedSkills {
    pub fn insert(&mut self, item: PlacedItem) {
        self.items.insert(item.guid, item);
    }

    pub fn remove(&mut self, guid: u64) -> Option<PlacedItem> {
        self.items.remove(&guid)
    }

    pub fn get(&self, guid: u64) -> Option<&PlacedItem> {
        self.items.get(&guid)
    }

    pub fn remove_all(&mut self) -> Vec<PlacedItem> {
        std::mem::take(&mut self.items).into_values().collect()
    }

    /// Remove every object owned by one player. Used when that player leaves,
    /// dies or dismantles their tank.
    pub fn remove_owner(&mut self, owner: u64) -> Vec<PlacedItem> {
        let guids: Vec<u64> = self
            .items
            .iter()
            .filter(|(_, item)| item.owner == owner)
            .map(|(guid, _)| *guid)
            .collect();
        guids
            .into_iter()
            .filter_map(|guid| self.items.remove(&guid))
            .collect()
    }

    /// Remove owner objects that must not survive a tank death/dismantle.
    /// Builder cells are permanent map state and stay in place.
    pub fn remove_transient_owner(&mut self, owner: u64) -> Vec<PlacedItem> {
        let guids: Vec<u64> = self
            .items
            .iter()
            .filter(|(_, item)| item.owner == owner && item.is_transient())
            .map(|(guid, _)| *guid)
            .collect();
        guids
            .into_iter()
            .filter_map(|guid| self.items.remove(&guid))
            .collect()
    }

    /// `max_maintain_num` replacement and the private anti-abuse ceiling for
    /// builder cells. The newest `keep` objects stay alive.
    pub fn trim_owner_block(
        &mut self,
        owner: u64,
        block_guid: u64,
        keep: usize,
    ) -> Vec<PlacedItem> {
        let mut matching: Vec<(u64, Instant)> = self
            .items
            .iter()
            .filter(|(_, item)| item.owner == owner && item.block_guid == block_guid)
            .map(|(guid, item)| (*guid, item.created))
            .collect();
        matching.sort_by_key(|(_, created)| *created);
        let excess = matching.len().saturating_sub(keep);
        matching
            .into_iter()
            .take(excess)
            .filter_map(|(guid, _)| self.items.remove(&guid))
            .collect()
    }

    pub fn count_owner(&self, owner: u64) -> usize {
        self.items
            .values()
            .filter(|item| item.owner == owner)
            .count()
    }

    /// Settle one reported hit on a placed object. `None` means the GUID is
    /// not a live server-owned skill entity (players and robots keep their own
    /// damage path). A destroyed item leaves this registry here and its
    /// `destroy_frame` becomes the authoritative removal for every observer.
    pub fn hit(&mut self, guid: u64, damage: u16) -> Option<PlacedHit> {
        let (before_hp, after_hp, destroyed) = {
            let item = self.items.get_mut(&guid)?;
            if item.max_hp <= 0.0 || item.hp <= 0.0 {
                return None;
            }
            let before_hp = item.hp;
            item.hp = (item.hp - f32::from(damage)).max(0.0);
            (before_hp, item.hp, item.hp <= 0.0)
        };
        let item = if destroyed {
            self.items.remove(&guid)?
        } else {
            self.items.get(&guid)?.clone()
        };
        Some(PlacedHit {
            item,
            before_hp,
            after_hp,
        })
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &PlacedItem> {
        self.items.values()
    }
}

/// `owner_id:uint64, pos:vector3, rot:rotation` shared by 3045 and 3053.
pub fn decode_placement_pose(payload: &[u8]) -> Option<(u64, [f32; 3], [f32; 4])> {
    let mut input = Payload(payload);
    let owner = input.u64()?;
    let pos = input.vector()?;
    let rot = input.rotation()?;
    input.finish().then_some((owner, pos, rot))
}

/// `5000 s_create_build_block { weapon_block_id:uint64, block_type:uint8,
/// coord:vector3, rotation:rotation }`.
pub fn decode_build_block(payload: &[u8]) -> Option<(u64, u8, [f32; 3], [f32; 4])> {
    let mut input = Payload(payload);
    let owner = input.u64()?;
    let block_type = input.u8()?;
    let coord = input.vector()?;
    let rot = input.rotation()?;
    input.finish().then_some((owner, block_type, coord, rot))
}

/// `5041 s_bomb_self { tank_guid:uint64, block_guid:uint64 }`.
pub fn decode_bomb_self(payload: &[u8]) -> Option<(u64, u64)> {
    let mut input = Payload(payload);
    let tank = input.u64()?;
    let block = input.u64()?;
    input.finish().then_some((tank, block))
}

/// `client2game 1044 s_sync_ejection_core_state { guid:uint64, state:uint8 }`.
pub fn decode_ejection_state(payload: &[u8]) -> Option<(u64, u8)> {
    let mut input = Payload(payload);
    let guid = input.u64()?;
    let state = input.u8()?;
    input.finish().then_some((guid, state))
}

/// Single-GUID direct requests: 1038 keepalive, 1041 gravity gun and 5125
/// trumpet.
pub fn decode_guid(payload: &[u8]) -> Option<u64> {
    let mut input = Payload(payload);
    let guid = input.u64()?;
    input.finish().then_some(guid)
}

/// Game3042 `s_teleport_request { member_id:uint64 }`. `main_core_panel.
/// on_btn_teleport` (bound to the teammate `BtnFollow` row, gated by
/// `FEATURE_TAG_EDIT`) sends the guid of the teammate to fly to. `save:false`,
/// so the frame normally arrives with sequence zero.
pub fn decode_teleport_request(payload: &[u8]) -> Option<u64> {
    let mut input = Payload(payload);
    let member = input.u64()?;
    input.finish().then_some(member)
}

/// `info_teleport_const`: the native aircraft timeline
/// (`xgame/system/teleport.nxs`, model 2003).
pub const TELEPORT_COME_TIME: f32 = 3.0;
pub const TELEPORT_ROPE_TIME: f32 = 1.3;
pub const TELEPORT_LEAVE_TIME: f32 = 5.0;
pub const TELEPORT_SPAWN_HEIGHT: f32 = 300.0;
pub const TELEPORT_SPAWN_DISTANCE: f32 = 900.0;
pub const TELEPORT_PHASE_COME: u8 = 1;
pub const TELEPORT_PHASE_ROPE: u8 = 2;
pub const TELEPORT_PHASE_PULLUP: u8 = 3;
pub const TELEPORT_PHASE_LEAVE: u8 = 6;

/// Game340 `c_teleport_aircraft_spawn { palyer_guid, aircraft_guid,
/// spawn_pos, dst_pos }`. Distance is native centimetres and `G_UNIT` is the
/// client's centimetre-to-world scale, so the plane starts one
/// `SPAWN_POS_DISTANCE` behind the destination and `SPAWN_POS_HEIGHT` above it,
/// exactly as `teleport.on_finish` computes its own respawn point.
pub fn teleport_spawn_pos(dst: [f32; 3], forward: [f32; 3]) -> [f32; 3] {
    const G_UNIT: f32 = 0.01;
    let distance = TELEPORT_SPAWN_DISTANCE * G_UNIT;
    [
        dst[0] - forward[0] * distance,
        dst[1] + TELEPORT_SPAWN_HEIGHT,
        dst[2] - forward[2] * distance,
    ]
}

pub fn teleport_spawn_body(player: u64, aircraft: u64, spawn: [f32; 3], dst: [f32; 3]) -> Vec<u8> {
    let mut out = crate::fields::encode_u64(player);
    out.extend(crate::fields::encode_u64(aircraft));
    out.extend(crate::fields::encode_vector3(spawn));
    out.extend(crate::fields::encode_vector3(dst));
    out
}

/// Game341/342/343 all carry only `{ aircraft_guid:uint64 }`.
pub fn teleport_aircraft_body(aircraft: u64) -> Vec<u8> {
    crate::fields::encode_u64(aircraft)
}

/// Game344 `c_teleport_sync { player_id, player_pos, player_rot,
/// aircraft_guid, phase, dst_pos }`, the remote view of one teleport flight.
pub fn teleport_sync_body(
    player: u64,
    player_pos: [f32; 3],
    player_rot: [f32; 4],
    aircraft: u64,
    phase: u8,
    dst: [f32; 3],
) -> Vec<u8> {
    let mut out = crate::fields::encode_u64(player);
    out.extend(crate::fields::encode_vector3(player_pos));
    out.extend(crate::fields::encode_rotation(player_rot));
    out.extend(crate::fields::encode_u64(aircraft));
    out.push(phase);
    out.extend(crate::fields::encode_vector3(dst));
    out
}

/// Game3050 `s_hit_circuit_block`: a projectile hit on one circuit block.
/// `component_circuit_block.get_server_find_key()` supplies the trailing
/// `circuit_block_type/local_pos/local_rot/one_cell` tuple, which is exactly
/// `del_circuit_data` - the key Game1693 sends back when the block breaks.
#[derive(Clone, Debug, PartialEq)]
pub struct CircuitBlockHit {
    pub block_type: u32,
    pub weapon_hash: u32,
    pub emitter_type: Vec<u8>,
    pub instigator: u64,
    pub circuit_block_type: u32,
    pub local_pos: [f32; 3],
    pub local_rot: u8,
    pub one_cell: Vec<i32>,
    pub hit_position: [f32; 3],
    pub hit_normal: [f32; 3],
    pub bullet_id: u64,
}

impl CircuitBlockHit {
    /// Matches the server-side block record: circuit blocks are keyed by type,
    /// rotation and pivot, the same three fields the client's find key uses.
    pub fn matches_block(&self, block: &crate::party::CircuitBlock) -> bool {
        block.type_id == self.circuit_block_type
            && block.rot == self.local_rot
            && (0..3).all(|axis| (block.local_pos[axis] - self.local_pos[axis]).abs() <= 1.0)
    }
}

pub fn decode_hit_circuit_block(payload: &[u8]) -> Option<CircuitBlockHit> {
    let mut input = Payload(payload);
    let block_type = input.u32()?;
    let weapon_hash = input.u32()?;
    let emitter_type = input.bytes()?;
    let instigator = input.u64()?;
    let circuit_block_type = input.u32()?;
    let local_pos = input.vector()?;
    let local_rot = input.u8()?;
    let count = input.uleb32()?;
    if count > 64 {
        return None;
    }
    let mut one_cell = Vec::with_capacity(usize::try_from(count).ok()?);
    for _ in 0..count {
        one_cell.push(input.i32()?);
    }
    let hit_position = input.vector()?;
    let hit_normal = input.vector()?;
    let bullet_id = input.u64()?;
    input.finish().then_some(CircuitBlockHit {
        block_type,
        weapon_hash,
        emitter_type,
        instigator,
        circuit_block_type,
        local_pos,
        local_rot,
        one_cell,
        hit_position,
        hit_normal,
        bullet_id,
    })
}

/// Game1693 `c_del_circuit_block_combat { a_block:del_circuit_data }`: the
/// native combat deletion of one circuit block, reusing the hit's own key so
/// every client removes exactly the block that broke.
pub fn del_circuit_block_combat_body(hit: &CircuitBlockHit) -> Vec<u8> {
    let mut out = crate::fields::encode_u32(hit.circuit_block_type);
    out.extend(crate::fields::encode_vector3(hit.local_pos));
    out.push(hit.local_rot);
    out.extend(crate::fields::encode_uleb32(hit.one_cell.len()));
    for cell in &hit.one_cell {
        out.extend(crate::fields::encode_i32(*cell));
    }
    out
}

fn frame(message_id: u16, body: Vec<u8>) -> Vec<u8> {
    let mut out = crate::wire::encode_message_id(message_id).expect("constant game message id");
    out.extend(body);
    out
}

pub fn teleport_spawn_frame(player: u64, aircraft: u64, spawn: [f32; 3], dst: [f32; 3]) -> Vec<u8> {
    frame(340, teleport_spawn_body(player, aircraft, spawn, dst))
}

/// 341 rope, 343 fly and 342 finish share the aircraft-only body.
pub fn teleport_aircraft_frame(message_id: u16, aircraft: u64) -> Vec<u8> {
    frame(message_id, teleport_aircraft_body(aircraft))
}

pub fn teleport_sync_frame(
    player: u64,
    player_pos: [f32; 3],
    player_rot: [f32; 4],
    aircraft: u64,
    phase: u8,
    dst: [f32; 3],
) -> Vec<u8> {
    frame(
        344,
        teleport_sync_body(player, player_pos, player_rot, aircraft, phase, dst),
    )
}

pub fn del_circuit_block_combat_frame(hit: &CircuitBlockHit) -> Vec<u8> {
    frame(1693, del_circuit_block_combat_body(hit))
}

/// `3035 s_aim_threat_player { weapon_ent_id:uint64, player_ids:uint64[],
/// begin:uint8 }`: the tracker module notifies the aimed enemies.
pub fn decode_aim_threat(payload: &[u8]) -> Option<(u64, Vec<u64>, u8)> {
    let array = (|| {
        let mut input = Payload(payload);
        let weapon = input.u64()?;
        let count = input.uleb32()?;
        if count > 64 {
            return None;
        }
        let mut players = Vec::with_capacity(usize::try_from(count).ok()?);
        for _ in 0..count {
            players.push(input.u64()?);
        }
        let begin = input.u8()?;
        input.finish().then_some((weapon, players, begin))
    })();
    if array.is_some() {
        return array;
    }
    // Some shipped tracker components pass a single id to the generated
    // function even though the table marks the field as repeated.
    let mut input = Payload(payload);
    let weapon = input.u64()?;
    let player = input.u64()?;
    let begin = input.u8()?;
    input.finish().then_some((weapon, vec![player], begin))
}

/// Full HP of the projected `info_tank_conf` robot, used to let the deployed
/// turret be destroyed instead of living until the next cast.
pub fn projection_total_hp(
    tank_type: u32,
    catalog: &CombatCatalog,
    garage_mode: u32,
) -> Option<f32> {
    let static_plan = crate::world::recovered_tank_blueprint(tank_type)?;
    let plan = crate::arena::instantiate_blueprint(&static_plan);
    let health = catalog.initial_health(garage_mode, &plan).ok()?;
    let total: f32 = health.values().map(|block| f32::from(block.max_hp)).sum();
    (total.is_finite() && total > 0.0).then_some(total)
}

pub fn within_reach(origin: [f32; 3], pos: [f32; 3], reach: f32) -> bool {
    if !reach.is_finite() || reach <= 0.0 {
        return false;
    }
    let distance_sq = (0..3)
        .map(|axis| {
            let delta = pos[axis] - origin[axis];
            delta * delta
        })
        .sum::<f32>();
    distance_sq.is_finite() && distance_sq.sqrt() <= reach
}

pub fn projection_tank_type(config: &SkillConfig, skin_type: u32) -> Option<u32> {
    config
        .tank_type_dict
        .get(&skin_type.to_string())
        .or_else(|| config.tank_type_dict.get("0"))
        .copied()
}

/// Module skin applied to one block: `block_skin.block_hash_list` carries the
/// packed grid positions of the blocks that use that skin. `tank_type_dict`
/// keys and `info_summon.skin_type` both use the module skin type id.
pub fn block_skin_type(plan: &crate::trial_messages::BlueprintData, block_guid: u64) -> u32 {
    let Some(block) = plan.plan.iter().find(|block| block.id == block_guid) else {
        return 0;
    };
    let [x, y, z] = match block.position.as_slice() {
        [x, y, z, ..] => [*x, *y, *z],
        _ => return 0,
    };
    let key = combat::grid_position_key([x, y, z]);
    plan.skin_plans
        .iter()
        .find(|skin| skin.block_hash_list.contains(&key))
        .map(|skin| skin.skin_type)
        .unwrap_or(0)
}

pub fn maintain_limit(config: &SkillConfig, fallback: usize) -> usize {
    config
        .max_maintain_num
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0)
        .unwrap_or(fallback)
}

/// Builder `coord` is a grid cell. The client removes a cell by its packed
/// hash, so keep the same packing used by the blueprint health map.
pub fn build_block_hash(coord: [f32; 3]) -> Option<u32> {
    let mut grid = [0i16; 3];
    for axis in 0..3 {
        let value = coord[axis].round();
        if !value.is_finite() || !(-512.0..=511.0).contains(&value) {
            return None;
        }
        grid[axis] = value as i16;
    }
    Some(combat::grid_position_key(grid))
}

/// Game540 + Game1000 for the deployed turret. `tank_type_dict` selects the
/// recovered `info_tank_conf` row; the row already carries the turret block.
pub fn projection_frames(
    guid: u64,
    owner: u64,
    tank_type: u32,
    team_id: u32,
    pos: [f32; 3],
    rot: [f32; 4],
    catalog: &CombatCatalog,
    garage_mode: u32,
    skin_type: u32,
) -> Result<Vec<Vec<u8>>, ()> {
    let static_plan = crate::world::recovered_tank_blueprint(tank_type).ok_or(())?;
    let plan = crate::arena::instantiate_blueprint(&static_plan);
    let mass = catalog
        .total_mass(garage_mode, &plan)
        .unwrap_or(crate::arena_messages::ARENA_TANK_MASS);
    let robot = arena_messages::create_robot(
        guid,
        b"projection",
        tank_type,
        pos,
        rot,
        owner,
        team_id,
        crate::world::DEFAULT_ARENA_COLLISION_ID,
        false,
        u64::from(skin_type),
        0,
    )
    .map_err(|_| ())?;
    let update = arena_messages::update_tank_plan(
        guid,
        &plan,
        mass,
        TankUpdateSource::Init3,
        catalog,
        garage_mode,
    )
    .map_err(|_| ())?;
    Ok(vec![robot, update])
}

pub fn team_of(room: &crate::arena::ArenaRoom, guid: u64) -> u32 {
    room.combat_teams.get(&guid).copied().unwrap_or(0) as u32
}

/// The client's `create_summon` only distinguishes "friend" by owner GUID.
/// Explicitly sync the relation so observers on the other team see the wall as
/// hostile even when team ids are not yet populated.
pub fn is_hostile(room: &crate::arena::ArenaRoom, owner: u64, recipient: u64) -> bool {
    if owner == recipient {
        return false;
    }
    match (
        room.combat_teams.get(&owner),
        room.combat_teams.get(&recipient),
    ) {
        (Some(owner_team), Some(recipient_team)) => owner_team != recipient_team,
        _ => false,
    }
}

struct Payload<'a>(&'a [u8]);

impl Payload<'_> {
    fn u8(&mut self) -> Option<u8> {
        let (value, used) = crate::fields::read_u8(self.0)?;
        self.0 = &self.0[used..];
        Some(value)
    }

    fn u64(&mut self) -> Option<u64> {
        let (value, used) = crate::fields::read_u64(self.0)?;
        self.0 = &self.0[used..];
        Some(value)
    }

    fn uleb32(&mut self) -> Option<u32> {
        let (value, used) = crate::fields::decode_uleb32(self.0)?;
        self.0 = &self.0[used..];
        u32::try_from(value).ok()
    }

    fn u32(&mut self) -> Option<u32> {
        let (value, used) = crate::fields::read_u32(self.0)?;
        self.0 = &self.0[used..];
        Some(value)
    }

    fn i32(&mut self) -> Option<i32> {
        let (value, used) = crate::fields::read_i32(self.0)?;
        self.0 = &self.0[used..];
        Some(value)
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        let (value, used) = crate::fields::read_bytes(self.0)?;
        self.0 = &self.0[used..];
        Some(value)
    }

    fn vector(&mut self) -> Option<[f32; 3]> {
        let value = [self.f32()?, self.f32()?, self.f32()?];
        value.iter().all(|value| value.is_finite()).then_some(value)
    }

    fn rotation(&mut self) -> Option<[f32; 4]> {
        let value = [self.f32()?, self.f32()?, self.f32()?, self.f32()?];
        value.iter().all(|value| value.is_finite()).then_some(value)
    }

    fn f32(&mut self) -> Option<f32> {
        let (value, used) = crate::fields::read_f32(self.0)?;
        self.0 = &self.0[used..];
        Some(value)
    }

    fn finish(&self) -> bool {
        self.0.is_empty()
    }
}


