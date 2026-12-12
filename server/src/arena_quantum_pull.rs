//! Private-server pull around an admitted quantum projectile endpoint.
//!
//! The caller owns the region's lifetime and invokes one step per room
//! physics frame. Radius and force below are compatibility choices, not
//! recovered native values. This module creates no client buff or entity.

use std::time::Instant;

use super::hitscan;
use crate::arena::{ArenaRoom, Participation};
use crate::arena_infinite::ArenaFrame;
use crate::client_gameplay::ClientSnapshot;
use crate::munitions_scene::vehicle_local_vector;

const PRIVATE_RADIUS: f32 = 50.0;
const PRIVATE_FORCE: f32 = 4_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PullIssue {
    InvalidRotation(u64),
    ForceIdsExhausted,
}

pub(crate) struct RobotForce {
    pub guid: u64,
    pub world_force: [f32; 3],
}

#[derive(Default)]
pub(crate) struct PullOutput {
    pub frames: Vec<ArenaFrame>,
    pub robot_forces: Vec<RobotForce>,
    /// Only targets for which this step produced a frame or robot force.
    pub targets: Vec<u64>,
    pub issues: Vec<PullIssue>,
}

fn targetable(room: &ArenaRoom, owner: u64, target: u64, robot: bool, now: Instant) -> bool {
    if !hitscan::targetable_enemy(room, owner, target)
        || room.has_spec_perm_at(target, crate::combat_status::COMBAT_SPEC_IMMUTE, now)
    {
        return false;
    }
    if room.is_creative()
        && !room
            .creative_duels
            .contains(&(owner.min(target), owner.max(target)))
    {
        return false;
    }
    let source_team = room.combat_teams.get(&owner).copied();
    let target_team = room.combat_teams.get(&target).copied().or_else(|| {
        robot
            .then(|| room.bots.entry(target))
            .flatten()
            .filter(|entry| entry.enable_team != 0)
            .and_then(|entry| u8::try_from(entry.team_id).ok())
    });
    if source_team.is_some() && source_team == target_team {
        return false;
    }
    let fixed_teams = !room.is_creative()
        && matches!(
            crate::identity::modes::registry::get(room.match_type).map(|rule| rule.team),
            Some(crate::identity::modes::registry::TeamRule::Fixed { .. })
        );
    !fixed_teams || source_team.is_some() && target_team.is_some()
}

fn inward(center: [f32; 3], position: [f32; 3]) -> Option<[f32; 3]> {
    let offset: [f32; 3] = std::array::from_fn(|axis| center[axis] - position[axis]);
    let distance = offset.iter().map(|axis| axis * axis).sum::<f32>().sqrt();
    (distance.is_finite() && distance > 1.0e-4 && distance <= PRIVATE_RADIUS)
        .then(|| offset.map(|axis| axis / distance * PRIVATE_FORCE))
}

/// Make one actual physics-frame contribution for an accepted endpoint.
/// The caller applies `robot_forces` through `queue_magnet_force` and sends
/// each frame only to its `to` recipient. It owns area creation and expiry.
pub(crate) fn tick(room: &mut ArenaRoom, owner: u64, center: [f32; 3], now: Instant) -> PullOutput {
    let mut candidates: Vec<(u64, ClientSnapshot, bool)> = room
        .members
        .values()
        .filter(|member| {
            member.entered
                && !member.dismantled
                && member.participation == Participation::Combat
                && member.protected_until.is_none_or(|until| now >= until)
        })
        .map(|member| (member.player.id.get() as u64, member.snapshot, false))
        .collect();
    candidates.extend(room.bots.guids().into_iter().filter_map(|guid| {
        (!room.bots.is_protected(guid))
            .then(|| room.bots.magnet_motion_snapshot(guid))
            .flatten()
            .map(|snapshot| (guid, snapshot, true))
    }));
    let mut output = PullOutput::default();
    for (guid, snapshot, robot) in candidates {
        if !targetable(room, owner, guid, robot, now) {
            continue;
        }
        let Some(force) = inward(center, snapshot.pos) else {
            continue;
        };
        if robot {
            output.robot_forces.push(RobotForce {
                guid,
                world_force: force,
            });
        } else {
            let Some(local) = vehicle_local_vector(snapshot.rotation, force) else {
                output.issues.push(PullIssue::InvalidRotation(guid));
                continue;
            };
            let Some(next) = room.next_force_id.checked_add(1) else {
                output.issues.push(PullIssue::ForceIdsExhausted);
                continue;
            };
            let force_id = room.next_force_id;
            room.next_force_id = next;
            output.frames.push(ArenaFrame {
                to: Some(guid),
                body: crate::arena_messages::add_server_continuous_force(
                    force_id, local, [0.0; 3], 0, 1,
                ),
            });
        }
        output.targets.push(guid);
    }
    output.targets.sort_unstable();
    output
}


