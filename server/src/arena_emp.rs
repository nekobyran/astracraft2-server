//! Presentation and the non-cancellable cast phase for the 4110 EMP family.

use std::time::{Duration, Instant};

use super::raycast::{pack, session, vector};
use super::{
    ActionRecord, CombatCatalog, CombatError, EquippedWeapon, SkillConfig, grid_position_key,
};
use crate::client_gameplay::ClientSnapshot;
use crate::trial_messages::{BlueprintBlock, BlueprintData};

const CAST_SFX: &str = "sfx_411001";

pub(super) fn manages(config: &SkillConfig) -> bool {
    config.component() == Some("skill_emp")
}

#[derive(Clone, Copy)]
pub(super) struct Phase {
    pub(super) ends_at: Instant,
    pub(super) cooldown: Duration,
}

impl Phase {
    pub(super) fn from_cast(config: &SkillConfig, now: Instant) -> Option<Self> {
        let cast = Duration::try_from_secs_f32(config.persist_time?).ok()?;
        let cooldown = Duration::try_from_secs_f32(config.release_cooldown()?).ok()?;
        Some(Self {
            ends_at: now.checked_add(cast)?,
            cooldown,
        })
    }

    pub(super) fn ready_at(self) -> Option<Instant> {
        self.ends_at.checked_add(self.cooldown)
    }
}

pub(super) fn cast_presentation(
    catalog: &CombatCatalog,
    attacker: u64,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    plan: &BlueprintData,
    snapshot: ClientSnapshot,
    extra_kwargs: &serde_json::Value,
) -> Result<Option<Vec<u8>>, CombatError> {
    if !manages(&weapon.config) || !matches!(weapon.weapon_type_id, 4_110 | 4_111 | 4_004_112) {
        return Ok(None);
    }
    let action = catalog.actions.get(CAST_SFX).ok_or(CombatError)?;
    if action.get("template").and_then(serde_json::Value::as_str) != Some("sfx")
        || action.get("target").and_then(serde_json::Value::as_str) != Some("_att_block_id")
        || action
            .get("client_perform")
            .and_then(serde_json::Value::as_u64)
            != Some(1)
    {
        return Err(CombatError);
    }
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).map_err(|_| CombatError)?;
    let block_hash = grid_position_key(grid);
    let position = vector(crate::arena::volley::block_world_position(
        snapshot, block_hash,
    ));
    let skin = crate::arena_skills::block_skin_type(plan, block.id);
    let button_aggregate = extra_kwargs
        .get("button_aggregate")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    // The archived cast has no target, projectile or barrel direction. The
    // action binds to the emitting block, while the session and skill id are
    // allocated by this server as for other server-owned presentation.
    let action_session = session();
    let extra_args = pack(vec![
        ("button_aggregate".into(), button_aggregate.into()),
        ("skill_id".into(), u64::from(session()).into()),
        ("weapon_pos".into(), position.clone()),
        ("block_type".into(), block.block_type.into()),
        ("barrel_idx".into(), 0_u32.into()),
        ("shoot_dir".into(), rmpv::Value::Nil),
        ("weapon_type".into(), weapon.weapon_type_id.into()),
        ("weapon_hash".into(), block_hash.into()),
        ("pos".into(), position),
        ("skin_type".into(), skin.into()),
    ]);
    let record = ActionRecord {
        action_type: CAST_SFX.as_bytes().to_vec(),
        attacker,
        block_guid: block.id,
        emit_guid: 0,
        target: 0,
        session: action_session,
        extra_args,
        data: pack(vec![("skin_type".into(), skin.into())]),
    };
    crate::arena_messages::combat_action(&record)
        .map(Some)
        .map_err(|_| CombatError)
}
