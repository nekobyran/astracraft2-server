//! Server-authoritative mortar bodies and native-client presentation after a
//! successful 3041.
//!
//! 4070's eight barrels and four-tick spacing come from saved native actions.
//! The catalog's `skill_mortar.barrel_amount = 4` supplies the private-server
//! fallback for the other models; no saved volley exists for them. The 3040
//! aim is used without spread because the native per-shot spread algorithm has
//! not been recovered.
//!
//! The AI-facing variants (`1004070`, `1004072`, `5004071`) carry
//! `client_perform = 0` emit actions whose `destroy_server_emitter` atoms mean
//! the client expects the server to own the emitter. Their shield rows supply
//! the only original damage anchors: `attr_subshield_1004070 = 75` and, for
//! `emit_5004071`, `attr_subshield_4070 = 150`.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use super::{MunitionShell, MunitionVisual, RoomMunitions};
use crate::arena::combat::{
    ActionRecord, BarrelSnapshot, CombatCatalog, CombatRequest, EquippedWeapon, grid_position_key,
};
use crate::arena::{ArenaRoom, Participation};
use crate::arena_bots::BotFireIntent;
use crate::client_gameplay::ClientSnapshot;
use crate::munitions::{MunitionEngine, MunitionOrigin, MunitionSpec};
use crate::trial_messages::{BlueprintBlock, BlueprintData};

/// Existing private-server defaults. These are not recovered per-shot values.
pub(crate) fn compatibility_damage(weapon: u32) -> Option<u16> {
    // 4004072 has no recovered damage field. Reuse 4071's existing private
    // fallback; this is a compatibility value, not an original measurement.
    // The server-owned AI emitters fold into the same shield-row anchors as
    // their `emit_*` actions reference.
    let default_weapon = match weapon {
        4070 => 4070,
        4071 | 4004072 => 4071,
        1004070 | 1004071 | 1004072 => 1004070,
        5004071 => 5004071,
        _ => return None,
    };
    #[derive(serde::Deserialize)]
    struct Defaults {
        private_compatibility_defaults: BTreeMap<u32, u16>,
    }
    static DEFAULTS: OnceLock<Defaults> = OnceLock::new();
    let defaults = DEFAULTS.get_or_init(|| {
        serde_json::from_str(include_str!("../defaults/weapon_damage.json"))
        .expect("embedded mortar compatibility defaults are valid")
    });
    Some(
        *defaults
            .private_compatibility_defaults
            .get(&default_weapon)
            .expect("embedded mortar compatibility default is present"),
    )
}

/// Recovered mortar weapon rows, including the AI-facing `1004xxx` emitters.
pub(crate) fn is_mortar_weapon(weapon: u32) -> bool {
    matches!(
        weapon,
        4070 | 4071 | 4004072 | 1004070 | 1004071 | 1004072 | 5004071
    )
}

/// Inventory blocks whose fight row resolves to a recovered mortar weapon.
pub(crate) fn is_mortar_block(block_type: u32) -> bool {
    matches!(
        block_type,
        4070..=4072 | 1004070..=1004072 | 5004070 | 5004071 | 5014071
    )
}

fn session() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    loop {
        let value = NEXT.fetch_add(1, Ordering::Relaxed);
        if value != 0 {
            return value;
        }
    }
}

fn vector(value: [f32; 3]) -> rmpv::Value {
    rmpv::Value::Map(vec![
        ("custom_packb_type".into(), "vector".into()),
        (
            "value".into(),
            rmpv::Value::Array(value.into_iter().map(|v| f64::from(v).into()).collect()),
        ),
    ])
}

fn pack(fields: Vec<(rmpv::Value, rmpv::Value)>) -> Vec<u8> {
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, &rmpv::Value::Map(fields))
        .expect("writing MsgPack to Vec cannot fail");
    bytes
}

pub(crate) struct PreparedMortar {
    owner: u64,
    block: u64,
    block_type: u32,
    weapon: u32,
    spec: MunitionSpec,
    frame_cnt: u32,
    hash: u32,
    skin: u32,
    position: [f32; 3],
    aim: [[f32; 3]; 4],
    force: f32,
    button_aggregate: Option<bool>,
    session: u32,
}

/// Validate the configured action and the current four fake-aim sockets.
/// Their positions are not used as the animated projectile spawn sockets.
pub(crate) fn prepare(
    catalog: &CombatCatalog,
    weapon: &EquippedWeapon,
    barrel: Option<&BarrelSnapshot>,
    block: &BlueprintBlock,
    plan: &BlueprintData,
    snapshot: ClientSnapshot,
    request: &CombatRequest,
    owner: u64,
) -> Option<PreparedMortar> {
    let weapon_id = weapon.weapon_type_id;
    if !is_mortar_block(block.block_type)
        || !is_mortar_weapon(weapon_id)
        || weapon.config.component() != Some("skill_mortar")
        || weapon.config.weapon_component.as_deref() != Some("weapon_mortar")
    {
        return None;
    }
    let travel = format!("travel_barrel_{weapon_id}");
    if !weapon
        .config
        .start_action
        .as_array()?
        .iter()
        .any(|name| name.as_str() == Some(travel.as_str()))
    {
        return None;
    }
    let action = catalog.actions.get(&format!("emit_{weapon_id}"))?;
    // `client_perform = 0` rows are the server-owned emitters: the client
    // never runs them locally, it only renders the 1042/110 lifecycle this
    // module publishes. `client_perform = 1` rows are echoed as 1038.
    let client_perform = action
        .get("client_perform")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if action.get("template")?.as_str()? != "emit" || client_perform > 1 {
        return None;
    }
    // Native action_emit normalizes this vector for direction; the actual
    // client speed comes from the action's force and its local inertia.
    let force = action.get("force")?.as_f64()? as f32 * 10.0;
    if !force.is_finite() || force <= 0.0 {
        return None;
    }
    let barrel = barrel?;
    if !(-1..=3).contains(&barrel.selected)
        || barrel.positions.len() != 4
        || barrel.directions.len() != 4
    {
        return None;
    }
    let mut aim = [[0.0; 3]; 4];
    for (index, slot) in aim.iter_mut().enumerate() {
        if !barrel.positions[index].iter().all(|axis| axis.is_finite()) {
            return None;
        }
        let direction = barrel.directions[index];
        let length = direction.iter().map(|axis| axis * axis).sum::<f32>().sqrt();
        if !length.is_finite() || length <= 0.0 {
            return None;
        }
        *slot = direction.map(|axis| axis / length);
    }
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let hash = grid_position_key(grid);
    let position = super::block_world_position(snapshot, hash);
    if !position.iter().all(|axis| axis.is_finite()) {
        return None;
    }
    let skin = plan
        .skin_plans
        .iter()
        .find(|skin| skin.block_hash_list.contains(&hash))
        .map_or(0, |skin| skin.skin_type);
    let mut equipped = weapon.clone();
    if equipped.config.damage.is_none() {
        equipped.config.damage = compatibility_damage(weapon_id);
    }
    let spec = super::munition_spec(catalog, &equipped.config).ok()?;
    let CombatRequest::Skill { extra_kwargs, .. } = request else {
        return None;
    };
    Some(PreparedMortar {
        owner,
        block: block.id,
        block_type: block.block_type,
        weapon: weapon_id,
        spec,
        frame_cnt: snapshot.frame_cnt,
        hash,
        skin,
        position,
        aim,
        force,
        button_aggregate: extra_kwargs
            .get("button_aggregate")
            .and_then(serde_json::Value::as_bool),
        session: session(),
    })
}

fn action(prepared: &PreparedMortar, index: u32) -> Vec<u8> {
    let barrel = index % 4;
    let aim = prepared.aim[barrel as usize];
    let mut extra = vec![
        ("barrel_idx".into(), barrel.into()),
        ("block_type".into(), prepared.block_type.into()),
        ("weapon_type".into(), prepared.weapon.into()),
        ("weapon_hash".into(), prepared.hash.into()),
        ("skin_type".into(), prepared.skin.into()),
        ("pos".into(), vector(prepared.position)),
        ("weapon_pos".into(), vector(prepared.position)),
        ("shoot_dir".into(), vector(aim)),
    ];
    if let Some(value) = prepared.button_aggregate {
        extra.push(("button_aggregate".into(), value.into()));
    }
    let record = ActionRecord {
        action_type: format!("emit_{}", prepared.weapon).into_bytes(),
        attacker: prepared.owner,
        block_guid: prepared.block,
        emit_guid: 0,
        target: 0,
        session: prepared.session,
        extra_args: pack(extra),
        data: pack(vec![(
            "force".into(),
            vector(aim.map(|axis| axis * prepared.force)),
        )]),
    };
    crate::arena_messages::combat_action(&record).expect("fixed mortar action is encodable")
}

#[derive(Default)]
pub(crate) struct PendingMortars {
    volleys: Vec<PendingVolley>,
}

impl PendingMortars {
    pub(super) fn is_empty(&self) -> bool {
        self.volleys.is_empty()
    }
}

struct PendingVolley {
    prepared: PreparedMortar,
    index: u32,
    ticks_until_shot: u32,
}

fn volley_len(weapon: u32) -> u32 {
    if weapon == 4070 { 8 } else { 4 }
}

/// Spawn one room-owned mortar body and publish the same emitter lifecycle to
/// both peers. The identity layer delivers `observer_frames` except to its
/// paired owner; owner `0` is intentionally absent from every live player GUID,
/// so both the shooter and observers receive the server body.
fn spawn_server_munition(
    munitions: &mut RoomMunitions,
    prepared: &PreparedMortar,
    index: u32,
) -> bool {
    let barrel = index % 4;
    let direction = prepared.aim[barrel as usize];
    let rotation = super::player_emitter_rotation(direction);
    let guid = crate::world::next_entity_guid();
    let origin = MunitionOrigin {
        owner: prepared.owner,
        team: u32::MAX - prepared.owner as u32,
        weapon: u64::from(prepared.weapon),
        block: prepared.block,
    };
    let world = munitions.owners.entry(prepared.owner).or_default();
    let engine = world.engine.get_or_insert_with(|| {
        MunitionEngine::new(crate::arena::BOT_TICK_SECONDS).expect("fixed tick is positive")
    });
    let Ok((id, _)) = engine.fire(origin, prepared.spec, prepared.position, direction, None) else {
        return false;
    };
    let visual = MunitionVisual {
        guid,
        rotation,
        frame_cnt: prepared.frame_cnt.wrapping_add(index),
        ticks_since_update: 0,
        skin_type: prepared.skin,
    };
    let intent = BotFireIntent {
        shot_id: crate::bot_ai::ShotId(0),
        tank_guid: prepared.owner,
        block_guid: prepared.block,
        target_guid: 0,
        aim_point: crate::bot_ai::Vec3::new(
            prepared.position[0] + direction[0],
            prepared.position[1] + direction[1],
            prepared.position[2] + direction[2],
        ),
    };
    world.shells.insert(
        id,
        MunitionShell {
            intent,
            weapon_type: prepared.weapon,
            damage: super::shell_damage(&prepared.spec),
            kind: prepared.spec.kind,
            blast_radius: prepared.spec.blast_radius,
            grenade_blast: None,
            block: prepared.block,
            visual: Some(visual),
        },
    );
    let action_id = format!("emit_{}", prepared.weapon);
    let extra = super::player_emitter_extra(prepared.button_aggregate);
    let Ok(create) = crate::arena_messages::create_emitter(&crate::arena_messages::EmitterCreate {
        guid,
        owner_id: prepared.owner,
        weapon_id: prepared.block,
        weapon_type: prepared.weapon,
        skin_type: prepared.skin,
        action_type_id: action_id.as_bytes(),
        combat_type: -1,
        pos: prepared.position,
        rot: rotation,
        extra_args: &extra,
    }) else {
        return false;
    };
    let pose = ClientSnapshot {
        frame_cnt: visual.frame_cnt,
        pos: prepared.position,
        rotation,
        velocity: direction.map(|axis| axis * prepared.spec.speed),
        angular_velocity: [0.0; 3],
        grounded: 0,
        in_contact: 0,
    };
    munitions.observer_frames.push((0, create));
    munitions
        .observer_frames
        .push((0, crate::arena_messages::physics_full(guid, &pose)));
    true
}

/// Return the first action immediately; the remaining catalog volley is
/// room-owned. Saved 4070 evidence fixes eight shots; 4071/4072 use the
/// recovered four-barrel skill property as an explicit private fallback.
pub(crate) fn fire(munitions: &mut RoomMunitions, prepared: PreparedMortar) -> Vec<u8> {
    let first = action(&prepared, 0);
    spawn_server_munition(munitions, &prepared, 0);
    if volley_len(prepared.weapon) > 1 {
        munitions.mortar_pending.volleys.push(PendingVolley {
            prepared,
            index: 1,
            ticks_until_shot: 4,
        });
    }
    first
}

/// Cancel pending shots when the firing player or mortar is no longer present.
pub(crate) fn advance(room: &mut ArenaRoom) {
    let volleys = std::mem::take(&mut room.munitions.mortar_pending.volleys);
    for mut volley in volleys {
        if volley.ticks_until_shot > 1 {
            volley.ticks_until_shot -= 1;
            room.munitions.mortar_pending.volleys.push(volley);
            continue;
        }
        let prepared = &mut volley.prepared;
        let position = {
            let Some(shooter) = room
                .members
                .values()
                .find(|member| member.player.id.get() as u64 == prepared.owner)
            else {
                continue;
            };
            if !shooter.entered
                || shooter.dismantled
                || shooter.participation != Participation::Combat
                || room.combat_alive.get(&prepared.owner) == Some(&false)
                || room
                    .infinite
                    .as_ref()
                    .and_then(|rules| rules.competitor(prepared.owner))
                    .is_some_and(|entry| !entry.alive)
                || !shooter.plan.plan.iter().any(|block| {
                    block.id == prepared.block && block.block_type == prepared.block_type
                })
                || shooter
                    .health
                    .get(&prepared.hash)
                    .is_none_or(|health| health.hp == 0)
            {
                continue;
            }
            super::block_world_position(shooter.snapshot, prepared.hash)
        };
        prepared.position = position;
        if !spawn_server_munition(&mut room.munitions, prepared, volley.index) {
            continue;
        }
        room.munitions
            .observer_frames
            .push((0, action(prepared, volley.index)));
        volley.index += 1;
        if volley.index < volley_len(prepared.weapon) {
            volley.ticks_until_shot = 4;
            room.munitions.mortar_pending.volleys.push(volley);
        }
    }
}


