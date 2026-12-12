//! Waiting-room entry from the social lobby and the regular home scene.
use super::*;

pub(super) enum LobbyRoomReturn {
    Spectator(u64),
    Join(Vec<u8>),
    Match(u16),
}

impl IdentityCore {
    pub(super) fn game_match_request(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let match_type = input.u16()?;
        input.finish()?;
        // The home scene must be acknowledged before the next room can load.
        // Repeated taps during that handoff belong to the original request.
        if matches!(game.lobby_room_return, Some(LobbyRoomReturn::Match(_))) {
            return Ok(Vec::new());
        }
        if match_type != 0 && self.is_social_lobby(game) {
            if crate::arena_messages::private_match_scene(match_type).is_none() {
                return Ok(vec![encoded_response(
                    crate::arena_messages::encode_matching_clear(),
                )]);
            }
            let output = self.game_scene_leave(game, &[])?;
            game.lobby_room_return = Some(LobbyRoomReturn::Match(match_type));
            return Ok(output);
        }
        self.start_requested_match(game, match_type)
    }

    pub(super) fn start_requested_match(
        &mut self,
        game: &mut GameSession,
        match_type: u16,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if let Some(frames) = self.game_team_match(game, match_type)? {
            return Ok(frames);
        }
        self.game_match_enter(game, match_type, None)
    }

    pub(super) fn is_social_lobby(&self, game: &GameSession) -> bool {
        game.phase == Phase::GameConnected
            && game.trial.is_none()
            && game
                .arena
                .and_then(|id| self.rooms.get(id))
                .is_some_and(|room| {
                    room.match_type() == 0
                        && room.lobby_room_id() == Some(crate::lobby_rooms::LOBBY_ROOM_ID)
                })
    }

    pub(super) fn game_join_room_request(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.arena.is_none() {
            return self.game_join_room(game, payload);
        }
        if !self.is_social_lobby(game) {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let room_id = input.u64()?;
        input.u64()?;
        input.u8()?;
        input.finish()?;
        let Some(lobby) = self.lobby.as_ref() else {
            return Err(IdentityError::WrongPhase);
        };
        if lobby
            .room_lookup(room_id)
            .map_err(IdentityError::Store)?
            .is_none()
        {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(2903),
            )]);
        }

        // Match the spectator return flow: finish this request only after the
        // client's home-scene ACK. Reuse the original join handler at that point.
        let output = self.game_scene_leave(game, &[])?;
        game.lobby_room_return = Some(LobbyRoomReturn::Join(payload.to_vec()));
        Ok(output)
    }

    /// Enter a waiting room; watching is a separate operation after its panel loads.
    pub(super) fn game_join_room(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.phase != Phase::GameConnected || game.arena.is_some() || game.trial.is_some() {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let room_id = input.u64()?;
        let target_seat = input.u64()?;
        let _op_mode = input.u8()?;
        input.finish()?;
        let Some(lobby) = self.lobby.as_ref() else {
            return Err(IdentityError::WrongPhase);
        };
        let Some(room) = lobby.room_lookup(room_id).map_err(IdentityError::Store)? else {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(2903),
            )]);
        };
        if !lobby
            .enter_waiting_room(game.player, &game.ticket, room.id)
            .map_err(IdentityError::Store)?
        {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(2903),
            )]);
        }
        lobby
            .leave_watcher(game.player)
            .map_err(IdentityError::Store)?;
        if target_seat > 0 {
            lobby
                .set_seat(game.player, target_seat - 1)
                .map_err(IdentityError::Store)?;
        }
        let Some(state) = self.room_state_info(room.id)? else {
            return Err(IdentityError::WrongPhase);
        };
        let mut output = vec![encoded_response(
            crate::capture_spectator::encode_join_room_success(&state)
                .map_err(|_| IdentityError::Protocol)?,
        )];
        output.extend(self.broadcast_room_state(
            room.id,
            crate::capture_spectator::ROOM_SYNC_ON_JOIN,
            Some(game.ticket),
        )?);
        Ok(output)
    }
}
