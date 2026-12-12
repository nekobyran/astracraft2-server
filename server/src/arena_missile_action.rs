//! Owner-only missile actions and their one-use launch authorization.
//!
//! The native client resolves the live model socket and reports Game3030;
//! this module does not create a second projectile or synthesize that report.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::{
    ActionRecord, BarrelSnapshot, CombatCatalog, CombatRequest, EquippedWeapon, SkillState,
};
use crate::client_gameplay::ClientSnapshot;
use crate::trial_messages::{BlueprintBlock, BlueprintData};

#[derive(Clone)]
pub(super) struct MissilePermit {
    session: u32,
    expires: Instant,
    launch: Option<(u64, crate::arena::volley::MissileLaunch)>,
}

pub(crate) enum FirstMove {
    Missing,
    Expired,
    Ready(crate::arena::volley::MissileLaunch),
}

fn session() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    loop {
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        if next != 0 {
            return next;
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
    let mut out = Vec::new();
    rmpv::encode::write_value(&mut out, &rmpv::Value::Map(fields))
        .expect("writing MsgPack to Vec cannot fail");
    out
}

/// Inventory blocks whose recovered player skills use the native guided path.
pub(crate) fn is_player_guided(block_type: u32) -> bool {
    matches!(block_type, 4060 | 4061 | 4062 | 1004060 | 1004061)
}

/// Return the resolved skill's owner action and permit after an accepted cast.
pub(super) fn owner_action(
    catalog: &CombatCatalog,
    weapon: &EquippedWeapon,
    barrel: Option<&BarrelSnapshot>,
    block: &BlueprintBlock,
    plan: &BlueprintData,
    snapshot: ClientSnapshot,
    request: &CombatRequest,
    owner: u64,
    now: Instant,
) -> Option<(Vec<u8>, MissilePermit)> {
    if !is_player_guided(block.block_type)
        || weapon.config.component() != Some("skill_missile")
        || weapon.config.weapon_component.as_deref() != Some("weapon_missile")
    {
        return None;
    }
    let action_id = weapon.config.emitter_action_id()?;
    if action_id != format!("emit_{}", weapon.weapon_type_id) {
        return None;
    }
    let action = catalog.actions.get(action_id)?;
    if action.get("template")?.as_str()? != "emit" || action.get("client_perform")?.as_u64()? != 1 {
        return None;
    }
    let lifetime = weapon
        .config
        .persist_time
        .filter(|value| value.is_finite() && *value > 0.0)?;
    let expires = now.checked_add(Duration::try_from_secs_f32(lifetime).ok()?)?;
    let barrel = barrel?;
    if !matches!(barrel.selected, -1 | 0) {
        return None;
    }
    let muzzle = *barrel.positions.first()?;
    let direction = *barrel.directions.first()?;
    let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt();
    if !muzzle.iter().all(|v| v.is_finite()) || !length.is_finite() || length <= 0.0 {
        return None;
    }
    let aim = direction.map(|v| v / length);
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let hash = super::grid_position_key(grid);
    let block_pos = crate::arena::volley::block_world_position(snapshot, hash);
    if !block_pos.iter().all(|v| v.is_finite()) {
        return None;
    }
    let skin = plan
        .skin_plans
        .iter()
        .find(|skin| skin.block_hash_list.contains(&hash))
        .map_or(0, |skin| skin.skin_type);
    let mut extra = vec![
        ("barrel_idx".into(), 0_u32.into()),
        ("block_type".into(), block.block_type.into()),
        ("weapon_type".into(), weapon.weapon_type_id.into()),
        ("weapon_hash".into(), hash.into()),
        ("skin_type".into(), skin.into()),
        ("pos".into(), vector(block_pos)),
        ("weapon_pos".into(), vector(block_pos)),
        ("shoot_dir".into(), vector(aim)),
    ];
    if let CombatRequest::Skill { extra_kwargs, .. } = request
        && let Some(value) = extra_kwargs
            .get("button_aggregate")
            .and_then(serde_json::Value::as_bool)
    {
        extra.push(("button_aggregate".into(), value.into()));
    }
    let session = session();
    let frame = crate::arena_messages::combat_action(&ActionRecord {
        action_type: action_id.as_bytes().to_vec(),
        attacker: owner,
        block_guid: weapon.block_guid,
        emit_guid: 0,
        target: 0,
        session,
        extra_args: pack(extra),
        // The missile consumer ignores this parameter. Explicit nil preserves
        // absence without fabricating the unobserved native force vector;
        // pos/dir are resolved from the live model socket by the client.
        data: pack(vec![("force".into(), rmpv::Value::Nil)]),
    })
    .ok()?;
    Some((
        frame,
        MissilePermit {
            session,
            expires,
            launch: None,
        },
    ))
}

fn field<'a>(map: &'a rmpv::Value, key: &str) -> Option<&'a rmpv::Value> {
    map.as_map()?
        .iter()
        .find_map(|(name, value)| (name.as_str() == Some(key)).then_some(value))
}

fn bytes(value: &rmpv::Value) -> Option<&[u8]> {
    match value {
        rmpv::Value::String(value) => value.as_str().map(str::as_bytes),
        rmpv::Value::Binary(value) => Some(value),
        _ => None,
    }
}

/// Recover the resolved skill from the already validated launch envelope.
pub(crate) fn reported_weapon_type(blob: &[u8]) -> Option<u32> {
    let value = super::unpack_message(blob).ok()?;
    u32::try_from(field(field(&value, "extra_args")?, "weapon_type")?.as_u64()?).ok()
}

/// 377 samples show this same serialized envelope and nonzero per-shot
/// session. The inputs compared here are the actual owner and equipped block.
pub(crate) fn reported_session(
    blob: &[u8],
    owner: u64,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
) -> Option<u32> {
    let value = super::unpack_message(blob).ok()?;
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let extra = field(&value, "extra_args")?;
    if bytes(field(&value, "act_type")?)? != weapon.config.emitter_action_id()?.as_bytes()
        || field(&value, "att_id")?.as_u64()? != owner
        || field(&value, "att_block_id")?.as_u64()? != block.id
        || field(&value, "att_emit_id")?.as_u64()? != 0
        || field(&value, "tgt_id")?.as_u64()? != 0
        || field(extra, "block_type")?.as_u64()? != u64::from(block.block_type)
        || field(extra, "weapon_type")?.as_u64()? != u64::from(weapon.weapon_type_id)
        || field(extra, "weapon_hash")?.as_u64()? != u64::from(super::grid_position_key(grid))
        || field(extra, "barrel_idx")?.as_u64()? != 0
    {
        return None;
    }
    u32::try_from(field(&value, "session")?.as_u64()?)
        .ok()
        .filter(|session| *session != 0)
}

impl SkillState {
    /// The client's Game3030 can claim exactly the accepted action session.
    pub(crate) fn claim_missile_launch(
        &mut self,
        session: u32,
        bullet: u64,
        launch: crate::arena::volley::MissileLaunch,
        now: Instant,
    ) -> bool {
        let Some(permit) = self.missile_permit.as_mut() else {
            return false;
        };
        if now > permit.expires {
            self.missile_permit = None;
            return false;
        }
        if session != permit.session || bullet == 0 || permit.launch.is_some() {
            return false;
        }
        permit.launch = Some((bullet, launch));
        true
    }

    /// Only the server-issued id can bind the first Game3031 to this launch.
    pub(crate) fn take_missile_first_move(&mut self, bullet: u64, now: Instant) -> FirstMove {
        let matches = self
            .missile_permit
            .as_ref()
            .is_some_and(|permit| permit.launch.as_ref().is_some_and(|(id, _)| *id == bullet));
        if !matches {
            return FirstMove::Missing;
        }
        let permit = self.missile_permit.take().expect("matched permit");
        if now > permit.expires {
            return FirstMove::Expired;
        }
        FirstMove::Ready(permit.launch.expect("matched launch").1)
    }

    /// A 3032 before the first motion must not permit a late 3031 to revive it.
    pub(crate) fn cancel_pending_missile(&mut self, bullet: u64) -> bool {
        if self
            .missile_permit
            .as_ref()
            .is_some_and(|permit| permit.launch.as_ref().is_some_and(|(id, _)| *id == bullet))
        {
            self.missile_permit = None;
            true
        } else {
            false
        }
    }
}


