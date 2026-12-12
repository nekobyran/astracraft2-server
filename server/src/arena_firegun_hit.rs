//! One admitted firegun pulse over actual room blocks.
//!
//! Range 35, sphere radius 5 and the damage columns come from the recovered
//! tables. The reported barrel supplies direction only; the installed weapon's
//! current vehicle pose supplies the origin. The unknown native overlap is
//! represented by a private near-surface rule: after the first contact, hit
//! eligible blocks up to one sphere radius farther, never through a building,
//! scene surface or shield. The caller owns activation, cadence and replay
//! protection, then delivers every hit through the common room hit tick.
//!
//! Vehicle cells use the server's existing 10-unit cube proxy. Collision uses
//! the existing Parry dependency (Apache-2.0), <https://github.com/dimforge/parry>.

use std::collections::BTreeMap;
use std::time::Instant;

use parry3d_f64::math::{Pose, Rotation, Vector};
use parry3d_f64::query::{ShapeCastOptions, ShapeCastStatus, cast_shapes};
use parry3d_f64::shape::{Ball, Cuboid, Shape};

use super::{CombatCatalog, CombatHit, EquipmentControl, grid_position_key, hitscan};
use crate::arena::volley::{BLOCK_SIZE, block_world_position};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_geometry::ArenaGeometry;
use crate::arena_infinite::ArenaPhase;
use crate::arena_skills::{PlacedKind, PlacedSkills};
use crate::client_gameplay::ClientSnapshot;

const RANGE: f32 = 35.0;
const RADIUS: f32 = 5.0;
const BASE_WEAPON: u32 = 3304010;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FiregunIssue {
    InvalidEmitter,
    MissingDamage,
    UnknownScene,
    CollisionQuery,
}

pub(crate) struct FiregunBuildingHit {
    pub guid: u64,
    pub damage: u16,
}

#[derive(Default)]
pub(crate) struct FiregunPulse {
    pub hits: Vec<CombatHit>,
    pub buildings: Vec<FiregunBuildingHit>,
    pub issue: Option<FiregunIssue>,
}

#[derive(Clone, Copy)]
enum Target {
    Member {
        ticket: MemberId,
        guid: u64,
        hash: u32,
        shield: bool,
    },
    Bot {
        guid: u64,
        hash: u32,
        shield: bool,
    },
    Building {
        guid: u64,
        owner: u64,
        damageable: bool,
    },
}

impl Target {
    fn priority(self) -> u8 {
        match self {
            Self::Building { .. } => 0,
            Self::Member { shield: true, .. } | Self::Bot { shield: true, .. } => 1,
            _ => 2,
        }
    }

    fn is_shield(self) -> bool {
        matches!(
            self,
            Self::Member { shield: true, .. } | Self::Bot { shield: true, .. }
        )
    }
}

struct Contact {
    distance: f32,
    target: Target,
}

struct Emitter {
    owner: u64,
    origin: [f32; 3],
    direction: [f32; 3],
    weapon_type: u32,
    damage: super::WeaponDamage,
}

fn pose_at(snapshot: ClientSnapshot, hash: u32) -> Option<Pose> {
    if !snapshot
        .pos
        .iter()
        .chain(snapshot.rotation.iter())
        .all(|axis| axis.is_finite())
    {
        return None;
    }
    let center = block_world_position(snapshot, hash);
    if !center.iter().all(|axis| axis.is_finite()) {
        return None;
    }
    let [x, y, z, w] = snapshot.rotation.map(f64::from);
    let norm = (x * x + y * y + z * z + w * w).sqrt();
    let rotation = if norm <= f64::from(f32::EPSILON) {
        Rotation::IDENTITY
    } else {
        Rotation::from_xyzw(x / norm, y / norm, z / norm, w / norm)
    };
    Some(Pose::from_parts(
        Vector::new(
            f64::from(center[0]),
            f64::from(center[1]),
            f64::from(center[2]),
        ),
        rotation,
    ))
}

fn emitter(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    block_guid: u64,
    now: Instant,
) -> Result<Emitter, FiregunIssue> {
    let invalid = || FiregunIssue::InvalidEmitter;
    let member = room.members.get(&ticket).ok_or_else(invalid)?;
    let owner = member.player.id.get() as u64;
    if !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || room.combat_alive.get(&owner) == Some(&false)
        || room.infinite.as_ref().is_some_and(|rules| {
            rules.phase() == ArenaPhase::Ended
                || rules.competitor(owner).is_some_and(|entry| !entry.alive)
        })
        || room.has_spec_perm_at(owner, crate::combat_status::COMBAT_SPEC_INVISIBLE, now)
        || room.emp_silence.is_silenced(owner, block_guid, now)
        || !member
            .skills
            .get(&block_guid)
            .is_some_and(|state| state.is_consuming_fuel())
    {
        return Err(FiregunIssue::InvalidEmitter);
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid && matches!(block.block_type, 3304010 | 5014010))
        .ok_or_else(invalid)?;
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).map_err(|_| invalid())?;
    let hash = grid_position_key(grid);
    if !member.health.get(&hash).is_some_and(|health| {
        health.block_guid == block_guid && health.block_type == block.block_type && health.hp > 0
    }) {
        return Err(FiregunIssue::InvalidEmitter);
    }
    let weapon = catalog
        .weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            EquipmentControl::Player,
        )
        .ok_or_else(invalid)?;
    if !matches!(weapon.weapon_type_id, 3304010 | 3304011)
        || weapon.config.component() != Some("skill_firegun")
    {
        return Err(FiregunIssue::InvalidEmitter);
    }
    // The 3304011 garage override has a distinct shield row (132), but no
    // recovered HP/building row. Reusing the installed 3304010 block's base
    // 15/20/300 profile for that override is an explicit private rule.
    let damage = catalog
        .weapon_damage(weapon.weapon_type_id)
        .or_else(|| catalog.weapon_damage(BASE_WEAPON))
        .ok_or(FiregunIssue::MissingDamage)?;
    let barrel = member.barrels.get(&block_guid).ok_or_else(invalid)?;
    if !matches!(barrel.selected, -1 | 0)
        || !barrel
            .positions
            .first()
            .is_some_and(|position| position.iter().all(|axis| axis.is_finite()))
    {
        return Err(FiregunIssue::InvalidEmitter);
    }
    let raw = *barrel.directions.first().ok_or_else(invalid)?;
    let length = raw
        .iter()
        .map(|axis| f64::from(*axis).powi(2))
        .sum::<f64>()
        .sqrt();
    if !length.is_finite() || length <= f64::EPSILON {
        return Err(FiregunIssue::InvalidEmitter);
    }
    let pose = pose_at(member.snapshot, hash).ok_or_else(invalid)?;
    let origin = block_world_position(member.snapshot, hash);
    let _ = pose;
    Ok(Emitter {
        owner,
        origin,
        direction: raw.map(|axis| (f64::from(axis) / length) as f32),
        weapon_type: weapon.weapon_type_id,
        damage,
    })
}

fn hostile(room: &ArenaRoom, owner: u64, target: u64, robot: bool, now: Instant) -> bool {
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
    let robot_entry = robot.then(|| room.bots.entry(target)).flatten();
    let target_team = room.combat_teams.get(&target).copied().or_else(|| {
        robot_entry
            .filter(|entry| entry.enable_team != 0)
            .and_then(|entry| u8::try_from(entry.team_id).ok())
    });
    let fixed = !room.is_creative()
        && matches!(
            crate::identity::modes::registry::get(room.match_type).map(|rule| rule.team),
            Some(crate::identity::modes::registry::TeamRule::Fixed { .. })
        );
    if fixed && (source_team.is_none() || target_team.is_none() || source_team == target_team) {
        return false;
    }
    if robot_entry.is_some_and(|entry| entry.enable_team != 0)
        && (source_team.is_none()
            || target_team.is_none()
            || source_team == Some(0)
            || target_team == Some(0)
            || source_team == target_team)
    {
        return false;
    }
    true
}

fn contact_distance(
    origin: [f32; 3],
    direction: [f32; 3],
    target_pose: &Pose,
    target_shape: &dyn Shape,
) -> Result<Option<f32>, FiregunIssue> {
    sphere_contact(origin, direction, target_pose, target_shape, RANGE, RADIUS)
}

fn sphere_contact(
    origin: [f32; 3],
    direction: [f32; 3],
    target_pose: &Pose,
    target_shape: &dyn Shape,
    range: f32,
    radius: f32,
) -> Result<Option<f32>, FiregunIssue> {
    let [x, y, z] = origin.map(f64::from);
    let [dx, dy, dz] = direction.map(f64::from);
    let hit = cast_shapes(
        target_pose,
        Vector::ZERO,
        target_shape,
        &Pose::translation(x, y, z),
        Vector::new(dx, dy, dz),
        &Ball::new(f64::from(radius)),
        ShapeCastOptions {
            max_time_of_impact: f64::from(range),
            stop_at_penetration: true,
            ..ShapeCastOptions::default()
        },
    )
    .map_err(|_| FiregunIssue::CollisionQuery)?;
    match hit {
        Some(hit)
            if matches!(
                hit.status,
                ShapeCastStatus::Failed | ShapeCastStatus::OutOfIterations
            ) =>
        {
            Err(FiregunIssue::CollisionQuery)
        }
        Some(hit) if hit.time_of_impact.is_finite() => Ok(Some(hit.time_of_impact as f32)),
        Some(_) => Err(FiregunIssue::CollisionQuery),
        None => Ok(None),
    }
}

/// The 1010 tutorial has one opponent. Its raycast_emit_1004042 row uses a
/// ball of radius 5, not a point sample of the nearest block centre.
pub(crate) fn tutorial_gatling_target(
    room: &ArenaRoom,
    owner: u64,
    npc: u64,
    origin: [f32; 3],
    direction: [f32; 3],
) -> Option<u32> {
    stage_contact(room, owner, [npc], origin, direction, 500.0, 5.0)
        .map(|hit| hit.block_hash)
}

/// Query the scene once for the whole wave. The closest visible live cell
/// wins across all NPCs, independent of the order in which they were added.
pub(crate) fn stage_contact(
    room: &ArenaRoom,
    owner: u64,
    targets: impl IntoIterator<Item = u64>,
    origin: [f32; 3],
    direction: [f32; 3],
    reach: f32,
    radius: f32,
) -> Option<hitscan::HitTarget> {
    let mut limit = room.geometry.as_ref()?
        .sphere_cast_distance(origin, direction, reach, radius)?;
    let half = f64::from(BLOCK_SIZE) * 0.5;
    let cube = Cuboid::new(Vector::new(half, half, half));
    let mut best = None;
    for npc in targets {
        let Some(actor) = room.bots.actor(npc) else { continue };
        if !actor.is_alive() || room.bots.is_protected(npc)
            || !hitscan::targetable_enemy(room, owner, npc)
        {
            continue;
        }
        for (&hash, block) in room.bots.health(npc)? {
            if block.hp == 0 {
                continue;
            }
            let pose = pose_at(actor.snapshot(), hash)?;
            if let Some(distance) = sphere_contact(origin, direction, &pose, &cube, reach, radius).ok()?
                && distance < limit
            {
                limit = distance;
                best = Some(hitscan::HitTarget { target: npc, block_hash: hash });
            }
        }
    }
    best
}

fn tank_contacts(
    contacts: &mut Vec<Contact>,
    emitter: &Emitter,
    snapshot: ClientSnapshot,
    health: &BTreeMap<u32, super::BlockHealth>,
    make_target: impl Fn(u32, bool) -> Target,
) -> Result<(), FiregunIssue> {
    let half = f64::from(BLOCK_SIZE) * 0.5;
    let cube = Cuboid::new(Vector::new(half, half, half));
    for (&hash, block) in health {
        if block.hp == 0 {
            continue;
        }
        let Some(pose) = pose_at(snapshot, hash) else {
            continue;
        };
        let shield = super::is_shield_block(block.block_type)
            || super::is_ult_shield_block(block.block_type);
        if let Some(distance) = contact_distance(emitter.origin, emitter.direction, &pose, &cube)? {
            contacts.push(Contact {
                distance,
                target: make_target(hash, shield),
            });
        }
    }
    Ok(())
}

fn execute_inner(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    ticket: MemberId,
    block_guid: u64,
    now: Instant,
) -> Result<FiregunPulse, FiregunIssue> {
    let emitter = emitter(room, catalog, ticket, block_guid, now)?;
    let scene_limit = geometry
        .sphere_cast_distance(emitter.origin, emitter.direction, RANGE, RADIUS)
        .ok_or(FiregunIssue::UnknownScene)?;
    let mut contacts = Vec::new();
    for (&target_ticket, member) in &room.members {
        let guid = member.player.id.get() as u64;
        if !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || member.protected_until.is_some_and(|until| now < until)
            || !hostile(room, emitter.owner, guid, false, now)
        {
            continue;
        }
        tank_contacts(
            &mut contacts,
            &emitter,
            member.snapshot,
            &member.health,
            |hash, shield| Target::Member {
                ticket: target_ticket,
                guid,
                hash,
                shield,
            },
        )?;
    }
    for guid in room.bots.guids() {
        let (Some(actor), Some(health)) = (room.bots.actor(guid), room.bots.health(guid)) else {
            continue;
        };
        if !actor.is_alive()
            || room.bots.is_protected(guid)
            || !hostile(room, emitter.owner, guid, true, now)
        {
            continue;
        }
        tank_contacts(
            &mut contacts,
            &emitter,
            actor.snapshot(),
            health,
            |hash, shield| Target::Bot { guid, hash, shield },
        )?;
    }

    // Party sessions and skill placements can contain the same builder GUID.
    // Merge them before casting, and only a placed item has an HP ledger.
    let mut buildings = BTreeMap::new();
    if let Some(session) = &room.party_build {
        for block in session.iter() {
            buildings.insert(
                block.guid,
                (
                    block.block_type,
                    block.coord,
                    block.rotation,
                    block.owner,
                    false,
                ),
            );
        }
    }
    if let Some(placements) = placements {
        for item in placements.iter() {
            if let PlacedKind::BuildBlock { block_type } = item.kind {
                buildings.insert(
                    item.guid,
                    (
                        block_type,
                        item.pos,
                        item.rot,
                        item.owner,
                        item.hp > 0.0 && item.max_hp > 0.0,
                    ),
                );
            }
        }
    }
    for (guid, (kind, coord, rotation, owner, damageable)) in buildings {
        let Some((pose, shape)) = crate::arena_builder_visibility::builder_shape(
            room.map_scene_id(),
            kind,
            coord,
            rotation,
        ) else {
            // Builder type 2 and unknown scene shapes have no evidenced body.
            continue;
        };
        if let Some(distance) = contact_distance(emitter.origin, emitter.direction, &pose, shape)? {
            contacts.push(Contact {
                distance,
                target: Target::Building {
                    guid,
                    owner,
                    damageable,
                },
            });
        }
    }

    contacts.retain(|contact| contact.distance <= scene_limit && contact.distance <= RANGE);
    contacts.sort_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then(a.target.priority().cmp(&b.target.priority()))
    });
    let Some(first) = contacts.first() else {
        return Ok(FiregunPulse::default());
    };
    let mut pulse = FiregunPulse::default();
    if let Target::Building {
        guid,
        owner,
        damageable,
    } = first.target
    {
        let owner_live = room.members.values().any(|member| {
            member.player.id.get() as u64 == owner
                && member.entered
                && !member.dismantled
                && member.participation == Participation::Combat
        }) || room.bots.actor(owner).is_some_and(|actor| actor.is_alive());
        if damageable
            && owner_live
            && hostile(
                room,
                emitter.owner,
                owner,
                room.bots.actor(owner).is_some(),
                now,
            )
        {
            if let Some(damage) = emitter.damage.damage_vs_building {
                pulse.buildings.push(FiregunBuildingHit { guid, damage });
            }
        }
        return Ok(pulse);
    }
    let near_limit = (first.distance + RADIUS).min(scene_limit).min(RANGE);
    let building_limit = contacts.iter().find_map(|contact| {
        matches!(contact.target, Target::Building { .. }).then_some(contact.distance)
    });
    let shield_limit = contacts
        .iter()
        .find_map(|contact| contact.target.is_shield().then_some(contact.distance));
    let break_core = !room
        .infinite
        .as_ref()
        .is_some_and(|rules| rules.phase() == ArenaPhase::Running);
    for contact in contacts {
        if contact.distance > near_limit
            || building_limit.is_some_and(|limit| contact.distance >= limit)
            || shield_limit.is_some_and(|limit| contact.distance > limit)
        {
            break;
        }
        let action = if contact.target.is_shield() {
            format!("damage_{}", emitter.weapon_type)
        } else {
            format!("damage_{BASE_WEAPON}")
        };
        let (target, outcome) = match contact.target {
            Target::Member {
                ticket, guid, hash, ..
            } => (
                guid,
                room.resolve_member_hit(
                    ticket,
                    hash,
                    emitter.damage.damage_vs_module,
                    action.as_bytes(),
                    emitter.owner,
                    emitter.origin,
                    break_core,
                    catalog,
                ),
            ),
            Target::Bot { guid, hash, .. } => (
                guid,
                room.resolve_bot_hit_from(
                    emitter.owner,
                    guid,
                    hash,
                    emitter.damage.damage_vs_module,
                    action.as_bytes(),
                    break_core,
                    catalog,
                ),
            ),
            Target::Building { .. } => break,
        };
        if let Some(outcome) = outcome {
            room.reveal_after_damage_at(target, now);
            pulse.hits.push(CombatHit {
                outcome,
                attacker: emitter.owner,
                weapon_type: emitter.weapon_type,
            });
        }
    }
    Ok(pulse)
}

/// Resolve one admitted pulse. The caller gates cadence and replay before use.
pub(crate) fn execute(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    ticket: MemberId,
    block_guid: u64,
    now: Instant,
) -> FiregunPulse {
    execute_inner(room, catalog, geometry, placements, ticket, block_guid, now).unwrap_or_else(
        |issue| FiregunPulse {
            issue: Some(issue),
            ..FiregunPulse::default()
        },
    )
}


