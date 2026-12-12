//! Room-owned pulse deadlines for one held firegun on each live vehicle.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::firegun_hit::FiregunIssue;
use crate::arena::MemberId;

// Private-server cadence. The original action table gives the swept shape
// and damage rows but does not encode their repetition rate.
const PULSE_INTERVAL: Duration = Duration::from_millis(250);
// The neighboring original firegun buff lasts three seconds, but its repair
// binding is not established. This is the private server's repair rule.
pub(crate) const REPAIR_LOCK_SECONDS: f64 = 3.0;

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    matches!(block_type, 3_304_010 | 5_014_010) && is_firegun_weapon(weapon_type)
}

pub(crate) fn is_firegun_weapon(weapon_type: u32) -> bool {
    matches!(weapon_type, 3_304_010 | 3_304_011)
}

#[derive(Default)]
pub(crate) struct RoomFireguns {
    active: BTreeMap<(MemberId, u64), FiregunHold>,
}

struct FiregunHold {
    next_pulse: Instant,
    last_issue: Option<FiregunIssue>,
}

impl RoomFireguns {
    pub(crate) fn begin(&mut self, owner: MemberId, block: u64, now: Instant) {
        self.active.insert(
            (owner, block),
            FiregunHold {
                next_pulse: now,
                last_issue: None,
            },
        );
    }

    pub(crate) fn stop(&mut self, owner: MemberId, block: u64) -> bool {
        self.active.remove(&(owner, block)).is_some()
    }

    pub(crate) fn clear_owner(&mut self, owner: MemberId) {
        self.active.retain(|(ticket, _), _| *ticket != owner);
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = (MemberId, u64)> + '_ {
        self.active.keys().copied()
    }

    pub(crate) fn take_due(&mut self, owner: MemberId, block: u64, now: Instant) -> bool {
        let Some(hold) = self.active.get_mut(&(owner, block)) else {
            return false;
        };
        if now < hold.next_pulse {
            return false;
        }
        // Keep the phase on normal room ticks and skip any missed deadlines.
        let following = hold.next_pulse + PULSE_INTERVAL;
        hold.next_pulse = if following > now {
            following
        } else {
            now + PULSE_INTERVAL
        };
        true
    }

    pub(crate) fn new_issue(
        &mut self,
        owner: MemberId,
        block: u64,
        issue: Option<FiregunIssue>,
    ) -> Option<FiregunIssue> {
        let hold = self.active.get_mut(&(owner, block))?;
        if std::mem::replace(&mut hold.last_issue, issue) == issue {
            None
        } else {
            issue
        }
    }
}


