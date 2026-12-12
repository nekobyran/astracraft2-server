//! Private-server self status for the 1011 core.
//!
//! The original target selection is unknown. This candidate applies the real
//! 1011 state only to its caster, using the row's last_time. That decision
//! grants the caster IMMUTE and must not be described as official behaviour.

use std::time::Duration;

use super::{
    IdentityCore, IdentityError, RoomBuffKey, RoomBuffOrigin, RoomCombatBuffs, unix_millis,
};
use crate::arena::combat::{CombatCatalog, EquipmentControl, bomb_plane_flight, grid_position_key};
use crate::arena::{ArenaRoom, MemberId, Participation, RoomId};
use crate::arena_infinite::ArenaPhase;
use crate::arena_skills;
use crate::combat_skill_effects::{self, BuffEffect, EffectEventKind, Reapply, SkillFamily};
use crate::combat_skill_runtime::room_participants;
use crate::combat_status::TeamScope;

pub(super) const BLOCK_TYPE: u32 = 1011;

pub(super) fn manages(block_type: u32, weapon_type: u32) -> bool {
    block_type == BLOCK_TYPE && weapon_type == BLOCK_TYPE
}

#[derive(Debug)]
pub(super) enum NightingaleError {
    InvalidOwner,
    InvalidEquipment,
    MissingBuff,
}

pub(super) struct PreparedNightingale {
    pub(super) block_guid: u64,
    pub(super) phase_duration: Duration,
    source: u64,
    buff: BuffEffect,
}

/// Validate the actual participant, live core, equipped player skill and row.
/// Commit only after the generic admission has emitted this block's Game1047.
pub(super) fn prepare(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    block_guid: u64,
) -> Result<PreparedNightingale, NightingaleError> {
    let member = room
        .members
        .get(&ticket)
        .ok_or(NightingaleError::InvalidOwner)?;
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
        return Err(NightingaleError::InvalidOwner);
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid)
        .ok_or(NightingaleError::InvalidEquipment)?;
    let weapon = catalog
        .weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            EquipmentControl::Player,
        )
        .ok_or(NightingaleError::InvalidEquipment)?;
    if !manages(block.block_type, weapon.weapon_type_id)
        || weapon.config.component() != Some("skill_smoke")
    {
        return Err(NightingaleError::InvalidEquipment);
    }
    let phase_duration = weapon
        .config
        .persist_time
        .and_then(|seconds| Duration::try_from_secs_f32(seconds).ok())
        .ok_or(NightingaleError::InvalidEquipment)?;
    let row =
        combat_skill_effects::official_buff_row(BLOCK_TYPE).ok_or(NightingaleError::MissingBuff)?;
    let cell = <[i16; 3]>::try_from(block.position.as_slice())
        .map_err(|_| NightingaleError::InvalidEquipment)?;
    let hash = grid_position_key(cell);
    if !member
        .health
        .get(&hash)
        .is_some_and(|health| health.block_guid == block_guid && health.hp > 0)
    {
        return Err(NightingaleError::InvalidEquipment);
    }
    Ok(PreparedNightingale {
        block_guid,
        phase_duration,
        source,
        buff: BuffEffect {
            family: SkillFamily::Smoke,
            type_id: row.type_id,
            duration: row.last_time,
            spec_perm: row.spec_perm,
            skin_type: arena_skills::block_skin_type(&member.plan, block_guid),
            team_scope: Some(TeamScope::Any),
        },
    })
}

impl IdentityCore {
    pub(super) fn end_nightingale_1011(&mut self, room_id: RoomId) -> Vec<Vec<u8>> {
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

    pub(super) fn commit_nightingale_1011(
        &mut self,
        room_id: RoomId,
        prepared: PreparedNightingale,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let mut source = room_participants(room)
            .into_iter()
            .find(|participant| participant.guid == prepared.source && participant.alive)
            .ok_or(IdentityError::WrongPhase)?;
        source.team = Some(arena_skills::team_of(room, source.guid));
        let buff = prepared.buff;
        let clock = unix_millis()? as f64 / 1000.0;
        let state = self
            .combat_buffs
            .entry(room_id)
            .or_insert_with(|| RoomCombatBuffs::new(clock));
        let elapsed = (clock - state.last_tick).max(0.0) as f32;
        let events = state.runtime.tick_room(room, elapsed).map_err(|error| {
            eprintln!("nightingale status clock failed in room {room_id}: {error}");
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
                eprintln!("nightingale status failed in room {room_id}: {error}");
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
        frames.push(event.frame());
        self.sync_room_spec_perms(room_id);
        Ok(frames)
    }
}
