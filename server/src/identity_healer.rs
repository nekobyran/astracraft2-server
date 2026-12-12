//! Room-owned 2013020 and 1204060 healing after an admitted 3041.
//!
//! The 35-unit radius from the equipped block, line of sight and restoration of 10% of each living
//! block's missing HP rounded upward are private-server rules. Archived
//! original-server events establish 2013020 self-immunity for about three
//! seconds, but no HP restoration amount or teammate sample. The 1204060
//! ten-second immunity comes from its static buff row.
//!
//! Scene and known builder visibility reuse the same Parry-backed room queries
//! as frost, rather than inventing a target through a wall:
//! <https://github.com/dimforge/parry/blob/master/crates/parry3d/examples/solid_ray_cast3d.rs>.

use std::collections::BTreeMap;
use std::time::Instant;

use super::{
    IdentityCore, IdentityError, RoomBuffKey, RoomBuffOrigin, RoomCombatBuffs,
    identity_gravity_gun, identity_magnet, unix_millis,
};
use crate::arena::combat::{CombatCatalog, EquipmentControl, bomb_plane_flight, grid_position_key};
use crate::arena::volley::block_world_position;
use crate::arena::{ArenaRoom, MemberId, Participation, RoomId};
use crate::arena_geometry::ArenaGeometry;
use crate::arena_infinite::ArenaPhase;
use crate::arena_skills::{self, PlacedKind, PlacedSkills};
use crate::combat_skill_effects::{self, BuffEffect, EffectEventKind, Reapply, SkillFamily};
use crate::combat_skill_runtime::{RoomSkillParticipant, room_participants};
use crate::combat_status::TeamScope;

const PRIVATE_RADIUS: f32 = 35.0;
const HEALER: u32 = 2_013_020;
const HIDDEN_HEALER: u32 = 1_204_060;

/// Skill-only mode replacements 2013022 and 2013023 are not physical blocks
/// and have no recovered buff row. They are deliberately not matched.
pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    matches!(
        (block_type, weapon_type),
        (HEALER, HEALER) | (HIDDEN_HEALER, HIDDEN_HEALER)
    )
}

struct HealerCast {
    source: RoomSkillParticipant,
    targets: Vec<RoomSkillParticipant>,
    type_id: u32,
    skin_type: u32,
}

fn team(room: &ArenaRoom, participant: RoomSkillParticipant) -> Option<u32> {
    room.combat_teams
        .get(&participant.guid)
        .copied()
        .map(u32::from)
        .or_else(|| {
            participant
                .bot
                .then(|| room.bots.entry(participant.guid))
                .flatten()
                .filter(|entry| entry.enable_team != 0)
                .map(|entry| entry.team_id)
        })
}

fn prepare(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    block_guid: u64,
    geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    mode: Option<&super::modes::ModeMatch>,
    online: impl Fn(MemberId) -> bool,
) -> Result<HealerCast, IdentityError> {
    let member = room.members.get(&ticket).ok_or(IdentityError::WrongPhase)?;
    let source_guid = member.player.id.get() as u64;
    if !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || !bomb_plane_flight::alive(room, source_guid)
        || !member.health.values().any(|block| block.hp > 0)
        || room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == ArenaPhase::Ended)
        || !member
            .snapshot
            .pos
            .iter()
            .chain(member.snapshot.rotation.iter())
            .all(|v| v.is_finite())
        || (matches!(room.match_type(), 600 | 602 | 603 | 604)
            && mode.and_then(|mode| mode.participant_alive(source_guid)) == Some(false))
    {
        return Err(IdentityError::WrongPhase);
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid)
        .ok_or(IdentityError::Protocol)?;
    let weapon = catalog
        .weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            EquipmentControl::Player,
        )
        .ok_or(IdentityError::Protocol)?;
    if !manages(block.block_type, weapon.weapon_type_id)
        || weapon.config.component() != Some("skill_healer")
        || weapon.config.skill_type.as_deref() != Some("skill_healer")
    {
        return Err(IdentityError::Protocol);
    }
    let cell =
        <[i16; 3]>::try_from(block.position.as_slice()).map_err(|_| IdentityError::Protocol)?;
    let hash = grid_position_key(cell);
    if !member
        .health
        .get(&hash)
        .is_some_and(|health| health.block_guid == block_guid && health.hp > 0)
    {
        return Err(IdentityError::WrongPhase);
    }
    let origin = block_world_position(member.snapshot, hash);
    if !origin.iter().all(|axis| axis.is_finite()) {
        return Err(IdentityError::Protocol);
    }
    let mut builders = BTreeMap::new();
    if let Some(party) = &room.party_build {
        for block in party.iter() {
            builders.insert(block.guid, (block.block_type, block.coord, block.rotation));
        }
    }
    if let Some(placements) = placements {
        for item in placements.iter() {
            if let PlacedKind::BuildBlock { block_type } = item.kind {
                builders.insert(item.guid, (block_type, item.pos, item.rot));
            }
        }
    }
    let participants = room_participants(room);
    let mut source = participants
        .iter()
        .copied()
        .find(|item| item.guid == source_guid)
        .ok_or(IdentityError::WrongPhase)?;
    let source_team = team(room, source);
    // An unassigned team still allows self-treatment, never anonymous allies.
    source.team = Some(source_team.unwrap_or(0));
    let mut targets = Vec::new();
    for mut target in participants {
        if !target.alive
            || !target.position.iter().all(|axis| axis.is_finite())
            || (matches!(room.match_type(), 600 | 602 | 603 | 604)
                && mode.and_then(|mode| mode.participant_alive(target.guid)) == Some(false))
        {
            continue;
        }
        let alive_blocks = if target.bot {
            room.bots
                .health(target.guid)
                .is_some_and(|health| health.values().any(|block| block.hp > 0))
        } else {
            room.members
                .iter()
                .find(|(_, member)| member.player.id.get() as u64 == target.guid)
                .is_some_and(|(&other_ticket, member)| {
                    (other_ticket == ticket || online(other_ticket))
                        && member.health.values().any(|block| block.hp > 0)
                })
        };
        if !alive_blocks {
            continue;
        }
        if target.guid == source_guid {
            target.team = source.team;
            targets.push(target);
            continue;
        }
        let target_team = team(room, target);
        if source_team.is_none() || source_team != target_team {
            continue;
        }
        let distance = (0..3)
            .map(|axis| (target.position[axis] - origin[axis]).powi(2))
            .sum::<f32>();
        if !distance.is_finite()
            || distance > PRIVATE_RADIUS.powi(2)
            || geometry.line_of_sight(origin, target.position) != Some(true)
            || crate::arena_builder_visibility::builder_blocks_line(
                room.map_scene_id(),
                origin,
                target.position,
                builders.values().copied(),
            )
        {
            continue;
        }
        target.team = target_team;
        targets.push(target);
    }
    Ok(HealerCast {
        source,
        targets,
        type_id: weapon.weapon_type_id,
        skin_type: arena_skills::block_skin_type(&member.plan, block_guid),
    })
}

fn repair_living_blocks(
    guid: u64,
    health: &mut BTreeMap<u32, crate::arena::combat::BlockHealth>,
    frames: &mut Vec<Vec<u8>>,
) {
    for (&hash, block) in health {
        if block.hp == 0 || block.hp >= block.max_hp {
            continue;
        }
        let missing = u32::from(block.max_hp - block.hp);
        let restored = missing.div_ceil(10) as u16;
        block.hp += restored;
        frames.push(crate::arena_messages::combat_hp(guid, hash, block.hp));
        frames.push(crate::arena_messages::combat_hp_status(
            guid,
            hash,
            crate::arena::combat::hp_status(block.hp, block.max_hp),
        ));
    }
}

impl IdentityCore {
    /// Apply once after this same block's Game3041 returned Game1047. The
    /// returned frames go to the requester and normal room observers.
    pub(super) fn apply_healer(
        &mut self,
        room_id: RoomId,
        ticket: MemberId,
        block_guid: u64,
        _now: Instant,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        if let Some(room) = self.rooms.get_mut(room_id) {
            identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
        }
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let geometry = room.geometry.as_deref().unwrap_or(&self.arena_geometry);
        let cast = prepare(
            room,
            &self.config.combat,
            ticket,
            block_guid,
            geometry,
            self.skill_placements.get(&room_id),
            self.mode_matches.get(&room_id),
            |other_ticket| {
                identity_gravity_gun::session_can_control(
                    self.game_sessions
                        .get(&other_ticket)
                        .and_then(Option::as_ref),
                    room_id,
                )
            },
        )?;
        let row =
            combat_skill_effects::official_buff_row(cast.type_id).ok_or(IdentityError::Protocol)?;
        let buff = BuffEffect {
            family: SkillFamily::Healer,
            type_id: row.type_id,
            duration: row.last_time,
            spec_perm: row.spec_perm,
            skin_type: cast.skin_type,
            team_scope: Some(TeamScope::SameTeam),
        };
        let clock = unix_millis()? as f64 / 1000.0;
        let state = self
            .combat_buffs
            .entry(room_id)
            .or_insert_with(|| RoomCombatBuffs::new(clock));
        let elapsed = (clock - state.last_tick).max(0.0) as f32;
        state.last_tick = clock;
        let events = state
            .runtime
            .tick_room(room, elapsed)
            .map_err(|_| IdentityError::Protocol)?;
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
        for target in &cast.targets {
            let event = state
                .runtime
                .apply_participant_effect(&cast.source, target, &buff, Reapply::Refresh)
                .map_err(|_| IdentityError::Protocol)?;
            if let Some(event) = event {
                state.origins.insert(
                    RoomBuffKey {
                        target: target.guid,
                        type_id: buff.type_id,
                        skin_type: buff.skin_type,
                    },
                    RoomBuffOrigin {
                        source: cast.source.guid,
                        block_guid,
                    },
                );
                frames.push(event.frame());
            }
        }
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        for target in &cast.targets {
            // Spawn protection is not a repair ban. A separate room repair
            // block prevents HP restoration, but does not suppress immunity.
            if room.repair_blocked(target.guid, clock) {
                continue;
            }
            if target.bot {
                if let Some(health) = room.bots.health_mut(target.guid) {
                    repair_living_blocks(target.guid, health, &mut frames);
                }
            } else if let Some(member) = room
                .members
                .values_mut()
                .find(|member| member.player.id.get() as u64 == target.guid)
            {
                repair_living_blocks(target.guid, &mut member.health, &mut frames);
            }
        }
        self.sync_room_spec_perms(room_id);
        Ok(frames)
    }
}
