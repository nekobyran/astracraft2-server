//! Room-owned state for mines whose flight has already landed.
//!
//! The saved original-server evidence does not establish the arming delay or
//! detection radius. The 500 ms delay and 12 scene-unit spherical radius are
//! private-server rules. This module selects targets and reports state changes
//! only; the caller owns all network messages, effects, and damage.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::arena::ArenaRoom;
use crate::arena::combat::bomb_plane_flight::hostile;
use crate::arena_infinite::ArenaPhase;
use crate::munitions_scene::TankColliders;

const ARM_DELAY: Duration = Duration::from_millis(500);
const DETECTION_RADIUS: f32 = 12.0;

/// The physical projectile and its indicator are separately allocated scene
/// entities. `weapon_type` is the actual resolved weapon row, not the block id.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MineLanding {
    pub scene_id: u64,
    pub projectile_guid: u64,
    pub indicator_guid: u64,
    pub weapon_type: u32,
    pub owner: u64,
    pub position: [f32; 3],
    pub landed_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MineLandError {
    InvalidIdentity,
    NonFinitePosition,
    IdentifierInUse,
    DifferentScene,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MineTarget {
    Player { guid: u64, block_hash: u32 },
    Robot { guid: u64, block_hash: u32 },
}

impl MineTarget {
    fn guid(self) -> u64 {
        match self {
            Self::Player { guid, .. } | Self::Robot { guid, .. } => guid,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MineEndReason {
    Triggered(MineTarget),
    RoundCleared,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MineEnd {
    pub landing: MineLanding,
    pub armed: bool,
    pub reason: MineEndReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MineTickIssue {
    DifferentScene { expected: u64, actual: u64 },
    NonMonotonicTime { projectile_guid: u64 },
}

#[derive(Default)]
pub(crate) struct MineTick {
    /// Process these before `ended`; the same mine can arm and trigger in one
    /// physics step when an eligible target is already in range.
    pub armed: Vec<MineLanding>,
    pub ended: Vec<MineEnd>,
    pub issues: Vec<MineTickIssue>,
}

struct MineState {
    landing: MineLanding,
    armed: bool,
    last_tick: Instant,
}

#[derive(Default)]
pub(crate) struct RoomMines {
    mines: BTreeMap<u64, MineState>,
}

fn nearest_enemy(
    room: &ArenaRoom,
    tanks: &[TankColliders],
    landing: MineLanding,
    now: Instant,
) -> Option<MineTarget> {
    let mut best: Option<(f32, MineTarget)> = None;
    for tank in tanks {
        let guid = tank.player;
        let robot = room.bots.actor(guid).is_some();
        let protected = if robot {
            room.bots.is_protected(guid)
        } else {
            room.members
                .values()
                .find(|member| member.player.id.get() as u64 == guid)
                .is_none_or(|member| member.protected_until.is_some_and(|until| now < until))
        };
        if protected || !hostile(room, landing.owner, guid, robot, now) {
            continue;
        }
        let Some((block, distance)) = tank.nearest_block_distance(landing.position) else {
            continue;
        };
        if !distance.is_finite() || distance > DETECTION_RADIUS {
            continue;
        }
        let block_hash = u32::try_from(block).expect("munition_tanks uses u32 block hashes");
        let target = if robot {
            MineTarget::Robot { guid, block_hash }
        } else {
            MineTarget::Player { guid, block_hash }
        };
        if best.is_none_or(|(previous, old_target)| {
            distance < previous || (distance == previous && guid < old_target.guid())
        }) {
            best = Some((distance, target));
        }
    }
    best.map(|(_, target)| target)
}

impl RoomMines {
    pub(crate) fn is_empty(&self) -> bool {
        self.mines.is_empty()
    }

    /// Register an already admitted landing. Entity allocation and collision
    /// verification remain with the caller.
    pub(crate) fn land(&mut self, landing: MineLanding) -> Result<(), MineLandError> {
        if landing.scene_id == 0
            || landing.projectile_guid == 0
            || landing.indicator_guid == 0
            || landing.projectile_guid == landing.indicator_guid
            || landing.owner == 0
            || landing.weapon_type == 0
        {
            return Err(MineLandError::InvalidIdentity);
        }
        if landing.position.iter().any(|value| !value.is_finite()) {
            return Err(MineLandError::NonFinitePosition);
        }
        if self
            .mines
            .values()
            .any(|mine| mine.landing.scene_id != landing.scene_id)
        {
            return Err(MineLandError::DifferentScene);
        }
        if self.mines.values().any(|mine| {
            [mine.landing.projectile_guid, mine.landing.indicator_guid]
                .iter()
                .any(|guid| *guid == landing.projectile_guid || *guid == landing.indicator_guid)
        }) {
            return Err(MineLandError::IdentifierInUse);
        }
        self.mines.insert(
            landing.projectile_guid,
            MineState {
                landing,
                armed: false,
                last_tick: landing.landed_at,
            },
        );
        Ok(())
    }

    /// Advance all mines against current authoritative room state. The caller
    /// shares this frame's `munition_tanks` snapshot with the flight path.
    pub(crate) fn tick(
        &mut self,
        room: &ArenaRoom,
        now: Instant,
        tanks: &[TankColliders],
    ) -> MineTick {
        let mut output = MineTick::default();
        if let Some(mine) = self.mines.values().next() {
            let expected = mine.landing.scene_id;
            let actual = room.scene_id();
            if expected != actual {
                output
                    .issues
                    .push(MineTickIssue::DifferentScene { expected, actual });
                return output;
            }
        }
        if !room.accepting_entrants
            || room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == ArenaPhase::Ended)
        {
            output.ended = self.clear_round();
            return output;
        }

        for mine in self.mines.values_mut() {
            if now < mine.last_tick {
                output.issues.push(MineTickIssue::NonMonotonicTime {
                    projectile_guid: mine.landing.projectile_guid,
                });
                continue;
            }
            mine.last_tick = now;
            if !mine.armed && now.duration_since(mine.landing.landed_at) >= ARM_DELAY {
                mine.armed = true;
                output.armed.push(mine.landing);
            }
            if mine.armed {
                if let Some(target) = nearest_enemy(room, tanks, mine.landing, now) {
                    output.ended.push(MineEnd {
                        landing: mine.landing,
                        armed: true,
                        reason: MineEndReason::Triggered(target),
                    });
                }
            }
        }
        for ended in &output.ended {
            self.mines.remove(&ended.landing.projectile_guid);
        }
        output
    }

    /// Clear a finished round without reporting an explosion. Call this for
    /// mode-specific round endings not reflected in `ArenaRoom` itself.
    pub(crate) fn clear_round(&mut self) -> Vec<MineEnd> {
        std::mem::take(&mut self.mines)
            .into_values()
            .map(|mine| MineEnd {
                landing: mine.landing,
                armed: mine.armed,
                reason: MineEndReason::RoundCleared,
            })
            .collect()
    }
}


