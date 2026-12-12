//! Private-server ray hits against tank block centres.

use crate::arena::combat::{BlockHealth, CombatCatalog};
use crate::arena::volley::{BLOCK_SIZE, block_world_position};
use crate::arena::{ArenaRoom, HitOutcome, Participation};
use crate::arena_geometry::RaySample;
use crate::munitions_scene::TankColliders;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HitTarget {
    pub target: u64,
    pub block_hash: u32,
}

pub(super) struct SettledHit {
    pub target: HitTarget,
    pub outcome: HitOutcome,
}

fn normalized(direction: [f32; 3]) -> Option<[f32; 3]> {
    let length = direction
        .iter()
        .map(|value| value * value)
        .sum::<f32>()
        .sqrt();
    if !length.is_finite() || length < 1e-4 {
        return None;
    }
    Some(direction.map(|value| value / length))
}

fn ray_distance(
    room: &ArenaRoom,
    muzzle: [f32; 3],
    direction: [f32; 3],
    max_distance: f32,
) -> Option<f32> {
    if !max_distance.is_finite() || max_distance <= 0.0 {
        return None;
    }
    let geometry = room.geometry.as_deref()?;
    match geometry.raycast(muzzle, direction, max_distance) {
        RaySample::Hit { distance, .. } if distance.is_finite() && distance >= 0.0 => {
            Some(distance.min(max_distance))
        }
        RaySample::Clear => Some(max_distance),
        RaySample::Hit { .. } | RaySample::OutsideDomain => None,
    }
}

fn is_alive(room: &ArenaRoom, guid: u64) -> bool {
    room.combat_alive.get(&guid) != Some(&false)
        && room
            .infinite
            .as_ref()
            .and_then(|rules| rules.competitor(guid))
            .is_none_or(|entry| entry.alive)
}

fn is_enemy(room: &ArenaRoom, shooter: u64, target: u64) -> bool {
    if shooter == target {
        return false;
    }
    let shooter_team = room.combat_teams.get(&shooter).copied();
    let target_team = room.combat_teams.get(&target).copied();
    !(shooter_team.is_some() && shooter_team == target_team)
}

/// Client-reported shield and tank hits share the same hostile-target check.
pub(crate) fn targetable_enemy(room: &ArenaRoom, shooter: u64, target: u64) -> bool {
    is_alive(room, target) && is_enemy(room, shooter, target)
}

fn consider_tank(
    best: &mut Option<(f32, HitTarget)>,
    guid: u64,
    snapshot: crate::client_gameplay::ClientSnapshot,
    health: &std::collections::BTreeMap<u32, BlockHealth>,
    muzzle: [f32; 3],
    direction: [f32; 3],
    max_distance: f32,
) {
    for (block_hash, block) in health {
        if block.hp == 0 {
            continue;
        }
        consider_block(
            best,
            HitTarget {
                target: guid,
                block_hash: *block_hash,
            },
            block_world_position(snapshot, *block_hash),
            muzzle,
            direction,
            max_distance,
        );
    }
}

fn consider_block(
    best: &mut Option<(f32, HitTarget)>,
    target: HitTarget,
    center: [f32; 3],
    muzzle: [f32; 3],
    direction: [f32; 3],
    max_distance: f32,
) {
    let offset: [f32; 3] = std::array::from_fn(|axis| center[axis] - muzzle[axis]);
    let projection = (0..3)
        .map(|axis| offset[axis] * direction[axis])
        .sum::<f32>();
    // Computing the length and the dot product separately can round the same
    // segment endpoint to adjacent values. Keep that endpoint in the query.
    let endpoint_tolerance = max_distance * (2.0 * f32::EPSILON);
    if !projection.is_finite() || projection < 0.0 || projection > max_distance + endpoint_tolerance {
        return;
    }
    let projection = projection.min(max_distance);
    let closest = direction.map(|value| value * projection);
    let distance_sq = (0..3)
        .map(|axis| (offset[axis] - closest[axis]).powi(2))
        .sum::<f32>();
    if !distance_sq.is_finite() || distance_sq > (BLOCK_SIZE * 0.5).powi(2) {
        return;
    }
    if best.is_none_or(|(distance, _)| projection < distance) {
        *best = Some((projection, target));
    }
}

/// Finds the nearest live enemy block whose centre lies inside one half-cell of
/// the ray. The scene mesh truncates the query first; without scene geometry no
/// shot is settled.
pub(crate) fn find_target(
    room: &ArenaRoom,
    shooter: u64,
    muzzle: [f32; 3],
    direction: [f32; 3],
    max_distance: f32,
) -> Option<HitTarget> {
    let direction = normalized(direction)?;
    let distance = ray_distance(room, muzzle, direction, max_distance)?;
    let mut best = None;
    for member in room.members.values() {
        let guid = member.player.id.get() as u64;
        if !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || !is_alive(room, guid)
            || !is_enemy(room, shooter, guid)
            || member
                .protected_until
                .is_some_and(|until| std::time::Instant::now() < until)
        {
            continue;
        }
        consider_tank(
            &mut best,
            guid,
            member.snapshot,
            &member.health,
            muzzle,
            direction,
            distance,
        );
    }
    for guid in room.bots.guids() {
        let Some(actor) = room.bots.actor(guid) else {
            continue;
        };
        let Some(health) = room.bots.health(guid) else {
            continue;
        };
        if !actor.is_alive()
            || !is_alive(room, guid)
            || !is_enemy(room, shooter, guid)
            || room.bots.is_protected(guid)
        {
            continue;
        }
        consider_tank(
            &mut best,
            guid,
            actor.snapshot(),
            health,
            muzzle,
            direction,
            distance,
        );
    }
    best.map(|(_, target)| target)
}

/// Nearest enemy block along a client-reported segment, without truncating at
/// scene geometry. Identity uses this to verify that the named block is the
/// first tank body the projectile met; the scene test is applied separately
/// from the same origin.
pub(crate) fn first_block_along(
    room: &ArenaRoom,
    shooter: u64,
    origin: [f32; 3],
    endpoint: [f32; 3],
    max_distance: f32,
) -> Option<HitTarget> {
    first_block_along_with_controlled_vehicles(room, shooter, origin, endpoint, max_distance, &[])
}

pub(crate) fn first_block_along_with_controlled_vehicles(
    room: &ArenaRoom,
    shooter: u64,
    origin: [f32; 3],
    endpoint: [f32; 3],
    max_distance: f32,
    controlled: &[TankColliders],
) -> Option<HitTarget> {
    let delta: [f32; 3] = std::array::from_fn(|axis| endpoint[axis] - origin[axis]);
    let segment = delta.iter().map(|value| value * value).sum::<f32>().sqrt();
    let direction = normalized(delta)?;
    let reach = if max_distance.is_finite() && max_distance > 0.0 {
        segment.min(max_distance)
    } else {
        segment
    };
    let mut best = None;
    for member in room.members.values() {
        let guid = member.player.id.get() as u64;
        if !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || !is_alive(room, guid)
            || !is_enemy(room, shooter, guid)
            || member
                .protected_until
                .is_some_and(|until| std::time::Instant::now() < until)
        {
            continue;
        }
        consider_tank(
            &mut best,
            guid,
            member.snapshot,
            &member.health,
            origin,
            direction,
            reach,
        );
    }
    for guid in room.bots.guids() {
        let Some(actor) = room.bots.actor(guid) else {
            continue;
        };
        let Some(health) = room.bots.health(guid) else {
            continue;
        };
        if !actor.is_alive()
            || !is_alive(room, guid)
            || !is_enemy(room, shooter, guid)
            || room.bots.is_protected(guid)
        {
            continue;
        }
        consider_tank(
            &mut best,
            guid,
            actor.snapshot(),
            health,
            origin,
            direction,
            reach,
        );
    }
    for tank in controlled.iter().filter(|tank| tank.player != shooter) {
        for block in &tank.blocks {
            if let Ok(block_hash) = u32::try_from(block.block) {
                consider_block(
                    &mut best,
                    HitTarget {
                        target: tank.player,
                        block_hash,
                    },
                    block.center,
                    origin,
                    direction,
                    reach,
                );
            }
        }
    }
    best.map(|(_, target)| target)
}

/// Runs one server-owned ray hit through the room's normal HP and feedback
/// path.
#[allow(clippy::too_many_arguments)]
pub(super) fn fire(
    room: &mut ArenaRoom,
    shooter: u64,
    muzzle: [f32; 3],
    direction: [f32; 3],
    max_distance: f32,
    damage: u16,
    action_type: &[u8],
    break_core: bool,
    catalog: &CombatCatalog,
) -> Option<SettledHit> {
    let target = find_target(room, shooter, muzzle, direction, max_distance)?;
    let ticket = room
        .members
        .iter()
        .find(|(_, member)| member.player.id.get() as u64 == target.target)
        .map(|(ticket, _)| *ticket);
    let outcome = match ticket {
        Some(ticket) => room.resolve_member_hit(
            ticket,
            target.block_hash,
            damage,
            action_type,
            shooter,
            muzzle,
            break_core,
            catalog,
        ),
        None => room.resolve_bot_hit_from(
            shooter,
            target.target,
            target.block_hash,
            damage,
            action_type,
            break_core,
            catalog,
        ),
    }?;
    room.reveal_after_damage(target.target);
    Some(SettledHit { target, outcome })
}


