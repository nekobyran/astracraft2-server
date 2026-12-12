//! Smoke, restricted to the observed 11030 caster state and bind action.
//!
//! The 20-second self-state lifetime is a private-server rule. The recovered
//! `persist_time = 2` is not established as the 324/325 lifetime. This module
//! neither creates an area nor selects other targets. The common SkillState
//! owns the original 20-second skill cooldown. The two quality variants
//! share the base effect as a private rule. Their own skill IDs and equipped
//! block IDs are retained in the action sent to the client.

use super::{
    IdentityCore, IdentityError, RoomBuffKey, RoomBuffOrigin, RoomCombatBuffs, unix_millis,
};
use crate::arena::combat::{
    ActionRecord, CombatCatalog, EquipmentControl, bomb_plane_flight, grid_position_key, raycast,
};
use crate::arena::volley::block_world_position;
use crate::arena::{ArenaRoom, MemberId, Participation, RoomId};
use crate::arena_infinite::ArenaPhase;
use crate::arena_skills;
use crate::combat_skill_effects::{self, BuffEffect, EffectEventKind, Reapply, SkillFamily};
use crate::combat_skill_runtime::room_participants;
use crate::combat_status::TeamScope;

pub(super) const BLOCK_TYPE: u32 = 11030;
const PRIVATE_SELF_SECONDS: f32 = 20.0;
const ACTION: &[u8] = b"sfx_1103001";

pub(super) fn manages(block_type: u32, weapon_type: u32) -> bool {
    matches!(
        (block_type, weapon_type),
        (BLOCK_TYPE, BLOCK_TYPE) | (11031, 11031) | (11032, 4011032)
    )
}

/// Drop only this action from the player's matching equipped smoke block.
/// The accepted 3041 already publishes the room's authoritative copy.
pub(super) fn owns_report(block_type: u32, weapon_type: u32, action: &[u8]) -> bool {
    manages(block_type, weapon_type) && action == ACTION
}

#[derive(Debug)]
pub(super) enum SmokeError {
    InvalidOwner,
    InvalidEquipment,
    MissingBuff,
    MissingAction,
    InvalidPosition,
    Encoding,
}

pub(super) struct PreparedSmoke {
    pub(super) block_guid: u64,
    source: u64,
    skin_type: u32,
    action: Vec<u8>,
}

/// Check the real room member and equipment before the generic 3041 admission.
/// The caller must commit only after that request yields the same block's 1047.
pub(super) fn prepare(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    block_guid: u64,
    extra: &serde_json::Value,
) -> Result<PreparedSmoke, SmokeError> {
    let member = room.members.get(&ticket).ok_or(SmokeError::InvalidOwner)?;
    let source = member.player.id.get() as u64;
    if !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || !bomb_plane_flight::alive(room, source)
        || room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == ArenaPhase::Ended)
    {
        return Err(SmokeError::InvalidOwner);
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid)
        .ok_or(SmokeError::InvalidEquipment)?;
    let weapon = catalog
        .weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            EquipmentControl::Player,
        )
        .ok_or(SmokeError::InvalidEquipment)?;
    if !manages(block.block_type, weapon.weapon_type_id)
        || weapon.config.component() != Some("skill_smoke")
        || weapon.config.skill_type.as_deref() != Some("skill_smoke")
        || weapon.config.cd != Some(20.0)
        || weapon.config.delay_cd != 0
    {
        return Err(SmokeError::InvalidEquipment);
    }
    let row = catalog
        .actions
        .get("sfx_1103001")
        .ok_or(SmokeError::MissingAction)?;
    if row.get("template").and_then(serde_json::Value::as_str) != Some("sfx")
        || row.get("type").and_then(serde_json::Value::as_str) != Some("bind")
        || row.get("target").and_then(serde_json::Value::as_str) != Some("_att_block_id")
    {
        return Err(SmokeError::MissingAction);
    }
    combat_skill_effects::official_buff_row(BLOCK_TYPE).ok_or(SmokeError::MissingBuff)?;
    let cell = <[i16; 3]>::try_from(block.position.as_slice())
        .map_err(|_| SmokeError::InvalidEquipment)?;
    let hash = grid_position_key(cell);
    if !member
        .health
        .get(&hash)
        .is_some_and(|health| health.block_guid == block_guid && health.hp > 0)
    {
        return Err(SmokeError::InvalidEquipment);
    }
    if !member
        .snapshot
        .pos
        .iter()
        .chain(member.snapshot.rotation.iter())
        .all(|v| v.is_finite())
    {
        return Err(SmokeError::InvalidPosition);
    }
    let position = block_world_position(member.snapshot, hash);
    if !position.iter().all(|value| value.is_finite()) {
        return Err(SmokeError::InvalidPosition);
    }
    let skin_type = arena_skills::block_skin_type(&member.plan, block_guid);
    let pos = raycast::vector(position);
    let args = raycast::pack(vec![
        ("skill_id".into(), crate::world::next_entity_guid().into()),
        ("block_type".into(), block.block_type.into()),
        ("barrel_idx".into(), 0_u32.into()),
        ("pos".into(), pos.clone()),
        (
            "button_aggregate".into(),
            extra
                .get("button_aggregate")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
                .into(),
        ),
        ("weapon_type".into(), weapon.weapon_type_id.into()),
        ("shoot_dir".into(), rmpv::Value::Nil),
        ("weapon_hash".into(), hash.into()),
        ("weapon_pos".into(), pos),
        ("skin_type".into(), skin_type.into()),
    ]);
    let data = raycast::pack(vec![("skin_type".into(), skin_type.into())]);
    let action = ActionRecord {
        action_type: ACTION.to_vec(),
        attacker: source,
        block_guid,
        emit_guid: 0,
        target: 0,
        session: raycast::session(),
        extra_args: args,
        data,
    };
    let action = crate::arena_messages::combat_action(&action).map_err(|_| SmokeError::Encoding)?;
    Ok(PreparedSmoke {
        block_guid,
        source,
        skin_type,
        action,
    })
}

impl IdentityCore {
    /// Clear only these states when a round ends while participants stay in
    /// the room. Departure, death and expiry use the existing room ledger.
    pub(super) fn end_smoke_11030(&mut self, room_id: RoomId) -> Vec<Vec<u8>> {
        let frames = if let Some(state) = self.combat_buffs.get_mut(&room_id) {
            let keys: Vec<_> = state
                .origins
                .keys()
                .filter(|key| key.type_id == BLOCK_TYPE)
                .copied()
                .collect();
            let mut frames = Vec::with_capacity(keys.len());
            for key in keys {
                state.origins.remove(&key);
                if let Some(event) =
                    state
                        .runtime
                        .remove_effect(key.target, key.type_id, key.skin_type)
                {
                    frames.push(event.frame());
                }
            }
            frames
        } else {
            Vec::new()
        };
        self.sync_room_spec_perms(room_id);
        frames
    }

    /// Commit once after Game1047, then send returned frames to the actor and
    /// every entered observer through the existing room broadcast path.
    pub(super) fn commit_smoke_11030(
        &mut self,
        room_id: RoomId,
        prepared: PreparedSmoke,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let mut source = room_participants(room)
            .into_iter()
            .find(|participant| participant.guid == prepared.source && participant.alive)
            .ok_or(IdentityError::WrongPhase)?;
        source.team = Some(arena_skills::team_of(room, source.guid));
        let row =
            combat_skill_effects::official_buff_row(BLOCK_TYPE).ok_or(IdentityError::Protocol)?;
        let buff = BuffEffect {
            family: SkillFamily::Smoke,
            type_id: row.type_id,
            duration: PRIVATE_SELF_SECONDS,
            spec_perm: row.spec_perm,
            skin_type: prepared.skin_type,
            team_scope: Some(TeamScope::Any),
        };
        let clock = unix_millis()? as f64 / 1000.0;
        let state = self
            .combat_buffs
            .entry(room_id)
            .or_insert_with(|| RoomCombatBuffs::new(clock));
        let elapsed = (clock - state.last_tick).max(0.0) as f32;
        let events = state.runtime.tick_room(room, elapsed).map_err(|error| {
            eprintln!("smoke status clock failed in room {room_id}: {error}");
            IdentityError::Protocol
        })?;
        state.last_tick = clock;
        let mut frames = Vec::new();
        for event in events {
            if matches!(
                event.kind,
                EffectEventKind::Removed | EffectEventKind::Expired
            ) {
                state.origins.remove(&RoomBuffKey {
                    target: event.target,
                    type_id: event.type_id,
                    skin_type: event.skin_type,
                });
            }
            frames.push(event.frame());
        }
        let event = state
            .runtime
            .apply_participant_effect(&source, &source, &buff, Reapply::Refresh)
            .map_err(|error| {
                eprintln!("smoke status failed in room {room_id}: {error}");
                IdentityError::Protocol
            })?
            .ok_or(IdentityError::Protocol)?;
        state.origins.insert(
            RoomBuffKey {
                target: prepared.source,
                type_id: buff.type_id,
                skin_type: buff.skin_type,
            },
            RoomBuffOrigin {
                source: prepared.source,
                block_guid: prepared.block_guid,
            },
        );
        frames.push(prepared.action);
        frames.push(event.frame());
        self.sync_room_spec_perms(room_id);
        Ok(frames)
    }
}
