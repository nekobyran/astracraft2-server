//! Native sniper raycast actions after one accepted skill.

use std::sync::atomic::{AtomicU32, Ordering};

use super::{ActionRecord, BarrelSnapshot, CombatCatalog, CombatRequest, EquippedWeapon};
use crate::client_gameplay::ClientSnapshot;
use crate::trial_messages::{BlueprintBlock, BlueprintData};

pub(super) struct SniperAction {
    pub frame: Vec<u8>,
    pub muzzle: [f32; 3],
    pub direction: [f32; 3],
    pub max_distance: Option<f32>,
}

pub(crate) fn session() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    loop {
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        if next != 0 {
            return next;
        }
    }
}

pub(crate) fn vector(value: [f32; 3]) -> rmpv::Value {
    rmpv::Value::Map(vec![
        ("custom_packb_type".into(), "vector".into()),
        (
            "value".into(),
            rmpv::Value::Array(
                value
                    .into_iter()
                    .map(|axis| f64::from(axis).into())
                    .collect(),
            ),
        ),
    ])
}

pub(crate) fn pack(fields: Vec<(rmpv::Value, rmpv::Value)>) -> Vec<u8> {
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, &rmpv::Value::Map(fields))
        .expect("writing MsgPack to Vec cannot fail");
    bytes
}

/// The client sends its actual skill socket in Game3040 before Game3041.
/// The sniper family uses one barrel and defaults to -1. The accepted native
/// action carries the same ray inputs used for the private
/// server's authoritative hit query.
pub(super) fn sniper_action(
    catalog: &CombatCatalog,
    weapon: &EquippedWeapon,
    barrel: Option<&BarrelSnapshot>,
    block: &BlueprintBlock,
    plan: &BlueprintData,
    snapshot: ClientSnapshot,
    request: &CombatRequest,
    owner: u64,
) -> Option<SniperAction> {
    let (check_action, raycast_action) = match (block.block_type, weapon.weapon_type_id) {
        (4050, 4050) => ("check_weapon_blocked_4050", "raycast_emit_4050"),
        (4051, 4051) => ("check_weapon_blocked_4051", "raycast_emit_4051"),
        (4052, 4004052) => ("check_weapon_blocked_4004052", "raycast_emit_4004052"),
        (1004050, 1004050) => ("check_weapon_blocked_1004050", "raycast_emit_1004050"),
        (1004051, 4051) => ("check_weapon_blocked_4051", "raycast_emit_4051"),
        // This skill names the same 4050 obstruction check. Reusing its
        // paired raycast is a compatibility choice; no native volley was saved.
        (1004052, 1004052) => ("check_weapon_blocked_4050", "raycast_emit_4050"),
        _ => return None,
    };
    if weapon.config.component() != Some("skill_snipe")
        || !weapon
            .config
            .start_action
            .as_array()?
            .iter()
            .any(|action| action.as_str() == Some(check_action))
    {
        return None;
    }
    let action = catalog.actions.get(raycast_action)?;
    if action.get("template")?.as_str() != Some("raycast_emit")
        || action.get("client_perform")?.as_u64() != Some(1)
        || action.get("use_server_rot_pos")?.as_u64() != Some(1)
    {
        return None;
    }
    let barrel = barrel?;
    if !matches!(barrel.selected, -1 | 0) {
        return None;
    }
    let position = *barrel.positions.first()?;
    let raw_direction = *barrel.directions.first()?;
    let length = raw_direction
        .iter()
        .map(|axis| f64::from(*axis).powi(2))
        .sum::<f64>()
        .sqrt();
    if !position.iter().all(|axis| axis.is_finite())
        || !length.is_finite()
        || length <= f64::EPSILON
    {
        return None;
    }
    let direction = raw_direction.map(|axis| (f64::from(axis) / length) as f32);
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let hash = super::grid_position_key(grid);
    let skin = plan
        .skin_plans
        .iter()
        .find(|skin| skin.block_hash_list.contains(&hash))
        .map_or(0, |skin| skin.skin_type);
    let block_pos = crate::arena::volley::block_world_position(snapshot, hash);
    let mut extra = vec![
        ("barrel_idx".into(), 0_u32.into()),
        ("block_type".into(), block.block_type.into()),
        ("weapon_type".into(), weapon.weapon_type_id.into()),
        ("weapon_hash".into(), hash.into()),
        ("skin_type".into(), skin.into()),
        ("pos".into(), vector(block_pos)),
        ("weapon_pos".into(), vector(block_pos)),
        ("shoot_dir".into(), vector(direction)),
    ];
    if let CombatRequest::Skill { extra_kwargs, .. } = request
        && let Some(value) = extra_kwargs
            .get("button_aggregate")
            .and_then(|v| v.as_bool())
    {
        extra.push(("button_aggregate".into(), value.into()));
    }
    let action = ActionRecord {
        action_type: raycast_action.as_bytes().to_vec(),
        attacker: owner,
        block_guid: weapon.block_guid,
        emit_guid: 0,
        target: 0,
        session: session(),
        // The saved samples contain per-use skill_id values, but the client
        // raycast path does not require one. Do not fabricate that identity.
        extra_args: pack(extra),
        data: pack(vec![
            ("pos".into(), vector(position)),
            ("dir".into(), vector(direction)),
            ("barrel_idx".into(), 0_u32.into()),
        ]),
    };
    Some(SniperAction {
        frame: crate::arena_messages::combat_action(&action)
            .expect("fixed raycast action is encodable"),
        muzzle: position,
        direction,
        max_distance: weapon
            .config
            .max_distance
            .filter(|distance| distance.is_finite() && *distance > 0.0),
    })
}
