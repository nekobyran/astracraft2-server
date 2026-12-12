//! Factory trial. Tasks 90 and 100 specify the NPC types and counts.
//! Positions are local placements on the entrance lane, not captured poses.

use super::{GameSession, IdentityCore, IdentityError};
use crate::arena::RoomId;
use crate::trial::WAVE_STAGE_ID;

impl IdentityCore {
    // One settlement per accepted animation pulse, never an independent timer.
    pub(super) fn resolve_factory_pulse(
        &mut self,
        room_id: RoomId,
        ticket: crate::arena::MemberId,
        block_id: u64,
    ) -> Result<(), IdentityError> {
        use crate::arena::combat::{firegun_hit, skill_emitter::SkillEmitter};
        use crate::arena_infinite::DamageSource;

        let Some(trial) = self.game_sessions.get(&ticket).and_then(Option::as_ref)
            .and_then(|game| game.trial.as_ref()).filter(|trial| trial.stage() == WAVE_STAGE_ID)
        else { return Ok(()) };
        let room = self.rooms.get_mut(room_id).ok_or(IdentityError::WrongPhase)?;
        let member = &room.members[&ticket];
        let owner = member.player.id.get() as u64;
        let Some(block) = member.plan.plan.iter().find(|b| b.id == block_id) else { return Ok(()) };
        let Some(barrel) = member.barrels.get(&block_id) else { return Ok(()) };
        let index = if barrel.selected == -1 && barrel.positions.len() == 1 {
            0
        } else if let Ok(index) = usize::try_from(barrel.selected) {
            index
        } else {
            return Ok(());
        };
        let Some((origin, direction)) = SkillEmitter::barrel_pose(member, block, index)
        else { return Ok(()) };
        let catalog = &self.config.combat;
        let action = b"damage_4040";
        let Some(range) = catalog.direct_ray_damage_range(4040, 4040, action)
        else { return Ok(()) };
        // raycast_emit_4040 has geom.type 0 with size [5, 0, 0].
        let targets = room.bots.guids().into_iter().filter(|guid| trial.wave_target(*guid).is_some());
        let Some(hit) = firegun_hit::stage_contact(room, owner, targets, origin, direction, range, 5.0)
        else { return Ok(()) };
        let damage = catalog.weapon_damage(4040).ok_or(IdentityError::Protocol)?;
        let Some(outcome) = room.resolve_bot_hit_from(
            owner, hit.target, hit.block_hash, damage.damage_vs_module, action, true, catalog,
        ) else { return Ok(()) };
        let tick = self.room_hit_tick(
            room_id, outcome, DamageSource::shot_by(owner, 4040), super::unix_millis()? as f64 / 1000.0,
        )?;
        self.apply_arena_tick(room_id, None, tick)?;
        Ok(())
    }

    pub(super) fn spawn_wave(
        &mut self,
        game: &GameSession,
        task: u32,
    ) -> Result<(Vec<u64>, Vec<Vec<u8>>), IdentityError> {
        // The road surface is at y = 1.94 in challenge_factory.sctb.
        // The lowest template cells are at grid y = 0 and -1 respectively.
        let (npc, positions): (u32, &[[f32; 3]]) = match task {
            90 => (61040, &[[-936., 7., -1580.]]),
            100 => (61050, &[
                [-1086., 17., -1340.],
                [-936., 17., -1260.],
                [-786., 17., -1340.],
            ]),
            _ => return Err(IdentityError::Protocol),
        };
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let mut targets = Vec::new();
        let mut frames = Vec::new();
        for &pos in positions {
            match self.spawn_trial_target(game, npc, pos, false, [0., 1., 0., 0.]) {
                Ok((guid, entry)) => {
                    targets.push(guid);
                    frames.extend(entry);
                }
                Err(error) => {
                    if let Some(room) = self.rooms.get_mut(room_id) {
                        for guid in targets {
                            room.bots.remove(guid);
                        }
                    }
                    return Err(error);
                }
            }
        }
        Ok((targets, frames))
    }

    pub(super) fn settle_wave_credits(&mut self, room_id: RoomId) -> Result<(), IdentityError> {
        loop {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            let Some(&(guid, player)) = room.wave_credits.first() else { return Ok(()) };
            let Some(ticket) = room.members.iter().find_map(|(ticket, member)| {
                (member.player.id.get() as u64 == player).then_some(*ticket)
            }) else { return Ok(()) };
            let Some(mut game) = self.game_sessions.get_mut(&ticket).and_then(Option::take) else {
                return Ok(());
            };
            let result = self.advance_wave(&mut game, room_id, guid);
            *self.game_sessions.get_mut(&ticket).ok_or(IdentityError::WrongPhase)? = Some(game);
            // Keep the last credit until the progress write succeeds.
            let frames = result?;
            self.rooms.get_mut(room_id).ok_or(IdentityError::WrongPhase)?.wave_credits.remove(0);
            if !frames.is_empty() {
                self.deliver(ticket, frames)?;
            }
        }
    }

    fn advance_wave(
        &mut self,
        game: &mut GameSession,
        room_id: RoomId,
        guid: u64,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let Some((task, remaining)) = game.trial.as_ref().and_then(|trial| trial.wave_target(guid))
        else { return Ok(Vec::new()) };
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let npc = if task == 90 { 61040 } else { 61050 };
        if game.arena != Some(room_id)
            || room.bots.entry(guid).map(|entry| entry.npc_id) != Some(npc)
            || !room.bots.actor(guid).is_some_and(|actor| !actor.is_alive())
        {
            return Ok(Vec::new());
        }
        let (next, entries) = if task == 90 {
            self.spawn_wave(game, 100)?
        } else {
            (Vec::new(), Vec::new())
        };
        let first_pass = if task == 100 && remaining == 1 {
            Some(self.store.record_stage_completion(game.player, &crate::stages::StageRecord {
                stage_id: WAVE_STAGE_ID,
                category: crate::stages::TUTORIAL_STAGE_STAR,
                stars: 1,
            }).map_err(IdentityError::Store)?)
        } else {
            None
        };
        let mut frames = game.trial.as_mut().ok_or(IdentityError::WrongPhase)?
            .credit_wave_target(guid, next, first_pass);
        frames.extend(self.rooms.get_mut(room_id).ok_or(IdentityError::WrongPhase)?.bots.remove(guid));
        frames.extend(entries);
        Ok(frames)
    }
}
