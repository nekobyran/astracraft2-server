//! Temporary 600 matchmaking groups; separate from persistent clans and rooms.

use super::*;

const TEAM_MATCH: u16 = 600;
const TEAM_MAX: usize = 3;
const STATUS_ONLINE: u8 = 1;
const STATUS_READY: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
struct MatchTeam {
    leader: u64,
    members: Vec<u64>,
    ready: BTreeSet<u64>,
}

impl MatchTeam {
    fn is_ready(&self, player: u64) -> bool {
        self.ready.contains(&player)
    }

    fn status(&self, player: u64) -> u8 {
        STATUS_ONLINE
            | if self.is_ready(player) {
                STATUS_READY
            } else {
                0
            }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TeamError {
    InvalidInvitation,
    AlreadyGrouped,
    NotMember,
    NotLeader,
    NotReady,
    Full,
}

/// In-memory matchmaking state. A disconnected transport can reattach to its
/// saved game session; this state never writes to the persistent clan store.
#[derive(Clone, Default)]
pub(super) struct MatchTeams {
    invitations: BTreeSet<(u64, u64)>, // (invitee, inviter)
    teams: BTreeMap<u64, MatchTeam>,   // private-server id is the leader guid
    membership: BTreeMap<u64, u64>,    // player -> team id
}

struct TeamAdmission {
    player: PlayerId,
    ticket: [u8; 32],
    pending_room: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TeamNotification {
    Left { to: u64 },
    MemberLeft { to: u64, member: u64 },
    InviteRemoved { to: u64, inviter: u64 },
}

impl TeamNotification {
    fn recipient(self) -> u64 {
        match self {
            Self::Left { to } | Self::MemberLeft { to, .. } | Self::InviteRemoved { to, .. } => to,
        }
    }
}

impl MatchTeams {
    fn team_for(&self, player: u64) -> Option<&MatchTeam> {
        self.teams.get(self.membership.get(&player)?)
    }

    fn invite(&mut self, inviter: u64, invitee: u64) -> Result<(), TeamError> {
        if inviter == 0 || invitee == 0 || inviter == invitee {
            return Err(TeamError::InvalidInvitation);
        }
        if self.membership.contains_key(&invitee) {
            return Err(TeamError::AlreadyGrouped);
        }
        if let Some(team) = self.team_for(inviter) {
            if team.leader != inviter {
                return Err(TeamError::NotLeader);
            }
            if team.members.len() >= TEAM_MAX {
                return Err(TeamError::Full);
            }
        }
        self.invitations.insert((invitee, inviter));
        Ok(())
    }

    fn accept(&mut self, invitee: u64, inviter: u64) -> Result<(MatchTeam, bool), TeamError> {
        if !self.invitations.contains(&(invitee, inviter)) {
            return Err(TeamError::InvalidInvitation);
        }
        if self.membership.contains_key(&invitee) {
            return Err(TeamError::AlreadyGrouped);
        }
        let team_id = self.membership.get(&inviter).copied().unwrap_or(inviter);
        let created = !self.teams.contains_key(&team_id);
        if let Some(team) = self.teams.get(&team_id) {
            if team.leader != inviter {
                return Err(TeamError::NotLeader);
            }
            if team.members.len() >= TEAM_MAX {
                return Err(TeamError::Full);
            }
        }
        let team = self.teams.entry(team_id).or_insert_with(|| MatchTeam {
            leader: inviter,
            members: vec![inviter],
            ready: BTreeSet::new(),
        });
        team.members.push(invitee);
        self.membership.insert(inviter, team_id);
        self.membership.insert(invitee, team_id);
        self.invitations
            .retain(|(recipient, sender)| *recipient != invitee && *sender != invitee);
        Ok((team.clone(), created))
    }

    fn reject(&mut self, invitee: u64, inviter: u64) -> bool {
        self.invitations.remove(&(invitee, inviter))
    }

    fn ready(&mut self, player: u64, ready: bool) -> Result<MatchTeam, TeamError> {
        let team_id = *self.membership.get(&player).ok_or(TeamError::NotMember)?;
        let team = self.teams.get_mut(&team_id).ok_or(TeamError::NotMember)?;
        if ready {
            team.ready.insert(player);
        } else {
            team.ready.remove(&player);
        }
        Ok(team.clone())
    }

    fn start_members(&self, leader: u64) -> Result<Vec<u64>, TeamError> {
        let team = self.team_for(leader).ok_or(TeamError::InvalidInvitation)?;
        if team.leader != leader {
            return Err(TeamError::NotLeader);
        }
        if team
            .members
            .iter()
            .any(|member| *member != leader && !team.is_ready(*member))
        {
            return Err(TeamError::NotReady);
        }
        Ok(team.members.clone())
    }

    /// Private-server policy: a departing leader disbands the team; a team
    /// with only one member left is also disbanded. Other departures retain
    /// the original leader and notify the remaining members.
    fn leave(&mut self, player: u64) -> Vec<TeamNotification> {
        let mut output = self
            .invitations
            .iter()
            .filter_map(|&(recipient, inviter)| {
                (inviter == player && recipient != player).then_some(
                    TeamNotification::InviteRemoved {
                        to: recipient,
                        inviter,
                    },
                )
            })
            .collect::<Vec<_>>();
        self.invitations
            .retain(|(recipient, inviter)| *recipient != player && *inviter != player);
        let Some(team_id) = self.membership.get(&player).copied() else {
            return output;
        };
        let Some(team) = self.teams.get(&team_id) else {
            self.membership.remove(&player);
            return output;
        };
        if team.leader == player || team.members.len() <= 2 {
            let team = self.teams.remove(&team_id).expect("team was just found");
            for member in team.members {
                self.membership.remove(&member);
                output.push(TeamNotification::Left { to: member });
            }
        } else {
            let team = self.teams.get_mut(&team_id).expect("team was just found");
            team.members.retain(|member| *member != player);
            team.ready.remove(&player);
            self.membership.remove(&player);
            output.push(TeamNotification::Left { to: player });
            output.extend(
                team.members
                    .iter()
                    .copied()
                    .map(|to| TeamNotification::MemberLeft { to, member: player }),
            );
        }
        output
    }
}

fn denied() -> Result<Vec<ClearFrame>, IdentityError> {
    // The native friend-invitation failure path displays message 2112.
    let mut body = fields::encode_u32(2112);
    body.extend(fields::encode_uleb32(0));
    Ok(vec![response(42, body)?])
}

fn matching_clear() -> Vec<ClearFrame> {
    vec![encoded_response(
        crate::arena_messages::encode_matching_clear(),
    )]
}

fn invite_frame(profile: &SocialProfile) -> Result<Vec<u8>, IdentityError> {
    let mut body = wire::encode_message_id(461).map_err(|_| IdentityError::Protocol)?;
    body.extend(fields::encode_u64(profile.guid));
    body.extend(
        fields::encode_string(profile.name.as_bytes()).map_err(|_| IdentityError::Protocol)?,
    );
    Ok(body)
}

fn invitation_removed(inviter: u64) -> Result<Vec<u8>, IdentityError> {
    let mut body = wire::encode_message_id(462).map_err(|_| IdentityError::Protocol)?;
    body.extend(fields::encode_u64(inviter));
    Ok(body)
}

fn member_info(profile: &SocialProfile, status: u8) -> Result<Vec<u8>, IdentityError> {
    let mut body = fields::encode_u64(profile.guid);
    body.extend(
        fields::encode_string(profile.name.as_bytes()).map_err(|_| IdentityError::Protocol)?,
    );
    body.push(status);
    body.extend(fields::encode_u32(profile.head_type_id));
    body.extend(fields::encode_u32(profile.head_frame));
    // The current social profile exposes no tier or master-match count.
    body.extend(fields::encode_u32(0));
    body.extend(fields::encode_u32(0));
    Ok(body)
}

fn joined_frame(team: &MatchTeam, profiles: &[SocialProfile]) -> Result<Vec<u8>, IdentityError> {
    if team.members.len() != profiles.len() {
        return Err(IdentityError::Protocol);
    }
    let mut body = wire::encode_message_id(451).map_err(|_| IdentityError::Protocol)?;
    // Team ids are private-server state; using the current leader is unique.
    body.extend(fields::encode_u64(team.leader));
    body.extend(fields::encode_u64(team.leader));
    body.extend(fields::encode_u16(TEAM_MATCH));
    body.push(0); // want_merge
    body.extend(fields::encode_uleb32(team.members.len()));
    for (&member, profile) in team.members.iter().zip(profiles) {
        if member != profile.guid {
            return Err(IdentityError::Protocol);
        }
        body.extend(member_info(profile, team.status(member))?);
    }
    Ok(body)
}

fn member_joined_frame(profile: &SocialProfile) -> Result<Vec<u8>, IdentityError> {
    let mut body = wire::encode_message_id(454).map_err(|_| IdentityError::Protocol)?;
    body.extend(member_info(profile, STATUS_ONLINE)?);
    Ok(body)
}

fn member_status_frame(member: u64, status: u8) -> Result<Vec<u8>, IdentityError> {
    let mut body = wire::encode_message_id(456).map_err(|_| IdentityError::Protocol)?;
    body.extend(fields::encode_u64(member));
    body.push(status);
    Ok(body)
}

fn team_notification_frame(notification: TeamNotification) -> Result<Vec<u8>, IdentityError> {
    match notification {
        TeamNotification::Left { .. } => {
            wire::encode_message_id(452).map_err(|_| IdentityError::Protocol)
        }
        TeamNotification::MemberLeft { member, .. } => {
            let mut body = wire::encode_message_id(455).map_err(|_| IdentityError::Protocol)?;
            body.extend(fields::encode_u64(member));
            Ok(body)
        }
        TeamNotification::InviteRemoved { inviter, .. } => invitation_removed(inviter),
    }
}

impl IdentityCore {
    fn team_home_available(&self, game: &GameSession) -> bool {
        game.phase == Phase::GameConnected
            && game.scene_id == self.world.scene_id()
            && game.arena.is_none()
            && game.trial.is_none()
            && game.outbox.is_some()
    }

    fn online_team_ticket(&self, guid: u64) -> Option<[u8; 32]> {
        let ticket = self.session_ticket_for_guid(guid)?;
        let game = self.game_sessions.get(&ticket)?.as_ref()?;
        self.team_home_available(game).then_some(ticket)
    }

    fn connected_team_ticket(&self, guid: u64) -> Option<[u8; 32]> {
        let ticket = self.session_ticket_for_guid(guid)?;
        self.game_sessions.get(&ticket)?.as_ref()?.outbox.as_ref()?;
        Some(ticket)
    }

    fn team_profiles(&self, team: &MatchTeam) -> Result<Vec<SocialProfile>, IdentityError> {
        team.members
            .iter()
            .map(|guid| {
                let id = i64::try_from(*guid).map_err(|_| IdentityError::Protocol)?;
                self.social_profile(PlayerId::from_i64(id))
            })
            .collect()
    }

    /// Game1252: native IDL carries target guid and match type.
    pub(super) fn game_team_invite(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let invitee = input.u64()?;
        let match_type = input.u16()?;
        input.finish()?;
        if match_type != TEAM_MATCH {
            // Unsupported team modes keep the previous unhandled behavior.
            return Ok(Vec::new());
        }
        if !self.team_home_available(game) {
            return denied();
        }
        let Some(ticket) = self.online_team_ticket(invitee) else {
            return denied();
        };
        let inviter = game.player.get() as u64;
        let profile = self.social_profile(game.player)?;
        let invitation = invite_frame(&profile)?;
        if self.match_teams.invite(inviter, invitee).is_err() {
            return denied();
        }
        if let Err(error) = self.deliver(ticket, vec![invitation]) {
            self.match_teams.invitations.remove(&(invitee, inviter));
            return Err(error);
        }
        Ok(Vec::new())
    }

    /// Game1253: accept only an existing invitation from a live local leader.
    pub(super) fn game_team_accept(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let inviter = input.u64()?;
        input.finish()?;
        if !self.team_home_available(game) || self.online_team_ticket(inviter).is_none() {
            return denied();
        }
        let invitee = game.player.get() as u64;
        if self.match_teams.team_for(inviter).is_some_and(|team| {
            team.members
                .iter()
                .any(|member| self.online_team_ticket(*member).is_none())
        }) {
            return denied();
        }
        let mut next_teams = self.match_teams.clone();
        let (team, created) = match next_teams.accept(invitee, inviter) {
            Ok(value) => value,
            Err(_) => return denied(),
        };
        let profiles = self.team_profiles(&team)?;
        let full = joined_frame(&team, &profiles)?;
        let new_profile = profiles.last().ok_or(IdentityError::Protocol)?;
        let incremental = member_joined_frame(new_profile)?;
        self.match_teams = next_teams;
        for &member in team.members.iter().filter(|member| **member != invitee) {
            let ticket = self
                .online_team_ticket(member)
                .ok_or(IdentityError::WrongPhase)?;
            self.deliver(
                ticket,
                vec![if created {
                    full.clone()
                } else {
                    incremental.clone()
                }],
            )?;
        }
        Ok(vec![
            encoded_response(invitation_removed(inviter)?),
            encoded_response(full),
        ])
    }

    /// Game1254 rejects one pending invitation and removes its client entry.
    pub(super) fn game_team_reject(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let inviter = input.u64()?;
        input.finish()?;
        if self.match_teams.reject(game.player.get() as u64, inviter) {
            return Ok(vec![encoded_response(invitation_removed(inviter)?)]);
        }
        Ok(Vec::new())
    }

    /// Game1203 is also the lobby ready toggle; arena acknowledgements fall
    /// through to the existing handler when this returns None.
    pub(super) fn game_team_ready(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Option<Vec<ClearFrame>>, IdentityError> {
        let player = game.player.get() as u64;
        if game.arena.is_some() || self.match_teams.team_for(player).is_none() {
            return Ok(None);
        }
        let mut input = Reader::new(payload);
        let value = input.u8()?;
        input.finish()?;
        if value > 1 {
            return Err(IdentityError::Protocol);
        }
        if !self.team_home_available(game)
            || self.match_teams.team_for(player).is_some_and(|team| {
                team.members
                    .iter()
                    .any(|member| *member != player && self.online_team_ticket(*member).is_none())
            })
        {
            return Ok(Some(denied()?));
        }
        let team = self
            .match_teams
            .ready(player, value != 0)
            .map_err(|_| IdentityError::WrongPhase)?;
        let body = member_status_frame(player, team.status(player))?;
        for &member in team.members.iter().filter(|member| **member != player) {
            if let Some(ticket) = self.online_team_ticket(member) {
                self.deliver(ticket, vec![body.clone()])?;
            }
        }
        Ok(Some(vec![encoded_response(body)]))
    }

    fn leave_team_and_notify(
        &mut self,
        player: u64,
        current: Option<u64>,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let notifications = self.match_teams.leave(player);
        let mut output = Vec::new();
        for notification in notifications {
            let target = notification.recipient();
            let body = team_notification_frame(notification)?;
            if Some(target) == current {
                output.push(encoded_response(body));
            } else if let Some(ticket) = self.connected_team_ticket(target) {
                self.deliver(ticket, vec![body])?;
            }
        }
        Ok(output)
    }

    /// Game1251 has an empty body and removes the sender's temporary team.
    pub(super) fn game_team_leave(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        let player = game.player.get() as u64;
        self.leave_team_and_notify(player, Some(player))
    }

    /// Call only after disconnect_connection has confirmed this is the
    /// active transport and detached its outbox. Arena membership is separate.
    pub(super) fn game_team_disconnect(&mut self, player: u64) -> Result<(), IdentityError> {
        self.leave_team_and_notify(player, None)?;
        Ok(())
    }

    // Validate every player's existing 600 entry requirements before moving
    // any session. The rollback uses the empty lobby membership as its source
    // state; players already using a room remain on that existing path.
    fn team_admission(
        &self,
        game: &GameSession,
        room: &crate::lobby_rooms::LobbyRoom,
    ) -> Result<Option<TeamAdmission>, IdentityError> {
        if !self.team_home_available(game) {
            return Ok(None);
        }
        let pending_room = if let Some(lobby) = self.lobby.as_ref() {
            if lobby
                .member_room(game.player)
                .map_err(IdentityError::Store)?
                .is_some()
            {
                return Ok(None);
            }
            lobby
                .pending_room(game.player)
                .map_err(IdentityError::Store)?
        } else {
            None
        };
        if pending_room.is_some_and(|id| id != room.id) {
            return Ok(None);
        }
        let Some(index) = self
            .store
            .active_combat_blueprint(game.player)
            .map_err(IdentityError::Store)?
        else {
            return Ok(None);
        };
        let plan = self.bind_combat_entry_plan(self.stored_plan(game.player, index)?);
        let instantiated = crate::arena::instantiate_blueprint(&plan);
        if crate::lobby_rooms::blueprint_load(&self.config.combat, &instantiated) > room.load_limit
            || self
                .config
                .combat
                .initial_health(
                    crate::blueprints::garage_mode(instantiated.id),
                    &instantiated,
                )
                .is_err()
        {
            return Ok(None);
        }
        self.store.load(game.player).map_err(IdentityError::Store)?;
        self.starter_skill_marker(game.player)?;
        Ok(Some(TeamAdmission {
            player: game.player,
            ticket: game.ticket,
            pending_room,
        }))
    }

    fn undo_team_admission(
        &mut self,
        game: &mut GameSession,
        admission: &TeamAdmission,
    ) -> Result<(), IdentityError> {
        if let Some(room_id) = game.arena.take() {
            if let Some(mode) = self.mode_matches.get_mut(&room_id) {
                mode.remove(admission.player.get() as u64);
            }
            self.rooms.leave(room_id, admission.ticket);
            if self.rooms.get(room_id).is_none() {
                self.mode_matches.remove(&room_id);
            }
        }
        game.scene_id = self.world.scene_id();
        game.phase = Phase::GameConnected;
        if let Some(lobby) = self.lobby.as_ref() {
            if lobby
                .member_room(admission.player)
                .map_err(IdentityError::Store)?
                .is_some()
            {
                lobby
                    .leave_room(admission.player)
                    .map_err(IdentityError::Store)?;
            }
            if let Some(room_id) = admission.pending_room {
                lobby
                    .join_pending(admission.player, room_id)
                    .map_err(IdentityError::Store)?;
            }
        }
        Ok(())
    }

    fn rollback_team_match(
        &mut self,
        game: &mut GameSession,
        admissions: &[TeamAdmission],
        attempted: usize,
        reservation_room: Option<crate::arena::RoomId>,
    ) -> Result<(), IdentityError> {
        if let Some(room_id) = reservation_room
            && let Some(mode) = self.mode_matches.get_mut(&room_id)
        {
            for admission in admissions {
                mode.remove(admission.player.get() as u64);
            }
        }
        let mut failure = self.undo_team_admission(game, &admissions[0]).err();
        for admission in admissions.iter().take(attempted).skip(1) {
            let Some(mut peer) = self
                .game_sessions
                .get_mut(&admission.ticket)
                .and_then(Option::take)
            else {
                if failure.is_none() {
                    failure = Some(IdentityError::WrongPhase);
                }
                continue;
            };
            let result = self.undo_team_admission(&mut peer, admission);
            if let Some(slot) = self.game_sessions.get_mut(&admission.ticket) {
                *slot = Some(peer);
            }
            if failure.is_none() {
                failure = result.err();
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// A 600 group enters through the existing public matchmaking path. Hold
    /// all output until everyone has joined the same room; a failed leader
    /// never starts processing the remaining members.
    pub(super) fn game_team_match(
        &mut self,
        game: &mut GameSession,
        match_type: u16,
    ) -> Result<Option<Vec<ClearFrame>>, IdentityError> {
        let player = game.player.get() as u64;
        if game.arena.is_some() || self.match_teams.team_for(player).is_none() {
            return Ok(None);
        }
        if match_type != TEAM_MATCH {
            return Ok(None);
        }
        let members = match self.match_teams.start_members(player) {
            Ok(members) => members,
            Err(_) => return Ok(Some(matching_clear())),
        };
        let Some(room) = crate::lobby_rooms::room_for_match_type(TEAM_MATCH) else {
            return Ok(Some(matching_clear()));
        };
        let Some(owner) = self.team_admission(game, &room)? else {
            return Ok(Some(matching_clear()));
        };
        let mut admissions = vec![owner];
        for &guid in members.iter().skip(1) {
            let Some(ticket) = self.online_team_ticket(guid) else {
                return Ok(Some(matching_clear()));
            };
            let peer = self
                .game_sessions
                .get(&ticket)
                .and_then(Option::as_ref)
                .ok_or(IdentityError::WrongPhase)?;
            let Some(admission) = self.team_admission(peer, &room)? else {
                return Ok(Some(matching_clear()));
            };
            admissions.push(admission);
        }
        // Match exactly the first eligible public room used by join_lobby_room.
        let existing = self.rooms.ids().into_iter().find(|&id| {
            self.rooms.get(id).is_some_and(|candidate| {
                candidate.lobby_room_id() == Some(room.id)
                    && candidate.match_type() == TEAM_MATCH
                    && candidate.accepting_entrants
                    && candidate.members.len() < candidate.capacity
                    && !candidate
                        .members
                        .values()
                        .any(|member| member.player.id == game.player)
            })
        });
        if let Some(room_id) = existing {
            let candidate = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            if candidate.capacity - candidate.members.len() < members.len() {
                return Ok(Some(matching_clear()));
            }
            let mode = self
                .mode_matches
                .get_mut(&room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if members.iter().any(|guid| {
                mode.capture_seat(*guid).is_some() || mode.participant_team(*guid).is_some()
            }) || mode.reserve_capture_group(&members).is_none()
            {
                return Ok(Some(matching_clear()));
            }
        }

        let owner_result = self.game_match_enter(game, TEAM_MATCH, None);
        let owner_room = game.arena;
        let owner_valid = owner_result.is_ok()
            && owner_room.is_some()
            && existing.is_none_or(|room_id| Some(room_id) == owner_room)
            && owner_room
                .and_then(|id| self.rooms.get(id))
                .is_some_and(|actual| actual.match_type() == TEAM_MATCH);
        if !owner_valid {
            self.rollback_team_match(game, &admissions, 1, existing)?;
            return match owner_result {
                Ok(frames) if owner_room.is_none() => Ok(Some(frames)),
                Ok(_) => Err(IdentityError::Protocol),
                Err(error) => Err(error),
            };
        }
        let room_id = owner_room.ok_or(IdentityError::WrongPhase)?;
        if existing.is_none() {
            let reserved = self
                .mode_matches
                .get_mut(&room_id)
                .and_then(|mode| mode.reserve_capture_group(&members))
                .is_some();
            if !reserved {
                self.rollback_team_match(game, &admissions, 1, Some(room_id))?;
                return Ok(Some(matching_clear()));
            }
        }

        let mut staged = Vec::new();
        for (index, admission) in admissions.iter().enumerate().skip(1) {
            let Some(mut peer) = self
                .game_sessions
                .get_mut(&admission.ticket)
                .and_then(Option::take)
            else {
                self.rollback_team_match(game, &admissions, index, Some(room_id))?;
                return Ok(Some(matching_clear()));
            };
            let result = self.game_match_enter(&mut peer, TEAM_MATCH, None);
            let joined = peer.arena == Some(room_id);
            if let Some(slot) = self.game_sessions.get_mut(&admission.ticket) {
                *slot = Some(peer);
            }
            match result {
                Ok(frames) if joined => staged.push((admission.ticket, frames)),
                Ok(_) => {
                    self.rollback_team_match(game, &admissions, index + 1, Some(room_id))?;
                    return Ok(Some(matching_clear()));
                }
                Err(error) => {
                    self.rollback_team_match(game, &admissions, index + 1, Some(room_id))?;
                    return Err(error);
                }
            }
        }
        for (ticket, frames) in staged {
            self.deliver_frames(ticket, frames)?;
        }
        Ok(Some(owner_result?))
    }
}


