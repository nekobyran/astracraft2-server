//! Atomic same-side reservations for temporary 600 matchmaking groups.

use super::{
    BLUE_TEAM, CAPTURE_SEATS_PER_TEAM, CaptureSeat, MATCH_CAPTURE_600, ModeMatch, RED_TEAM,
};
use std::collections::BTreeSet;

impl ModeMatch {
    /// Reserve different lanes on one side, preserving any member's existing
    /// seat. The reservation is all-or-none and does not create participants.
    pub fn reserve_capture_group(&mut self, members: &[u64]) -> Option<u8> {
        let unique: BTreeSet<u64> = members.iter().copied().collect();
        if self.rule.match_type != MATCH_CAPTURE_600
            || members.is_empty()
            || members.len() > CAPTURE_SEATS_PER_TEAM
            || unique.len() != members.len()
            || unique.contains(&0)
        {
            return None;
        }

        let count = |team| {
            self.capture_seats
                .values()
                .filter(|seat| seat.team == team)
                .count()
        };
        let order = if count(BLUE_TEAM) <= count(RED_TEAM) {
            [BLUE_TEAM, RED_TEAM]
        } else {
            [RED_TEAM, BLUE_TEAM]
        };
        for team in order {
            if members.iter().any(|guid| {
                self.capture_seats
                    .get(guid)
                    .is_some_and(|seat| seat.team != team)
                    || self
                        .participants
                        .get(guid)
                        .is_some_and(|state| state.team != team)
            }) {
                continue;
            }
            let mut occupied = [false; CAPTURE_SEATS_PER_TEAM];
            let mut valid = true;
            for seat in self.capture_seats.values().filter(|seat| seat.team == team) {
                let lane = usize::from(seat.lane);
                if lane >= occupied.len() || occupied[lane] {
                    valid = false;
                    break;
                }
                occupied[lane] = true;
            }
            if !valid {
                continue;
            }
            let mut new_seats = Vec::new();
            for &guid in members {
                if self.capture_seats.contains_key(&guid) {
                    continue;
                }
                let Some(lane) = occupied.iter().position(|taken| !*taken) else {
                    valid = false;
                    break;
                };
                occupied[lane] = true;
                new_seats.push((
                    guid,
                    CaptureSeat {
                        team,
                        lane: lane as u8,
                    },
                ));
            }
            if valid {
                self.capture_seats.extend(new_seats);
                return Some(team);
            }
        }
        None
    }
}


