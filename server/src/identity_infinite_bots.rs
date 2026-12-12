use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::{GameSession, IdentityCore, IdentityError};
use crate::arena::{MemberId, RoomId};
use crate::arena_infinite::{ArenaPhase, is_infinite_arena};

const SOLO_WAIT: Duration = Duration::from_secs(600);
const CAPACITY_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// Per-room wait and bot-seat target for the 700 family.
#[derive(Default)]
pub(super) struct InfiniteBotWait {
    solo_since: Option<Instant>,
    reserved_humans: usize,
    target_bots: usize,
    capacity_checked_at: Option<Instant>,
    capacity_base: Option<usize>,
    capacity_is_room_limit: bool,
}

impl InfiniteBotWait {
    /// `entered_humans` counts scene ACKs; reservations also include humans
    /// still entering, and therefore interrupt the solo interval immediately.
    pub(super) fn target(
        &mut self,
        now: Instant,
        entered_humans: usize,
        reserved_humans: usize,
        capacity: usize,
        configured_bots: usize,
    ) -> usize {
        if reserved_humans == 0 {
            *self = Self::default();
            return 0;
        }

        let new_humans = reserved_humans.saturating_sub(self.reserved_humans);
        self.target_bots = self
            .target_bots
            .saturating_sub(new_humans)
            .min(configured_bots)
            .min(capacity.saturating_sub(reserved_humans));
        self.reserved_humans = reserved_humans;

        if entered_humans == 1 && reserved_humans == 1 {
            let solo_since = *self.solo_since.get_or_insert(now);
            if now.saturating_duration_since(solo_since) >= SOLO_WAIT {
                self.target_bots = configured_bots.min(capacity.saturating_sub(reserved_humans));
            }
        } else {
            self.solo_since = None;
        }
        self.target_bots
    }
}

impl IdentityCore {
    /// Capacity settings can change while no players join. Poll once per active
    /// mode and share that result with its rooms; an empty arena does no I/O.
    fn refresh_infinite_capacities(&mut self, now: Instant) -> Result<(), IdentityError> {
        let mut active: BTreeMap<u16, Vec<RoomId>> = BTreeMap::new();
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get(room_id) else {
                continue;
            };
            if is_infinite_arena(room.match_type())
                && !room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == ArenaPhase::Ended)
                && room
                    .members
                    .keys()
                    .any(|ticket| !self.capture_spectators.contains(ticket))
            {
                active.entry(room.match_type()).or_default().push(room_id);
            }
        }

        for (match_type, rooms) in active {
            // A newly joined room already has the configured limit from the
            // join path; it must not trigger another read within this second.
            let checked = rooms
                .iter()
                .filter_map(|room_id| self.infinite_bot_wait.get(room_id)?.capacity_checked_at)
                .max();
            if checked.is_some_and(|checked| {
                now.saturating_duration_since(checked) < CAPACITY_REFRESH_INTERVAL
            }) {
                continue;
            }
            // MAX is outside the accepted 1..=255 range, so it identifies
            // absence of an override without a separate settings query.
            let configured = self
                .store
                .arena_capacity(match_type, usize::MAX)
                .map_err(IdentityError::Store)?;
            for room_id in &rooms {
                let Some(room) = self.rooms.get(*room_id) else {
                    continue;
                };
                let wait = self.infinite_bot_wait.entry(*room_id).or_default();
                if wait.capacity_base.is_none() {
                    let fallback =
                        crate::world::arena_room_capacity(match_type).unwrap_or(room.capacity);
                    let (base, is_room_limit) = match room.lobby_room_id() {
                        Some(id) => match crate::lobby_rooms::find_room(id) {
                            Some(entry) => (entry.capacity.unwrap_or(fallback), false),
                            None => {
                                let base = match self.lobby.as_ref() {
                                    Some(lobby) => lobby
                                        .custom_room(id)
                                        .map_err(IdentityError::Store)?
                                        .and_then(|entry| entry.capacity)
                                        .unwrap_or(room.capacity),
                                    None => room.capacity,
                                };
                                (base, true)
                            }
                        },
                        None if room.party_editor.is_some() => (room.capacity, true),
                        None => (fallback, false),
                    };
                    wait.capacity_base = Some(base);
                    wait.capacity_is_room_limit = is_room_limit;
                }
                let base = wait.capacity_base.expect("capacity base initialized");
                let capacity = if configured == usize::MAX {
                    base
                } else if wait.capacity_is_room_limit {
                    configured.min(base)
                } else {
                    configured
                };
                wait.capacity_checked_at = Some(now);
                if let Some(room) = self.rooms.get_mut(*room_id) {
                    room.capacity = capacity;
                }
            }
        }
        Ok(())
    }

    pub(super) fn update_infinite_bot_target(
        &mut self,
        room_id: RoomId,
        local: Option<MemberId>,
        now: Instant,
    ) -> Result<Option<(usize, usize)>, IdentityError> {
        let Some(room) = self
            .rooms
            .get(room_id)
            .filter(|room| is_infinite_arena(room.match_type()))
        else {
            return Ok(None);
        };
        if room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == ArenaPhase::Ended)
        {
            self.infinite_bot_wait.remove(&room_id);
            return Ok(Some((0, 0)));
        }
        let mut entered = 0;
        let mut reserved = 0;
        for (ticket, member) in &room.members {
            if self.capture_spectators.contains(ticket) {
                continue;
            }
            reserved += 1;
            if member.entered
                && (Some(*ticket) == local
                    || self
                        .game_sessions
                        .get(ticket)
                        .and_then(Option::as_ref)
                        .is_some_and(|session: &GameSession| session.outbox.is_some()))
            {
                entered += 1;
            }
        }
        let capacity = room.capacity;
        let wait = self.infinite_bot_wait.entry(room_id).or_default();
        let desired = wait.target(now, entered, reserved, capacity, self.arena_bot_count);
        Ok(Some((reserved, desired)))
    }

    pub(super) fn tick_infinite_bot_wait(&mut self, now: Instant) -> Result<(), IdentityError> {
        self.infinite_bot_wait
            .retain(|id, _| self.rooms.get(*id).is_some());
        self.refresh_infinite_capacities(now)?;
        for room_id in self.rooms.ids() {
            if let Some((_, desired)) = self.update_infinite_bot_target(room_id, None, now)?
                && self
                    .rooms
                    .get(room_id)
                    .is_some_and(|room| room.bots.guids().len() != desired)
            {
                self.reconcile_room_bots_at(room_id, None, now)?;
            }
        }
        Ok(())
    }
}


