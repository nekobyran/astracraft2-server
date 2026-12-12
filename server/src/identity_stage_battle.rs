//! The first-stage room uses the normal room robot and hit settlement paths.

use super::{GameSession, IdentityCore, IdentityError, encoded_response};
use crate::players::PlayerStore;
use crate::wire::ClearFrame;

impl IdentityCore {
    /// Position, robot type and timing are private reconstruction choices.
    /// The model and NPC identity themselves come from the original 61000 row.
    pub(super) fn spawn_first_stage_npc(
        &mut self,
        game: &GameSession,
    ) -> Result<(u64, Vec<Vec<u8>>), IdentityError> {
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let plan = crate::world::recovered_tank_blueprint(61000).ok_or(IdentityError::Protocol)?;
        let slot = crate::arena_bot_runtime::BotSpawnSlot {
            plan,
            // The scene mesh ground is about 0.66 here. The blueprint extends
            // 35 units below its origin, so this private pose avoids sinking.
            pos: [-2310.0, 36.0, 1260.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            entry: crate::arena_bots::BotRobotEntry {
                type_id: 54002,
                npc_id: 61000,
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
        policy.initial.pos = slot.pos;
        policy.initial.rotation = slot.rotation;
        policy.motion.speed = 0.0;
        policy.physics.gravity = 0.0;
        policy.pin_entrance_plane = false;
        let (guid, mut frames) = room
            .bots
            .add_stage_npc(&slot, &self.config.combat, &policy)
            .map_err(|_| IdentityError::Protocol)?;
        room.bots.enable_first_stage_aim(guid);
        frames.extend(room.bots.initial_physics_frames_for(&[guid]));
        Ok((guid, frames))
    }

    fn stage_npc_alive(&self, game: &GameSession) -> Option<(u64, bool)> {
        let trial = game.trial.as_ref()?;
        if !trial.first_stage_task_is(60) {
            return None;
        }
        let guid = trial.first_stage_npc()?;
        let actor = self.rooms.get(game.arena?)?.bots.actor(guid)?;
        Some((guid, actor.is_alive()))
    }

    fn finish_stage_npc_transition(
        &self,
        game: &mut GameSession,
        before: Option<(u64, bool)>,
        output: &mut Vec<ClearFrame>,
    ) -> Result<(), IdentityError> {
        if let Some((guid, true)) = before
            && self.stage_npc_alive(game) == Some((guid, false))
            && let Some(trial) = game.trial.as_mut()
        {
            trial.note_first_stage_kill(guid);
        }
        output.extend(
            persist_first_stage_kill(&self.store, game)?
                .into_iter()
                .map(encoded_response),
        );
        Ok(())
    }

    pub(super) fn game_bullet_hit_with_stage(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let before = self.stage_npc_alive(game);
        let mut output = self.game_bullet_hit(game, payload)?;
        self.finish_stage_npc_transition(game, before, &mut output)?;
        Ok(output)
    }

    pub(super) fn game_combat_actions_with_stage(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let before = self.stage_npc_alive(game);
        let mut output = self.game_combat_actions(game, payload)?;
        self.finish_stage_npc_transition(game, before, &mut output)?;
        Ok(output)
    }
}

pub(super) fn persist_first_stage_kill(
    store: &PlayerStore,
    game: &mut GameSession,
) -> Result<Vec<Vec<u8>>, IdentityError> {
    let Some(trial) = game.trial.as_mut() else {
        return Ok(Vec::new());
    };
    let Some(guid) = trial.pending_first_stage_kill() else {
        return Ok(Vec::new());
    };
    let first_pass = store
        .record_stage_completion(
            game.player,
            &crate::stages::StageRecord {
                stage_id: crate::trial::FIRST_STAGE_ID,
                category: crate::stages::TUTORIAL_STAGE_STAR,
                stars: 1,
            },
        )
        .map_err(IdentityError::Store)?;
    Ok(trial.advance_first_stage_kill(guid, first_pass))
}
