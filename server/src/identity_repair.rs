//! Arena tank repair requests, completion, and rebuild handling.
use super::*;

impl IdentityCore {
    /// Native repair completion: restore every surviving block to max HP and
    /// emit Game301 for observers. Human and robot entities share the same
    /// block-health wire shape; Game1303 is appended by the caller.
    pub(super) fn heal_participant_full(
        &mut self,
        room_id: crate::arena::RoomId,
        guid: u64,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        if let Some(member) = room
            .members
            .values_mut()
            .find(|member| member.player.id.get() as u64 == guid)
        {
            if !member.entered || member.dismantled {
                return Ok(Vec::new());
            }
            // The channel rebuilds destroyed blocks from the current life's
            // plan, at the current pose. Game1000 recreates the client block
            // map and each Game301 restores that block's HP.
            member.plan = member.repair_plan.clone();
            member.health = self
                .config
                .combat
                .initial_health(crate::blueprints::garage_mode(member.plan.id), &member.plan)
                .map_err(|_| IdentityError::Protocol)?;
            let mass = crate::arena_messages::plan_mass(&self.config.combat, &member.plan);
            let mut frames = Vec::with_capacity(member.health.len() + 1);
            frames.push(
                crate::arena_messages::update_tank_plan(
                    guid,
                    &member.plan,
                    mass,
                    crate::trial_messages::TankUpdateSource::Init3,
                    &self.config.combat,
                    crate::blueprints::garage_mode(member.plan.id),
                )
                .map_err(|_| IdentityError::Protocol)?,
            );
            for (key, block) in member.health.iter() {
                frames.push(crate::arena_messages::combat_hp(guid, *key, block.hp));
                frames.push(crate::arena_messages::combat_hp_status(
                    guid,
                    *key,
                    crate::arena::combat::hp_status(block.hp, block.max_hp),
                ));
            }
            crate::client_gameplay::upright_snapshot(&mut member.snapshot);
            frames.push(crate::arena_messages::update_pos(
                guid,
                member.snapshot.pos,
                member.snapshot.rotation,
            ));
            return Ok(frames);
        }
        room.bots
            .restore_damage(guid, &self.config.combat)
            .map_err(|_| IdentityError::Protocol)
    }

    /// Authoritative bot repair-kit pickup. The runtime only reports that a
    /// robot reached the native kit; identity validates distance/status, cools
    /// the kit, starts the native 2s prepare + 4s cast channel and broadcasts
    /// Game1318/1301. HP is restored later by `heal_participant_full`.
    pub(super) fn handle_bot_pickup(
        &mut self,
        room_id: crate::arena::RoomId,
        request: crate::arena_bot_runtime::BotPickupRequest,
        now: f64,
    ) -> Result<(), IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        if room.repair_blocked(request.bot_guid, now)
            || room.repairs.contains_key(&request.bot_guid)
        {
            return Ok(());
        }
        let Some(kit) = room.repair_kit(request.pickup_guid) else {
            return Ok(());
        };
        let kit_position = kit.position;
        let ready = kit.ready(now);
        let Some(actor) = room.bots.actor(request.bot_guid) else {
            return Ok(());
        };
        let distance = (actor.snapshot().pos[0] - kit_position[0]).powi(2)
            + (actor.snapshot().pos[2] - kit_position[2]).powi(2);
        if !ready || distance > crate::arena::REPAIR_KIT_TRIGGER_DISTANCE.powi(2) {
            return Ok(());
        }
        if !room.consume_repair_kit(request.pickup_guid, now)
            || !room.start_repair(request.bot_guid, Some(request.pickup_guid), now)
        {
            return Ok(());
        }
        let frames = vec![
            crate::arena_messages::encode_repair_kit_status(
                request.pickup_guid,
                crate::arena::REPAIR_KIT_STATUS_COOLING,
            ),
            crate::arena_messages::encode_start_repair(
                request.bot_guid,
                crate::arena::REPAIR_PREPARE_SECONDS,
            ),
        ];
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(_, member)| member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in recipients {
            self.deliver(ticket, frames.clone())?;
        }
        Ok(())
    }

    /// Rebuild one member's scene tank from `plan` (default: its respawn
    /// blueprint) at the scene spawn pose. Every block is back at full HP, the
    /// skill cooldown/ammunition runtime starts empty and all momentum is
    /// dropped. Returns the frames every entered member needs and the other
    /// tickets they go to.
    fn reset_member_at_spawn(
        &mut self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
        plan: Option<crate::trial_messages::BlueprintData>,
        source: crate::trial_messages::TankUpdateSource,
    ) -> Result<(Vec<Vec<u8>>, Vec<crate::arena::MemberId>), IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let spawn = room.world.initial_snapshot();
        let guid = room
            .members
            .get(&ticket)
            .ok_or(IdentityError::WrongPhase)?
            .player
            .id
            .get() as u64;
        let (spawn_position, spawn_rotation) = (spawn.pos, spawn.rotation);
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let member = room
            .members
            .get_mut(&ticket)
            .ok_or(IdentityError::WrongPhase)?;
        let plan = plan.unwrap_or_else(|| member.respawn_plan.clone());
        let health = self
            .config
            .combat
            .initial_health(crate::blueprints::garage_mode(plan.id), &plan)
            .map_err(|_| IdentityError::Protocol)?;
        room.aero_toggles.remove_owner(guid);
        room.piercing_rays.clear_member(ticket);
        member.plan = plan;
        member.beacon.clear();
        member.repair_plan = member.plan.clone();
        member.respawn_plan = member.plan.clone();
        member.health = health;
        member.skills.clear();
        member.barrels.clear();
        member.snapshot.pos = spawn_position;
        member.snapshot.rotation = spawn_rotation;
        member.snapshot.velocity = [0.0; 3];
        member.snapshot.angular_velocity = [0.0; 3];
        member.snapshot.grounded = 0;
        member.snapshot.in_contact = 0;
        if let Some(pending) = self.pending_physics.get_mut(&room_id) {
            pending.remove(&ticket);
        }
        room.forces.retain(|_, force| force.owner != ticket);
        room.volleys.invalidate_life(guid);
        room.bots
            .projectiles
            .retain(|body| body.intent.tank_guid != guid && body.intent.target_guid != guid);
        let mass = crate::arena_messages::plan_mass(&self.config.combat, &member.plan);
        let mut frames = vec![
            crate::arena_messages::update_tank(member, mass, source, &self.config.combat)
                .map_err(|_| IdentityError::Protocol)?,
        ];
        frames.extend(
            member
                .health
                .iter()
                .map(|(key, block)| crate::arena_messages::combat_hp(guid, *key, block.hp)),
        );
        frames.push(crate::arena_messages::physics(guid, &member.snapshot));
        room.clear_repair_block(guid);
        room.fireguns.clear_owner(ticket);
        room.bomb_planes.clear(ticket);
        let recipients = room
            .members
            .iter()
            .filter(|(other, member)| **other != ticket && member.entered)
            .map(|(other, _)| *other)
            .collect();
        Ok((frames, recipients))
    }

    /// Game1037 `s_repair_tank_by_btn_change` (no payload): the scene's repair
    /// button. The scene message repairs the whole tank, so the respawn
    /// blueprint comes back with every block at full HP and the body returns to
    /// the spawn pose. A dismantled member keeps its Game3027 gate and a dead
    /// competitor is not resurrected by the repair button.
    pub(super) fn game_repair_tank(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let guid = game.player.get() as u64;
        let now = unix_millis()? as f64 / 1000.0;
        let repairable = self
            .rooms
            .get(room_id)
            .and_then(|room| room.members.get(&game.ticket).map(|member| (room, member)))
            .is_some_and(|(room, member)| {
                !room.repair_blocked(guid, now)
                    && member.entered
                    && !member.dismantled
                    && matches!(
                        member.participation,
                        crate::arena::Participation::Choosing | crate::arena::Participation::Combat
                    )
                    && room
                        .infinite
                        .as_ref()
                        .and_then(|rules| rules.competitor(guid))
                        .is_none_or(|entry| entry.alive)
                    && (!matches!(room.match_type(), 600 | 602 | 603 | 604)
                        || self
                            .mode_matches
                            .get(&room_id)
                            .and_then(|mode| mode.participant_alive(guid))
                            != Some(false))
            });
        if !repairable {
            return Ok(Vec::new());
        }
        let (frames, recipients) = self.reset_member_at_spawn(
            room_id,
            game.ticket,
            None,
            crate::trial_messages::TankUpdateSource::Init3,
        )?;
        for ticket in recipients {
            self.deliver(ticket, frames.clone())?;
        }
        Ok(frames.into_iter().map(encoded_response).collect())
    }

    /// Game4670 `s_request_repair_with_kit(kit_id)`. The kit entity is owned by
    /// the room; a valid request cools it for 45s and starts the recovered
    /// 2s prepare + 4s cast channel. Game1303/HP updates are emitted when the
    /// channel completes in `tick_arena_rooms`.
    pub(super) fn game_request_repair_with_kit(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let kit_id = input.u64()?;
        input.finish()?;
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let guid = game.player.get() as u64;
        let now = unix_millis()? as f64 / 1000.0;
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        if room.repair_blocked(guid, now) || room.repairs.contains_key(&guid) {
            return Ok(Vec::new());
        }
        let available = room
            .members
            .get(&game.ticket)
            .filter(|member| {
                member.entered
                    && !member.dismantled
                    && member.participation == crate::arena::Participation::Combat
            })
            .is_some_and(|member| {
                room.repair_kit(kit_id).is_some_and(|kit| {
                    kit.ready(now)
                        && (member.snapshot.pos[0] - kit.position[0]).powi(2)
                            + (member.snapshot.pos[2] - kit.position[2]).powi(2)
                            <= crate::arena::REPAIR_KIT_TRIGGER_DISTANCE.powi(2)
                })
            });
        if !available
            || !room.consume_repair_kit(kit_id, now)
            || !room.start_repair(guid, Some(kit_id), now)
        {
            return Ok(Vec::new());
        }
        let frames = vec![
            crate::arena_messages::encode_repair_kit_status(
                kit_id,
                crate::arena::REPAIR_KIT_STATUS_COOLING,
            ),
            crate::arena_messages::encode_start_repair(guid, crate::arena::REPAIR_PREPARE_SECONDS),
        ];
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in recipients {
            self.deliver(ticket, frames.clone())?;
        }
        Ok(frames.into_iter().map(encoded_response).collect())
    }

    /// Game4672 `s_request_repair()`: the native in-place repair. No kit is
    /// consumed; the same prepare+cast channel restores the tank.
    pub(super) fn game_request_repair(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let guid = game.player.get() as u64;
        let now = unix_millis()? as f64 / 1000.0;
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        let valid = room.members.get(&game.ticket).is_some_and(|member| {
            member.entered
                && !member.dismantled
                && member.participation == crate::arena::Participation::Combat
        });
        if !valid || !room.start_repair(guid, None, now) {
            return Ok(Vec::new());
        }
        let frame =
            crate::arena_messages::encode_start_repair(guid, crate::arena::REPAIR_PREPARE_SECONDS);
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in recipients {
            self.deliver(ticket, vec![frame.clone()])?;
        }
        Ok(vec![encoded_response(frame)])
    }
}
