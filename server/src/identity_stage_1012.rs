//! Stage 1012 objectives through the same room and combat settlement as play.

use super::{GameSession, IdentityCore, IdentityError, encoded_response};
use crate::wire::ClearFrame;

/// NPC identities are from info_task. Spawn pose and sequential arrival are
/// private reconstruction choices because no original spawn sample is known.
fn target(task: u32) -> Option<(u32, [f32; 3])> {
    match task {
        66 => Some((61010, [-1710.0, 52.0, 1150.0])),
        67 => Some((61020, [-1710.0, 92.0, 850.0])),
        68 => Some((61021, [-1710.0, 52.0, 550.0])),
        _ => None,
    }
}

impl IdentityCore {
    pub(super) fn spawn_melee_stage_npc(
        &mut self,
        game: &GameSession,
        task: u32,
    ) -> Result<(u64, Vec<Vec<u8>>), IdentityError> {
        let (npc_id, pos) = target(task).ok_or(IdentityError::Protocol)?;
        self.spawn_trial_target(game, npc_id, pos, task == 67, [0.0, 0.0, 0.0, 1.0])
    }

    pub(super) fn spawn_trial_target(
        &mut self,
        game: &GameSession,
        npc_id: u32,
        pos: [f32; 3],
        dynamic: bool,
        rotation: [f32; 4],
    ) -> Result<(u64, Vec<Vec<u8>>), IdentityError> {
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let plan = crate::world::recovered_tank_blueprint(npc_id).ok_or(IdentityError::Protocol)?;
        let slot = crate::arena_bot_runtime::BotSpawnSlot {
            plan,
            pos,
            rotation,
            entry: crate::arena_bots::BotRobotEntry {
                type_id: 54002,
                npc_id: u64::from(npc_id),
                team_id: 0,
                col_id: 1024,
                enable_master: 1,
                enable_team: 0,
            },
        };
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let mut policy = Self::bot_spawn_policy(
            room,
            &slot.plan,
            &self.config.combat,
            crate::blueprints::garage_mode(slot.plan.id),
            1,
            1024,
            120.0,
            10.0,
            false,
            Vec::new(),
        )?;
        policy.initial.pos = pos;
        policy.initial.rotation = slot.rotation;
        policy.motion.speed = 0.0;
        policy.motion.turn_rate = 0.0;
        policy.pin_entrance_plane = false;
        if dynamic {
            // 61020 is non-kinematic in info_npc. Its centre is 40 units
            // above its lowest block; the room capsule tracks that height.
            policy.physics.gravity = 300.0;
            policy.body = crate::arena_geometry::CapsuleBody {
                radius: 5.0,
                half_height: 35.0,
                center_offset_y: -5.0,
            };
        } else {
            // Kinematic templates keep their placed pose while their
            // existing robot weapon logic may still run.
            policy.physics.gravity = 0.0;
            policy.body = crate::arena_geometry::CapsuleBody {
                radius: 2.0,
                half_height: 0.0,
                center_offset_y: 0.0,
            };
            policy.collision.ground_probe = 0.0;
        }
        let (guid, mut frames) = room
            .bots
            .add_stage_npc(&slot, &self.config.combat, &policy)
            .map_err(|_| IdentityError::Protocol)?;
        frames.extend(room.bots.initial_physics_frames_for(&[guid]));
        Ok((guid, frames))
    }

    fn melee_stage_target_alive(&self, game: &GameSession) -> Option<(u32, u64, bool)> {
        let trial = game.trial.as_ref()?;
        let task = trial.melee_stage_task()?;
        let guid = trial.melee_stage_npc()?;
        let room = self.rooms.get(game.arena?)?;
        if room.bots.entry(guid)?.npc_id != u64::from(target(task)?.0) {
            return None;
        }
        Some((task, guid, room.bots.actor(guid)?.is_alive()))
    }

    fn finish_melee_stage_transition(
        &mut self,
        game: &mut GameSession,
        before: Option<(u32, u64, bool)>,
        output: &mut Vec<ClearFrame>,
    ) -> Result<(), IdentityError> {
        if let Some((task, guid, true)) = before
            && self.melee_stage_target_alive(game) == Some((task, guid, false))
            && let Some(trial) = game.trial.as_mut()
        {
            trial.note_melee_stage_kill(guid);
        }
        let Some((task, guid)) = game
            .trial
            .as_ref()
            .and_then(|trial| trial.pending_melee_stage_kill())
        else {
            return Ok(());
        };
        let (next, first_pass) = if task < 68 {
            (Some(self.spawn_melee_stage_npc(game, task + 1)?), None)
        } else {
            let first = self
                .store
                .record_stage_completion(
                    game.player,
                    &crate::stages::StageRecord {
                        stage_id: crate::trial::MELEE_STAGE_ID,
                        category: crate::stages::TUTORIAL_STAGE_STAR,
                        stars: 1,
                    },
                )
                .map_err(IdentityError::Store)?;
            (None, Some(first))
        };
        let next_guid = next.as_ref().map(|(guid, _)| *guid);
        let progress = game
            .trial
            .as_mut()
            .ok_or(IdentityError::Protocol)?
            .advance_melee_stage_kill(guid, next_guid, first_pass);
        output.extend(progress.into_iter().map(encoded_response));
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        output.extend(room.bots.remove(guid).into_iter().map(encoded_response));
        if let Some((_, frames)) = next {
            output.extend(frames.into_iter().map(encoded_response));
        }
        Ok(())
    }

    /// Passive contact is settled on the room tick, after the request's game
    /// session has returned to the registry. Preserve pending death if the
    /// final progress write fails so the next accepted pose can retry it.
    pub(super) fn finish_passive_melee_stage(
        &mut self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
        killed: Option<(u64, u64)>,
    ) -> Result<(), IdentityError> {
        let Some(mut game) = self.game_sessions.get_mut(&ticket).and_then(Option::take) else {
            return Ok(());
        };
        if game.arena == Some(room_id)
            && let Some((target, attacker)) = killed
            && attacker == game.player.get() as u64
            && let Some((_, guid, false)) = self.melee_stage_target_alive(&game)
            && target == guid
            && let Some(trial) = game.trial.as_mut()
        {
            trial.note_melee_stage_kill(guid);
        }
        let mut output = Vec::new();
        let result = if game.arena == Some(room_id) {
            self.finish_melee_stage_transition(&mut game, None, &mut output)
        } else {
            Ok(())
        };
        let slot = self
            .game_sessions
            .get_mut(&ticket)
            .ok_or(IdentityError::WrongPhase)?;
        *slot = Some(game);
        result?;
        if !output.is_empty() {
            self.deliver(ticket, output.into_iter().map(|frame| frame.body).collect())?;
        }
        Ok(())
    }

    pub(super) fn game_arena_combat_with_melee_stage(
        &mut self,
        game: &mut GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let before = self.melee_stage_target_alive(game);
        let result = self.game_arena_combat(game, message_id, payload);
        if result.is_err() {
            if let Some((task, guid, true)) = before
                && self.melee_stage_target_alive(game) == Some((task, guid, false))
                && let Some(trial) = game.trial.as_mut()
            {
                trial.note_melee_stage_kill(guid);
            }
            return result;
        }
        let mut output = result?;
        self.finish_melee_stage_transition(game, before, &mut output)?;
        Ok(output)
    }
}
