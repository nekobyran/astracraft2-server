//! One 1110 objective using its recovered player and enemy bodies.

use super::{GameSession, IdentityCore, IdentityError};

impl IdentityCore {
    /// The target/template is original. Pose, arrival and control policy are
    /// private choices where no original room recording is available.
    pub(super) fn spawn_emp_stage_npc(
        &mut self,
        game: &GameSession,
    ) -> Result<(u64, Vec<Vec<u8>>), IdentityError> {
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let plan = crate::world::recovered_tank_blueprint(61150).ok_or(IdentityError::Protocol)?;
        let slot = crate::arena_bot_runtime::BotSpawnSlot {
            plan,
            pos: [-1500.0, -23.0, -380.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            entry: crate::arena_bots::BotRobotEntry {
                type_id: 54002,
                npc_id: 61150,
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
        // info_npc marks 61150 kinematic. Keep its weapons on their existing
        // bot path without adding motion or gravity to this chosen pose.
        policy.motion.speed = 0.0;
        policy.motion.turn_rate = 0.0;
        policy.physics.gravity = 0.0;
        policy.physics.jet_burst_ticks = 0;
        policy.pin_entrance_plane = false;
        policy.body = crate::arena_geometry::CapsuleBody {
            radius: 2.0,
            half_height: 0.0,
            center_offset_y: 0.0,
        };
        policy.collision.ground_probe = 0.0;
        let (guid, mut frames) = room
            .bots
            .add_stage_npc(&slot, &self.config.combat, &policy)
            .map_err(|_| IdentityError::Protocol)?;
        frames.extend(room.bots.initial_physics_frames_for(&[guid]));
        Ok((guid, frames))
    }

    /// Consume only the room's attributed, actual core death. Keeping the
    /// event in the room allows projectile and contact ticks to settle too.
    pub(super) fn tick_stage_1110(&mut self) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            if self.rooms.get(room_id).is_some_and(|room| !room.wave_credits.is_empty()) {
                self.settle_wave_credits(room_id)?;
                continue;
            }
            let Some((target, attacker, ticket)) = self.rooms.get(room_id).and_then(|room| {
                let (target, attacker) = room.stage_1110_kill?;
                let ticket = room.members.iter().find_map(|(ticket, member)| {
                    (member.player.id.get() as u64 == attacker).then_some(*ticket)
                })?;
                Some((target, attacker, ticket))
            }) else {
                continue;
            };
            let Some(mut game) = self.game_sessions.get_mut(&ticket).and_then(Option::take) else {
                continue;
            };
            let result = (|| {
                let trial = game.trial.as_mut().ok_or(IdentityError::WrongPhase)?;
                if game.arena != Some(room_id)
                    || game.player.get() as u64 != attacker
                    || trial.emp_stage_npc() != Some(target)
                {
                    return Err(IdentityError::WrongPhase);
                }
                let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
                if room.bots.entry(target).map(|entry| entry.npc_id) != Some(61150)
                    || !room
                        .bots
                        .actor(target)
                        .is_some_and(|actor| !actor.is_alive())
                {
                    return Err(IdentityError::WrongPhase);
                }
                let first_pass = self
                    .store
                    .record_stage_completion(
                        game.player,
                        &crate::stages::StageRecord {
                            stage_id: crate::trial::EMP_STAGE_ID,
                            category: crate::stages::TUTORIAL_STAGE_STAR,
                            stars: 1,
                        },
                    )
                    .map_err(IdentityError::Store)?;
                let mut output = trial.finish_emp_stage(target, first_pass);
                let room = self
                    .rooms
                    .get_mut(room_id)
                    .ok_or(IdentityError::WrongPhase)?;
                room.stage_1110_kill = None;
                output.extend(room.bots.remove(target));
                Ok(output)
            })();
            let slot = self
                .game_sessions
                .get_mut(&ticket)
                .ok_or(IdentityError::WrongPhase)?;
            *slot = Some(game);
            let output: Vec<Vec<u8>> = result?;
            if !output.is_empty() {
                self.deliver(ticket, output)?;
            }
        }
        Ok(())
    }
}
