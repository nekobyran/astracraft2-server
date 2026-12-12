//! Room-owned active window for the Terminal Salute aircraft.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::SkillConfig;
use super::bomb_plane_flight::BombPlaneFlight;
use crate::arena::MemberId;

// Private-server fire rate. Neither the recovered table nor the existing
// replay establishes the cadence; the 0.1/0.2 second inputs are sync only.
const VOLLEY_INTERVAL: Duration = Duration::from_millis(500);

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    is_plane_block(block_type) && block_type == weapon_type
}

pub(crate) fn is_plane_block(block_type: u32) -> bool {
    matches!(block_type, 1_204_070 | 2_013_030)
}

#[derive(Clone, Copy)]
pub(crate) struct PlaneTiming {
    pub(crate) launch: Duration,
    pub(crate) persist: Duration,
}

impl PlaneTiming {
    pub(crate) fn from_config(config: &SkillConfig) -> Option<Self> {
        let launch = Duration::try_from_secs_f32(config.launch_time?).ok()?;
        let persist = Duration::try_from_secs_f32(config.persist_time?).ok()?;
        (launch < persist).then_some(Self { launch, persist })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PlanePose {
    pub(crate) position: [f32; 3],
}

pub(crate) fn decode_pose(payload: &[u8]) -> Option<(u64, PlanePose)> {
    if payload.len() != 28 {
        return None;
    }
    let block = u64::from_be_bytes(payload[..8].try_into().ok()?);
    let values: [f32; 5] = std::array::from_fn(|index| {
        let at = 8 + 4 * index;
        f32::from_be_bytes(payload[at..at + 4].try_into().unwrap())
    });
    values.iter().all(|value| value.is_finite()).then_some((
        block,
        PlanePose {
            position: [values[2], values[3], values[4]],
        },
    ))
}

#[derive(Clone, Copy)]
pub(crate) struct PlaneCast {
    pub(crate) block: u64,
    pub(crate) ends_at: Instant,
    pub(crate) pose: Option<PlanePose>,
    next_volley: Instant,
}

#[derive(Default)]
pub(crate) struct RoomBombPlanes {
    casts: BTreeMap<MemberId, PlaneCast>,
    pub(crate) flights: Vec<BombPlaneFlight>,
}

impl RoomBombPlanes {
    pub(crate) fn get(&self, ticket: MemberId) -> Option<PlaneCast> {
        self.casts.get(&ticket).copied()
    }

    pub(crate) fn begin(
        &mut self,
        ticket: MemberId,
        block: u64,
        timing: PlaneTiming,
        now: Instant,
    ) {
        self.casts.insert(
            ticket,
            PlaneCast {
                block,
                ends_at: now + timing.persist,
                pose: None,
                next_volley: now + timing.launch,
            },
        );
    }

    pub(crate) fn clear(&mut self, ticket: MemberId) {
        self.casts.remove(&ticket);
    }

    pub(crate) fn stop(&mut self, ticket: MemberId, block: u64) -> bool {
        if self.get(ticket).is_some_and(|cast| cast.block == block) {
            self.clear(ticket);
            true
        } else {
            false
        }
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = MemberId> + '_ {
        self.casts.keys().copied()
    }

    pub(crate) fn save_pose(
        &mut self,
        ticket: MemberId,
        block: u64,
        pose: PlanePose,
        now: Instant,
    ) -> bool {
        let Some(cast) = self.casts.get_mut(&ticket) else {
            return false;
        };
        if cast.block != block || now >= cast.ends_at {
            return false;
        }
        cast.pose = Some(pose);
        true
    }

    pub(crate) fn take_due(&mut self, ticket: MemberId, now: Instant) -> bool {
        let Some(cast) = self.casts.get_mut(&ticket) else {
            return false;
        };
        if now < cast.next_volley || now >= cast.ends_at {
            return false;
        }
        // Preserve the phase for routine ticks. A delayed server tick may not
        // replay several missed volleys in the same frame.
        let next = cast.next_volley + VOLLEY_INTERVAL;
        cast.next_volley = if next > now {
            next
        } else {
            now + VOLLEY_INTERVAL
        };
        true
    }
}
