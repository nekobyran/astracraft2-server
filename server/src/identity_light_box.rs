//! Native 12040 light-box phase synchronization.
//!
//! s4 captured each opening as 324 addressed to the block followed by 1215
//! states with `pre_phase=1`, `skill_phase=2`, `enable=true`, and reasons 3
//! then 1. The recovered `share_const` assigns 1 to skill perform and 3 to
//! skill stop. The capture has no closing phase. Closing therefore uses one
//! 1215 with the action table's reverse transition, `enable=false`, and reason
//! 1 as a private-server choice, not as an observed original frame.
//!
//! The common weapon client reads both phases, defaulting missing fields to
//! `min_skill_phase`. The light-box weapon reads `enable` and the local skill
//! uses the same value for its state-change event. JSON booleans match s4.

use std::collections::BTreeMap;
use std::time::Instant;

use crate::arena::RoomId;
use crate::arena_messages;
use crate::fields::FieldError;

use super::combat_toggle::ToggleEngine;

const OPEN_STOP: &[u8] = br#"{"pre_phase":1,"enable":true,"skill_phase":2,"sync_reason":3}"#;
const OPEN_PERFORM: &[u8] = br#"{"pre_phase":1,"enable":true,"skill_phase":2,"sync_reason":1}"#;
const CLOSE_PERFORM: &[u8] = br#"{"pre_phase":2,"enable":false,"skill_phase":1,"sync_reason":1}"#;

/// Bodies to deliver after the block-scoped 324/325. Preserve the two opening
/// records observed for each installed light box.
pub(super) fn phase_frames(block: u64, enabled: bool) -> Result<Vec<Vec<u8>>, FieldError> {
    let states: &[&[u8]] = if enabled {
        &[OPEN_STOP, OPEN_PERFORM]
    } else {
        &[CLOSE_PERFORM]
    };
    states
        .iter()
        .map(|state| arena_messages::weapon_state_sync(block, state))
        .collect()
}

/// Register the transition at its source, rather than relying on a tick to
/// happen inside the cooldown window. This preserves the 379 recovery edge if
/// the next room tick is delayed until after the deadline.
pub(super) fn mark_cooldown(
    gates: &mut BTreeMap<(RoomId, u64, u64), bool>,
    room: RoomId,
    owner: u64,
    block: u64,
    toggles: &ToggleEngine,
    now: Instant,
) {
    if !toggles.ready(owner, block, now) {
        gates.insert((room, owner, block), true);
    }
}

/// Combine this with `SkillState::in_cooldown` in the existing 379 ticker.
pub(super) fn in_cooldown(
    toggles: Option<&ToggleEngine>,
    owner: u64,
    block: u64,
    now: Instant,
) -> bool {
    toggles.is_some_and(|state| !state.ready(owner, block, now))
}
