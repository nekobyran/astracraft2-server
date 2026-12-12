//! Private 1201 round preparation and isolated scene handoff.

use std::time::Instant;

use super::{
    ClearFrame, GameSession, IdentityCore, IdentityError, Phase, encoded_response,
    identity_pk_1201_round_core::ObservationState, identity_pk_1201_round_wire,
    identity_pk_1201_scene, unix_millis,
};
use crate::arena::{MemberId, RoomId};

impl IdentityCore {
    /// Build both next vehicles from the real respawn plans and reserve
    /// separated scene-36 poses, without changing either current session.
    fn prepare_pk_1201_successor(
        &mut self,
        old_room: RoomId,
    ) -> Result<(RoomId, [MemberId; 2]), IdentityError> {
        let (new_room, tickets) = self
            .rooms
            .prepare_pk_1201_successor(
                old_room,
                self.config.arena_collision_id,
                &self.config.combat,
            )
            .map_err(|_| IdentityError::Protocol)?;
        let ready = {
            let room = self
                .rooms
                .get_mut(new_room)
                .ok_or(IdentityError::WrongPhase)?;
            room.settle_entry_spawn();
            let mut valid = true;
            for ticket in tickets {
                let Some((position, rotation)) = identity_pk_1201_scene::entry_pose(room, ticket)
                else {
                    valid = false;
                    break;
                };
                let Some(member) = room.members.get_mut(&ticket) else {
                    valid = false;
                    break;
                };
                member.snapshot.pos = position;
                member.snapshot.rotation = rotation;
                member.snapshot.velocity = [0.0; 3];
                member.snapshot.angular_velocity = [0.0; 3];
                // Only reserve a pose during preflight. The regular entry
                // path must still see ready=false when it is actually used.
                member.ready = true;
            }
            for ticket in tickets {
                if let Some(member) = room.members.get_mut(&ticket) {
                    member.ready = false;
                }
            }
            valid
        };
        if !ready {
            for ticket in tickets {
                self.rooms.leave(new_room, ticket);
            }
            eprintln!("pk 1201 successor rejected: scene 36 lacks two supported poses");
            return Err(IdentityError::WrongPhase);
        }
        Ok((new_room, tickets))
    }

    /// The second scene ACK opens a real selection window for both clients.
    /// The first player stays in the room while waiting for the other ACK.
    pub(super) fn pk_1201_scene_ready(
        &mut self,
        game: &GameSession,
        now: Instant,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(Vec::new());
        };
        if room.match_type() != 1201
            || room.members.len() != 2
            || !room.members.values().all(|member| member.entered)
            || !room
                .pk_1201_round
                .as_ref()
                .is_some_and(|round| matches!(round.state, ObservationState::Preparing(None)))
        {
            return Ok(Vec::new());
        }
        let peers: Vec<_> = room
            .members
            .keys()
            .copied()
            .filter(|ticket| *ticket != game.ticket)
            .collect();
        if peers.len() != 1
            || !self
                .game_sessions
                .get(&peers[0])
                .and_then(Option::as_ref)
                .is_some_and(|peer| peer.disconnected_at.is_none() && peer.outbox.is_some())
        {
            return Ok(Vec::new());
        }
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        if !room
            .pk_1201_round
            .as_mut()
            .expect("checked 1201 state")
            .prepare(now)
        {
            return Ok(Vec::new());
        }
        room.pk_1201_combat_started = false;
        let wall = unix_millis()? as f64 / 1000.0;
        // Existing selection path already permits these combat garage modes.
        let frames = vec![
            crate::arena_infinite::encode_gameplay_state(1, wall + 12.0, wall),
            crate::arena_messages::select_combat_blueprint(&[17, 4, 1, 18, 10, 5], wall + 12.0),
        ];
        self.deliver(peers[0], frames.clone())?;
        Ok(frames.into_iter().map(encoded_response).collect())
    }

    pub(super) fn tick_pk_1201_rounds_at(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let state = self
                .rooms
                .get(room_id)
                .and_then(|room| room.pk_1201_round.as_ref())
                .map(|round| round.state.clone());
            match state {
                Some(ObservationState::Preparing(Some(deadline))) if now >= deadline => {
                    self.pk_1201_begin_round(room_id, now)?;
                }
                Some(ObservationState::Running) => {
                    self.pk_1201_timeout(room_id, now)?;
                }
                Some(ObservationState::Incomplete) => {
                    // Report cancellation after a peer leaves, without
                    // inventing a death, a winner, or a second round result.
                    if self.rooms.get(room_id).is_some_and(|room| {
                        room.members.values().all(|member| member.entered)
                    }) {
                        self.finish_pk_1201_room(room_id)?;
                    }
                }
                Some(ObservationState::Complete(_)) => {
                    let due = self
                        .rooms
                        .get(room_id)
                        .and_then(|room| room.pk_1201_round.as_ref())
                        .and_then(|round| round.transition_at)
                        .is_some_and(|due| now >= due);
                    if due {
                        let finished = self
                            .rooms
                            .get(room_id)
                            .and_then(|room| room.pk_1201_round.as_ref())
                            .is_some_and(|round| round.match_finished());
                        if finished {
                            self.finish_pk_1201_room(room_id)?;
                        } else {
                            self.pk_1201_handoff(room_id)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn finish_pk_1201_room(&mut self, room_id: RoomId) -> Result<(), IdentityError> {
        let room = self.rooms.get_mut(room_id).ok_or(IdentityError::WrongPhase)?;
        room.pk_1201_round.as_mut().ok_or(IdentityError::WrongPhase)?.state =
            ObservationState::Ended;
        room.accepting_entrants = false;
        let tickets = room.members.keys().copied().collect::<Vec<_>>();
        let wall = unix_millis()? as f64 / 1000.0;
        let end = crate::arena_infinite::encode_gameplay_state(3, wall, wall);
        for ticket in tickets {
            self.deliver(ticket, vec![end.clone()])?;
        }
        Ok(())
    }

    fn pk_1201_begin_round(&mut self, room_id: RoomId, now: Instant) -> Result<(), IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let profiles = identity_pk_1201_round_wire::profiles(self, room)?;
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let round = room
            .pk_1201_round
            .as_mut()
            .ok_or(IdentityError::WrongPhase)?;
        if !round.begin(profiles, now) {
            round.invalidate();
            eprintln!("pk 1201 preparation failed: actual two-player roster unavailable");
            return Ok(());
        }
        let wall = unix_millis()? as f64 / 1000.0;
        let frames =
            identity_pk_1201_round_wire::start(round, wall).ok_or(IdentityError::WrongPhase)?;
        room.pk_1201_combat_started = true;
        let tickets = room.members.keys().copied().collect::<Vec<_>>();
        for ticket in tickets {
            self.deliver(ticket, frames.clone())?;
        }
        Ok(())
    }

    fn pk_1201_timeout(&mut self, room_id: RoomId, now: Instant) -> Result<(), IdentityError> {
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let round = room
            .pk_1201_round
            .as_mut()
            .ok_or(IdentityError::WrongPhase)?;
        let Some(result) = round.timeout(now) else {
            return Ok(());
        };
        if !round.record_result(&result, now) {
            return Ok(());
        }
        let wall = unix_millis()? as f64 / 1000.0;
        let frames = identity_pk_1201_round_wire::result(round, &result, wall)
            .map_err(|_| IdentityError::Protocol)?;
        let tickets = room.members.keys().copied().collect::<Vec<_>>();
        for ticket in tickets {
            self.deliver(ticket, frames.clone())?;
        }
        Ok(())
    }

    fn pk_1201_handoff(&mut self, old_id: RoomId) -> Result<(), IdentityError> {
        let Some(old) = self.rooms.get(old_id) else {
            return Ok(());
        };
        if !self.capture_spectators.tickets_for_room(old_id).is_empty() {
            eprintln!("pk 1201 handoff paused: watcher migration is not implemented");
            return Ok(());
        }
        let Some(next_round) = old
            .pk_1201_round
            .as_ref()
            .and_then(|round| round.next_round())
        else {
            return Ok(());
        };
        if old.members.keys().any(|ticket| {
            !self
                .game_sessions
                .get(ticket)
                .and_then(Option::as_ref)
                .is_some_and(|game| {
                    game.arena == Some(old_id)
                        && game.phase == Phase::GameConnected
                        && game.disconnected_at.is_none()
                        && game.outbox.is_some()
                })
        }) {
            return Ok(());
        }
        let (new_id, tickets) = match self.prepare_pk_1201_successor(old_id) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("pk 1201 handoff preflight failed: {error}");
                return Ok(());
            }
        };
        let prepared = (|| -> Result<Vec<(MemberId, Vec<Vec<u8>>)>, IdentityError> {
            let mut all = Vec::new();
            for ticket in tickets {
                let player = self
                    .rooms
                    .get(new_id)
                    .and_then(|room| room.members.get(&ticket))
                    .ok_or(IdentityError::WrongPhase)?
                    .player
                    .id;
                let marker = self.arena_starter_skill_marker(player, new_id)?;
                let room = self
                    .rooms
                    .get_mut(new_id)
                    .ok_or(IdentityError::WrongPhase)?;
                let member = room
                    .members
                    .get_mut(&ticket)
                    .ok_or(IdentityError::WrongPhase)?;
                member.ready = true;
                let pose = (member.snapshot.pos, member.snapshot.rotation);
                let mut frames =
                    vec![crate::wire::encode_message_id(220).map_err(|_| IdentityError::Protocol)?];
                frames.extend(
                    room.entry_frames_with_player_pose(ticket, unix_millis()?, marker, Some(pose))
                        .map_err(|_| IdentityError::Protocol)?,
                );
                let member = room.members.get(&ticket).ok_or(IdentityError::WrongPhase)?;
                frames.extend(crate::arena::combat::shield_spawn_frames(
                    player.get() as u64,
                    &member.plan,
                ));
                all.push((ticket, frames));
            }
            Ok(all)
        })();
        let prepared = match prepared {
            Ok(value) => value,
            Err(error) => {
                for ticket in tickets {
                    self.rooms.leave(new_id, ticket);
                }
                eprintln!("pk 1201 handoff frame preflight failed: {error}");
                return Ok(());
            }
        };
        // All output must fit the existing saved sequence window before any
        // room or session changes. The actual saved count can only be lower.
        for (ticket, frames) in &prepared {
            let Some(game) = self.game_sessions.get(ticket).and_then(Option::as_ref) else {
                for ticket in tickets {
                    self.rooms.leave(new_id, ticket);
                }
                return Ok(());
            };
            let fits = u32::try_from(frames.len())
                .ok()
                .and_then(|count| game.next_sequence.checked_add(count.saturating_sub(1)))
                .is_some_and(|last| last <= crate::wire::MAX_HEADER_VALUE);
            if !fits {
                for ticket in tickets {
                    self.rooms.leave(new_id, ticket);
                }
                eprintln!("pk 1201 handoff paused: saved frame sequence is exhausted");
                return Ok(());
            }
        }
        {
            let room = self
                .rooms
                .get_mut(new_id)
                .ok_or(IdentityError::WrongPhase)?;
            room.pk_1201_round = Some(next_round);
            room.pk_1201_combat_started = true;
        }
        // Keep the connection, saved-frame cursor, outbox and logical room
        // chat/voice state. A new scene id and block ids isolate old actions.
        self.arena_chat.move_room(old_id, new_id);
        self.voice.move_room(old_id, new_id);
        self.private_actions.move_room(old_id, new_id);
        for ticket in tickets {
            self.rooms.leave(old_id, ticket);
        }
        self.discard_pk_1201_old_room_state(old_id);
        for (ticket, _) in &prepared {
            let game = self
                .game_sessions
                .get_mut(ticket)
                .and_then(Option::as_mut)
                .ok_or(IdentityError::WrongPhase)?;
            game.pk_1201_handoff = Some(super::Pk1201Handoff::Loading { old_scene: old_id });
            game.arena = Some(new_id);
            game.scene_id = new_id;
            game.phase = Phase::GameLoading;
            game.leaving_arena = true;
            game.retired_combat = None;
            game.physics_heartbeat = None;
        }
        for (ticket, frames) in prepared {
            self.deliver(ticket, frames)?;
        }
        Ok(())
    }

    fn discard_pk_1201_old_room_state(&mut self, room_id: RoomId) {
        self.mode_matches.remove(&room_id);
        self.infinite_bot_wait.remove(&room_id);
        self.skill_placements.remove(&room_id);
        self.projection_schedule.discard_room(room_id);
        self.combat_buffs.remove(&room_id);
        self.teleport_flights.remove(&room_id);
        self.aoi_missiles.remove(&room_id);
        self.remote_bombs.discard_room(room_id);
        self.bombardments.discard_room(room_id);
        self.pending_physics.remove(&room_id);
        self.shield_hit_last.retain(|key, _| key.0 != room_id);
        self.auto_gun_last_hit.retain(|key, _| key.0 != room_id);
        self.auto_gun_notes.retain(|key| key.0 != room_id);
        self.weapon_cd_gate.retain(|key, _| key.0 != room_id);
        self.ult_ready_gate.retain(|key, _| key.0 != room_id);
        self.entry_state_pending.retain(|key| key.0 != room_id);
        self.skill_extras.retain(|key, _| key.room != room_id);
        self.spectator_settled.remove(&room_id);
        self.activity_settled.remove(&room_id);
    }
}
