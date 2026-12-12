//! Private-server cell-contact candidate for an admitted pose update.
//!
//! A grid cell is an approximation, not the original drill collider. The
//! room coalesces pose packets before calling this module and uses its common
//! hit settlement for the result.
//!
//! Geometry reuses the server's Parry 0.31.1 dependency (Apache-2.0),
//! <https://github.com/dimforge/parry>. No upstream source is copied here.

use std::collections::BTreeMap;
use std::time::Instant;

use parry3d_f64::math::{Pose, Rotation, Vector};
use parry3d_f64::query::details::intersection_test_cuboid_cuboid;
use parry3d_f64::shape::Cuboid;

use super::{
    BlockHealth, CombatCatalog, CombatHit, EquipmentControl, EquippedWeapon, SkillState,
    cadence_group_blocks, grid_position_key, hitscan,
};
use crate::arena::volley::{BLOCK_SIZE, block_world_position};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_geometry::ArenaGeometry;
use crate::client_gameplay::ClientSnapshot;

#[path = "arena_occupied_ranges_data.rs"]
mod occupied;

fn supported(block_type: u32, melee_stage: bool) -> bool {
    matches!(block_type, 5010 | 5011 | 5012 | 5021 | 5022)
        || (melee_stage && block_type == 5020)
}

/// Keep 5010's existing anchor-only behavior outside 1012. Both starter melee
/// rows and the four supported variants have no empty cells in these ranges.
fn weapon_offsets(block_type: u32, rotation: u8, melee_stage: bool) -> Option<Vec<[f32; 3]>> {
    if block_type == 5010 && !melee_stage {
        return Some(vec![[0.0; 3]]);
    }
    let index = occupied::OCCUPIED_RANGES
        .binary_search_by_key(&block_type, |row| row.0)
        .ok()?;
    let bounds = occupied::OCCUPIED_RANGES[index].1;
    let mut cells = Vec::new();
    for x in bounds[0][0]..=bounds[0][1] {
        for y in bounds[1][0]..=bounds[1][1] {
            for z in bounds[2][0]..=bounds[2][1] {
                cells.push(crate::arena_bot_runtime::rotate_ortho_position(
                    rotation,
                    [f32::from(x), f32::from(y), f32::from(z)],
                )?);
            }
        }
    }
    Some(cells)
}

#[derive(Clone, Copy)]
enum Target {
    Member(MemberId),
    Bot(u64),
}

struct TargetView<'a> {
    target: Target,
    guid: u64,
    snapshot: ClientSnapshot,
    health: &'a BTreeMap<u32, BlockHealth>,
}

struct Candidate {
    owner: MemberId,
    attacker: u64,
    weapon: EquippedWeapon,
    group: Vec<u64>,
    center: [f32; 3],
    target: Target,
    target_guid: u64,
    target_block: u32,
    distance_squared: f32,
}

fn cell_pose(snapshot: ClientSnapshot, block_hash: u32, offset: [f32; 3]) -> Option<(Pose, [f32; 3])> {
    if !snapshot
        .pos
        .iter()
        .chain(snapshot.rotation.iter())
        .all(|v| v.is_finite())
    {
        return None;
    }
    let center = block_world_position(snapshot, block_hash);
    if !center.iter().all(|v| v.is_finite()) {
        return None;
    }
    let length = snapshot.rotation.iter().map(|v| v * v).sum::<f32>().sqrt();
    // The existing block_world_position treats a zero quaternion as identity.
    let rotation = if !length.is_finite() || length <= f32::EPSILON {
        Rotation::IDENTITY
    } else {
        let [x, y, z, w] = snapshot.rotation.map(|v| f64::from(v / length));
        Rotation::from_xyzw(x, y, z, w)
    };
    let relative = rotation * Vector::new(
        f64::from(offset[0] * BLOCK_SIZE),
        f64::from(offset[1] * BLOCK_SIZE),
        f64::from(offset[2] * BLOCK_SIZE),
    );
    let center = [
        center[0] + relative.x as f32,
        center[1] + relative.y as f32,
        center[2] + relative.z as f32,
    ];
    Some((Pose::from_parts(
        Vector::new(f64::from(center[0]), f64::from(center[1]), f64::from(center[2])),
        rotation,
    ), center))
}

fn cell_contact_offset(
    attacker: ClientSnapshot,
    weapon_block: u32,
    offset: [f32; 3],
    target: ClientSnapshot,
    target_block: u32,
    geometry: Option<&ArenaGeometry>,
    require_scene: bool,
) -> Option<[f32; 3]> {
    let Some((weapon_pose, from)) = cell_pose(attacker, weapon_block, offset) else {
        return None;
    };
    let Some((target_pose, to)) = cell_pose(target, target_block, [0.0; 3]) else {
        return None;
    };
    let half_cell = f64::from(BLOCK_SIZE) * 0.5;
    let cell = Cuboid::new(Vector::new(half_cell, half_cell, half_cell));
    let relative = weapon_pose.inv_mul(&target_pose);
    if !intersection_test_cuboid_cuboid(&relative, &cell, &cell) {
        return None;
    }
    let visible = if require_scene {
        geometry.is_some_and(|scene| scene.line_of_sight(from, to) == Some(true))
    } else {
        geometry.is_none_or(|scene| scene.line_of_sight(from, to) != Some(false))
    };
    visible.then_some(from)
}

fn alive(room: &ArenaRoom, guid: u64) -> bool {
    room.combat_alive.get(&guid) != Some(&false)
        && room
            .infinite
            .as_ref()
            .and_then(|rules| rules.competitor(guid))
            .is_none_or(|entry| entry.alive)
}

fn candidates(
    room: &ArenaRoom,
    moved: u64,
    before: ClientSnapshot,
    catalog: &CombatCatalog,
    now: Instant,
) -> Vec<Candidate> {
    let after = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == moved)
        .map(|member| member.snapshot)
        .or_else(|| room.bots.actor(moved).map(|actor| actor.snapshot()));
    let Some(after) = after else {
        return Vec::new();
    };
    let melee_stage = room.match_type() == 800 && room.map_scene_id() == 111;
    if !melee_stage && before.pos == after.pos && before.rotation == after.rotation {
        return Vec::new();
    }
    let mut armed = room
        .members
        .iter()
        .filter(|(_, member)| {
            member.entered
                && !member.dismantled
                && member.participation == Participation::Combat
                && alive(room, member.player.id.get() as u64)
                && member
                    .plan
                    .plan
                    .iter()
                    .any(|block| supported(block.block_type, melee_stage))
        })
        .peekable();
    if armed.peek().is_none() {
        return Vec::new();
    }

    let mut targets = Vec::new();
    for (ticket, member) in &room.members {
        let guid = member.player.id.get() as u64;
        if member.entered
            && !member.dismantled
            && member.participation == Participation::Combat
            && alive(room, guid)
            && !member.protected_until.is_some_and(|until| now < until)
        {
            targets.push(TargetView {
                target: Target::Member(*ticket),
                guid,
                snapshot: member.snapshot,
                health: &member.health,
            });
        }
    }
    for guid in room.bots.guids() {
        if let (Some(actor), Some(health)) = (room.bots.actor(guid), room.bots.health(guid))
            && actor.is_alive()
            && alive(room, guid)
            && !room.bots.is_protected(guid)
        {
            targets.push(TargetView {
                target: Target::Bot(guid),
                guid,
                snapshot: actor.snapshot(),
                health,
            });
        }
    }

    let mut result = Vec::new();
    for (ticket, member) in armed {
        let attacker = member.player.id.get() as u64;
        let garage = crate::blueprints::garage_mode(member.plan.id);
        let mut best: Option<Candidate> = None;
        for block in member
            .plan
            .plan
            .iter()
            .filter(|block| supported(block.block_type, melee_stage))
        {
            let Ok(grid) = <[i16; 3]>::try_from(block.position.as_slice()) else {
                continue;
            };
            let block_hash = grid_position_key(grid);
            if !member
                .health
                .get(&block_hash)
                .is_some_and(|health| health.block_guid == block.id && health.hp > 0)
            {
                continue;
            }
            let Some(weapon) = catalog.weapon(garage, block, EquipmentControl::Player) else {
                continue;
            };
            if !weapon.config.is_melee_attack() || !weapon.config.damage.is_some_and(|d| d > 0) {
                continue;
            }
            let group = cadence_group_blocks(&member.plan, block, &weapon, catalog);
            if group
                .iter()
                .filter_map(|id| member.skills.get(id))
                .any(|state| state.in_cooldown(now))
            {
                continue;
            }
            let Some(offsets) = weapon_offsets(block.block_type, block.rotation, melee_stage) else {
                eprintln!("passive melee occupied cells unavailable for {} rotation {}", block.block_type, block.rotation);
                continue;
            };
            for target in &targets {
                if attacker != moved && target.guid != moved {
                    continue;
                }
                if !hitscan::targetable_enemy(room, attacker, target.guid)
                    || room.has_spec_perm(target.guid, crate::combat_status::COMBAT_SPEC_IMMUTE)
                {
                    continue;
                }
                if room.is_creative() {
                    let pair = (attacker.min(target.guid), attacker.max(target.guid));
                    if !room.creative_duels.contains(&pair) {
                        continue;
                    }
                }
                for (&target_block, health) in target.health {
                    if health.hp == 0 {
                        continue;
                    }
                    let target_center = block_world_position(target.snapshot, target_block);
                    for &offset in &offsets {
                        let Some((_, center)) = cell_pose(member.snapshot, block_hash, offset) else {
                            continue;
                        };
                        let distance_squared: f32 =
                            (0..3).map(|i| (center[i] - target_center[i]).powi(2)).sum();
                        // The sum of the two cell circumradii bounds any overlap.
                        if distance_squared > 3.0 * BLOCK_SIZE * BLOCK_SIZE
                            || cell_contact_offset(
                            member.snapshot,
                            block_hash,
                            offset,
                            target.snapshot,
                            target_block,
                            room.geometry.as_deref(),
                            melee_stage,
                        ).is_none()
                        {
                            continue;
                        }
                        if best
                            .as_ref()
                            .is_none_or(|current| distance_squared < current.distance_squared)
                        {
                            best = Some(Candidate {
                                owner: *ticket,
                                attacker,
                                weapon: weapon.clone(),
                                group: group.clone(),
                                center,
                                target: target.target,
                                target_guid: target.guid,
                                target_block,
                                distance_squared,
                            });
                        }
                    }
                }
            }
        }
        if let Some(candidate) = best {
            result.push(candidate);
        }
    }
    result
}

/// Resolve at most one contact for this accepted move. The caller must process
/// the returned hit before accepting the next movement.
/// The existing active-button skill states and damage routing are shared.
/// Bot attackers and continuous/swept collision are not implemented here.
pub(crate) fn settle_accepted_move(
    room: &mut ArenaRoom,
    moved: u64,
    before: ClientSnapshot,
    catalog: &CombatCatalog,
    now: Instant,
) -> Option<CombatHit> {
    let pending = candidates(room, moved, before, catalog, now);
    for candidate in pending {
        if !alive(room, candidate.attacker) || !alive(room, candidate.target_guid) {
            continue;
        }
        let Some(member) = room.members.get_mut(&candidate.owner) else {
            continue;
        };
        if !member
            .health
            .values()
            .any(|block| block.block_guid == candidate.weapon.block_guid && block.hp > 0)
            || candidate
                .group
                .iter()
                .filter_map(|id| member.skills.get(id))
                .any(|state| state.in_cooldown(now))
        {
            continue;
        }
        let previous = member.skills.get(&candidate.weapon.block_guid).cloned();
        let state = member
            .skills
            .entry(candidate.weapon.block_guid)
            .or_insert_with(|| SkillState::new(&candidate.weapon.config, now));
        if !state.start(&candidate.weapon.config, now) {
            continue;
        }
        let ready_at = state.ready_at;
        let action = catalog
            .damage_action_id(candidate.weapon.weapon_type_id)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("damage_{}", candidate.weapon.weapon_type_id));
        let damage = candidate
            .weapon
            .config
            .damage
            .expect("candidate has positive damage");
        let break_core = !room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Running);
        let outcome = match candidate.target {
            Target::Member(ticket) => room.resolve_member_hit(
                ticket,
                candidate.target_block,
                damage,
                action.as_bytes(),
                candidate.attacker,
                candidate.center,
                break_core,
                catalog,
            ),
            Target::Bot(guid) => room.resolve_bot_hit_from(
                candidate.attacker,
                guid,
                candidate.target_block,
                damage,
                action.as_bytes(),
                break_core,
                catalog,
            ),
        };
        let Some(outcome) = outcome else {
            let skills = &mut room
                .members
                .get_mut(&candidate.owner)
                .expect("owner remains in room")
                .skills;
            if let Some(previous) = previous {
                skills.insert(candidate.weapon.block_guid, previous);
            } else {
                skills.remove(&candidate.weapon.block_guid);
            }
            continue;
        };
        if let Some(member) = room.members.get_mut(&candidate.owner) {
            for id in &candidate.group {
                if let Some(state) = member.skills.get_mut(id) {
                    state.ready_at = state.ready_at.max(ready_at);
                }
            }
        }
        room.reveal_after_damage(candidate.target_guid);
        return Some(CombatHit {
            outcome,
            attacker: candidate.attacker,
            weapon_type: candidate.weapon.weapon_type_id,
        });
    }
    None
}


