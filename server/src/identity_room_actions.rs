//! Authenticated in-game clan and room actions.
use super::identity_private_actions::{self as actions, ActionOutput, Features, Request, RoomView};
use super::*;

impl IdentityCore {
    pub(super) fn game_private_lobby_op(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let text = input.string()?;
        input.finish()?;
        let Some(request) = std::str::from_utf8(&text)
            .ok()
            .and_then(actions::parse_request)
        else {
            return Ok(Vec::new());
        };
        let guid = game.player.get() as u64;
        let room = game
            .arena
            .and_then(|id| self.private_room_view(id, Some(game), None));
        let room_id = room.as_ref().map(|room| room.id);
        let in_room = room
            .as_ref()
            .is_some_and(|room| room.members.iter().any(|member| member.guid == guid));
        let in_creative = room_id
            .and_then(|id| self.rooms.get(id))
            .is_some_and(crate::arena::ArenaRoom::is_creative);
        let output = match request {
            Ok(Request::Clan(command)) => {
                match self.store.execute_clan_action(game.player, command) {
                    Ok(outcome) => {
                        if let Some(change) = &outcome.refresh {
                            let (_, failed) =
                                self.notify_clan_change(change, Some(game.player.get()));
                            if failed > 0 {
                                // A committed action still receives its success reply.
                                eprintln!("game clan refresh failed for {failed} recipients");
                            }
                        }
                        actions::event(guid, outcome.event)
                    }
                    Err(failure) => {
                        if matches!(&failure, crate::clans::ClanError::Store(_)) {
                            eprintln!("game clan action storage failure");
                        }
                        actions::error(guid, crate::clans::game_error_message(&failure))
                    }
                }
            }
            Ok(
                Request::DuelInvite { .. } | Request::DuelAnswer { .. } | Request::DuelStop { .. },
            ) if !in_creative => actions::error(guid, "单挑仅在多人创造房间使用"),
            Ok(request) => {
                let clan = if request == Request::ClanGet {
                    match self.store.player_clan_snapshot(game.player) {
                        Ok(clan) => clan,
                        Err(error) => {
                            eprintln!("game clan read failed: {error}");
                            return self.emit_private_actions(
                                None,
                                Some(guid),
                                actions::error(guid, "暂时无法读取战队"),
                            );
                        }
                    }
                } else {
                    None
                };
                self.private_actions.apply(
                    guid,
                    request,
                    room.as_ref(),
                    Features {
                        clans: true,
                        duels: in_room && in_creative,
                        vote_kick: in_room,
                    },
                    clan,
                )
            }
            Err(message) => actions::error(guid, message),
        };
        self.emit_private_actions(room_id, Some(guid), output)
    }

    /// Notify only affected online players; no roster or application is carried
    /// by the notification. Clients request their current authorized snapshot.
    fn notify_clan_change(
        &mut self,
        change: &crate::clans::ClanRefresh,
        exclude: Option<i64>,
    ) -> (usize, usize) {
        let mut delivered = 0;
        let mut failed = 0;
        let mut seen = BTreeSet::new();
        let expected = change.clan_id.to_string();
        let review_player = change.review.as_ref().map(|review| review.player_id);
        for (player, should_be_member) in change
            .members
            .iter()
            .map(|id| (*id, true))
            .chain(change.departed.iter().map(|id| (*id, false)))
        {
            if Some(player) == exclude
                || Some(player) == review_player
                || !seen.insert(player)
                || self.online_clan_ticket(player).is_none()
            {
                continue;
            }
            let current = match self.store.player_clan_snapshot(PlayerId::from_i64(player)) {
                Ok(current) => current,
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };
            let is_member = current
                .as_ref()
                .and_then(|value| value.get("id"))
                .and_then(serde_json::Value::as_str)
                == Some(expected.as_str());
            if is_member != should_be_member {
                continue;
            }
            match self.notify_clan_player(player, "clan_member_refresh", "战队成员已更新") {
                Ok(true) => delivered += 1,
                Ok(false) => {}
                Err(_) => failed += 1,
            }
        }
        if let Some(review) = &change.review
            && Some(review.player_id) != exclude
        {
            let message = if review.approve {
                "你的入队申请已通过"
            } else {
                "你的入队申请已拒绝"
            };
            match self.notify_clan_player(review.player_id, "clan_review", message) {
                Ok(true) => delivered += 1,
                Ok(false) => {}
                Err(_) => failed += 1,
            }
        }
        (delivered, failed)
    }

    fn online_clan_ticket(&self, player: i64) -> Option<[u8; 32]> {
        self.game_sessions.iter().find_map(|(ticket, slot)| {
            let session = slot.as_ref()?;
            (session.player.get() == player
                && session.phase == Phase::GameConnected
                && session.outbox.is_some())
            .then_some(*ticket)
        })
    }

    fn notify_clan_player(
        &mut self,
        player: i64,
        op: &str,
        message: &str,
    ) -> Result<bool, IdentityError> {
        let Some(ticket) = self.online_clan_ticket(player) else {
            return Ok(false);
        };
        for delivery in actions::event(
            player as u64,
            serde_json::json!({"event":"clan_result", "op":op, "message":message}),
        )
        .deliveries
        {
            let body = crate::social_messages::encode_player_data(&delivery.json)
                .map_err(|_| IdentityError::Protocol)?;
            self.deliver(ticket, vec![body])?;
        }
        Ok(true)
    }

    /// Apply a committed admin edit to the online members named by its
    /// transaction. Membership is rechecked before sending, since the player
    /// may have left while the cross-process command waited in the queue.
    pub(super) fn live_clan_refresh(&mut self, command: &AdminCommand) -> Result<String, String> {
        if let Some(membership) = command.payload.get("membership") {
            let change: crate::clans::ClanRefresh = serde_json::from_value(membership.clone())
                .map_err(|_| "invalid clan membership refresh".to_owned())?;
            if !change.valid() {
                return Err("invalid clan membership refresh".to_owned());
            }
            let (delivered, failed) = self.notify_clan_change(&change, None);
            return if failed == 0 {
                Ok(format!(
                    "clan refresh delivered to {delivered} online members"
                ))
            } else {
                Err(format!(
                    "clan refresh delivered to {delivered} members; {failed} failed"
                ))
            };
        }
        let clan_id = command
            .payload
            .get("clan_id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| id.parse::<i64>().ok().is_some_and(|value| value > 0))
            .ok_or_else(|| "invalid clan id".to_owned())?;
        let values = command
            .payload
            .get("players")
            .and_then(serde_json::Value::as_array)
            .filter(|values| values.len() <= 50)
            .ok_or_else(|| "invalid clan recipients".to_owned())?;
        let players: Vec<i64> = values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .and_then(|id| id.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                    .ok_or_else(|| "invalid clan recipient".to_owned())
            })
            .collect::<Result<_, _>>()?;
        let mut delivered = 0;
        let mut failed = 0;
        for player in players {
            if self.online_clan_ticket(player).is_none() {
                continue;
            }
            let current = match self.store.player_clan_snapshot(PlayerId::from_i64(player)) {
                Ok(current) => current,
                Err(_) => {
                    failed += 1;
                    continue;
                }
            };
            if current
                .as_ref()
                .and_then(|value| value.get("id"))
                .and_then(serde_json::Value::as_str)
                != Some(clan_id)
            {
                continue;
            }
            match self.notify_clan_player(player, "clan_edit", "战队资料已更新") {
                Ok(true) => delivered += 1,
                Ok(false) => {}
                Err(_) => failed += 1,
            }
        }
        if failed == 0 {
            Ok(format!(
                "clan refresh delivered to {delivered} online members"
            ))
        } else {
            Err(format!(
                "clan refresh delivered to {delivered} members; {failed} failed"
            ))
        }
    }

    fn private_room_view(
        &self,
        room_id: u64,
        local: Option<&GameSession>,
        departing: Option<u64>,
    ) -> Option<RoomView> {
        let room = self.rooms.get(room_id)?;
        let members = room
            .members
            .iter()
            .filter_map(|(ticket, member)| {
                let guid = member.player.id.get() as u64;
                if !member.entered
                    || self.capture_spectators.contains(ticket)
                    || Some(guid) == departing
                {
                    return None;
                }
                let session = local
                    .filter(|game| game.ticket == *ticket)
                    .or_else(|| self.game_sessions.get(ticket).and_then(Option::as_ref))?;
                (session.phase == Phase::GameConnected
                    && session.arena == Some(room_id)
                    && session.outbox.is_some())
                .then(|| actions::RoomMember {
                    guid,
                    name: member.player.name.clone(),
                })
            })
            .collect();
        Some(RoomView {
            id: room_id,
            members,
        })
    }

    pub(super) fn private_member_departed(
        &mut self,
        room_id: u64,
        guid: u64,
    ) -> Result<(), IdentityError> {
        if self.private_actions.has_room(room_id)
            && let Some(room) = self.private_room_view(room_id, None, Some(guid))
        {
            let output = self.private_actions.leave(room_id, guid, &room.members);
            self.emit_private_actions(Some(room_id), None, output)?;
        }
        Ok(())
    }

    pub(super) fn tick_private_votes(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.private_actions.due_vote_rooms(now) {
            let members = self
                .private_room_view(room_id, None, None)
                .map(|room| room.members)
                .unwrap_or_default();
            let output = self.private_actions.expire_vote(room_id, now, &members);
            self.emit_private_actions(Some(room_id), None, output)?;
        }
        Ok(())
    }

    fn private_room_ticket(&self, room_id: u64, guid: u64) -> Option<crate::arena::MemberId> {
        let room = self.rooms.get(room_id)?;
        room.members.iter().find_map(|(ticket, member)| {
            if member.player.id.get() as u64 != guid {
                return None;
            }
            let session = self.game_sessions.get(ticket)?.as_ref()?;
            (session.arena == Some(room_id) && session.outbox.is_some()).then_some(*ticket)
        })
    }

    fn emit_private_actions(
        &mut self,
        room_id: Option<u64>,
        local: Option<u64>,
        output: ActionOutput,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if let Some(room_id) = room_id
            && let Some(room) = self
                .rooms
                .get_mut(room_id)
                .filter(|room| room.is_creative())
        {
            room.creative_duels = self.private_actions.duel_pairs(room_id);
        }
        let mut frames = Vec::new();
        for delivery in output.deliveries {
            let body = crate::social_messages::encode_player_data(&delivery.json)
                .map_err(|_| IdentityError::Protocol)?;
            if Some(delivery.to) == local {
                frames.push(encoded_response(body));
            } else if let Some(ticket) =
                room_id.and_then(|room_id| self.private_room_ticket(room_id, delivery.to))
            {
                self.deliver(ticket, vec![body])?;
            }
        }
        self.private_kicks.extend(output.kick);
        Ok(frames)
    }

    /// Run forced departures with the requester's GameSession restored so
    /// the ordinary scene-leave broadcast can reach every remaining player.
    pub(super) fn flush_private_kicks(&mut self) -> Result<(), IdentityError> {
        while let Some(kick) = self.private_kicks.pop() {
            let Some(ticket) = self.private_room_ticket(kick.room_id, kick.target) else {
                continue;
            };
            let mut game = self
                .game_sessions
                .get_mut(&ticket)
                .and_then(Option::take)
                .ok_or(IdentityError::WrongPhase)?;
            let result = self.game_scene_leave(&mut game, &[]);
            self.game_sessions.insert(ticket, Some(game));
            let bodies = result?.into_iter().map(|frame| frame.body).collect();
            self.deliver(ticket, bodies)?;
        }
        Ok(())
    }
}
