//! Room-owned EMP silence for real player and robot blocks.
//!
//! The 324/325 block-targeted status path and the candidate buff categories are
//! evidenced in the local audit. Linking those candidate subtypes to EMP, using
//! the visual model's 41.8571 units as a spherical radius, and using the skill's
//! 3/3.5/4 second cast time as silence duration are private-server choices.
//! The original EMP targeting radius and disable duration are not established.

use std::collections::{BTreeMap, btree_map::Entry};
use std::time::{Duration, Instant};

use crate::arena::combat::{
    BlockHealth, CombatCatalog, EquipmentControl, grid_position_key, hitscan,
};
use crate::arena::volley::block_world_position;
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::client_gameplay::ClientSnapshot;
use crate::combat_status::{COMBAT_SPEC_IMMUTE, encode_buff_add, encode_buff_del};

const PRIVATE_RADIUS: f32 = 41.8571;

#[derive(Clone, Copy)]
struct ActiveSilence {
    block_hash: u32,
    expires_at: Instant,
}

/// Entries are independent for every target block and candidate buff subtype.
#[derive(Default)]
pub(crate) struct RoomEmpSilence {
    active: BTreeMap<(u64, u64, u32), ActiveSilence>,
}

struct Cast {
    owner: u64,
    center: [f32; 3],
    subtype: u32,
    expires_at: Instant,
}

fn combatant_alive(room: &ArenaRoom, guid: u64) -> bool {
    room.combat_alive.get(&guid) != Some(&false)
        && room
            .infinite
            .as_ref()
            .and_then(|rules| rules.competitor(guid))
            .is_none_or(|entry| entry.alive)
}

fn alive(room: &ArenaRoom, guid: u64) -> bool {
    combatant_alive(room, guid)
        && room
            .infinite
            .as_ref()
            .is_none_or(|rules| rules.phase() != ArenaPhase::Ended)
}

fn valid_pose(snapshot: ClientSnapshot) -> bool {
    snapshot
        .pos
        .iter()
        .chain(snapshot.rotation.iter())
        .all(|axis| axis.is_finite())
}

fn cast(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    block_guid: u64,
    now: Instant,
) -> Option<Cast> {
    let member = room.members.get(&ticket)?;
    let owner = member.player.id.get() as u64;
    if !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || !alive(room, owner)
        || !valid_pose(member.snapshot)
    {
        return None;
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid)?;
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let hash = grid_position_key(grid);
    let health = member.health.get(&hash)?;
    if health.hp == 0 || health.block_guid != block_guid || health.block_type != block.block_type {
        return None;
    }
    let weapon = catalog.weapon(
        crate::blueprints::garage_mode(member.plan.id),
        block,
        EquipmentControl::Player,
    )?;
    if weapon.config.component() != Some("skill_emp") {
        return None;
    }
    let subtype = match weapon.weapon_type_id {
        4110 => 411000,
        4111 => 411100,
        4004112 => 400411200,
        _ => return None,
    };
    let seconds = weapon
        .config
        .persist_time
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)?;
    let duration = Duration::try_from_secs_f32(seconds).ok()?;
    let expires_at = now.checked_add(duration)?;
    let center = block_world_position(member.snapshot, hash);
    center.iter().all(|axis| axis.is_finite()).then_some(Cast {
        owner,
        center,
        subtype,
        expires_at,
    })
}

fn hostile(room: &ArenaRoom, owner: u64, target: u64, robot: bool, now: Instant) -> bool {
    if !hitscan::targetable_enemy(room, owner, target)
        || room.has_spec_perm_at(target, COMBAT_SPEC_IMMUTE, now)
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

    let owner_team = room.combat_teams.get(&owner).copied();
    let robot_entry = robot.then(|| room.bots.entry(target)).flatten();
    let target_team = room.combat_teams.get(&target).copied().or_else(|| {
        robot_entry
            .filter(|entry| entry.enable_team != 0)
            .and_then(|entry| u8::try_from(entry.team_id).ok())
    });
    let fixed_team = !room.is_creative()
        && matches!(
            crate::identity::modes::registry::get(room.match_type).map(|rule| rule.team),
            Some(crate::identity::modes::registry::TeamRule::Fixed { .. })
        );
    if fixed_team && (owner_team.is_none() || target_team.is_none() || owner_team == target_team) {
        return false;
    }
    if robot_entry.is_some_and(|entry| entry.enable_team != 0)
        && (owner_team.is_none()
            || target_team.is_none()
            || owner_team == Some(0)
            || target_team == Some(0)
            || owner_team == target_team)
    {
        return false;
    }
    true
}

fn find_blocks(
    output: &mut Vec<(u64, u64, u32)>,
    catalog: &CombatCatalog,
    tank: u64,
    snapshot: ClientSnapshot,
    health: &BTreeMap<u32, BlockHealth>,
    center: [f32; 3],
) {
    if !valid_pose(snapshot) {
        return;
    }
    for (&hash, block) in health {
        if block.hp == 0 || !catalog.emp_silence_affected(block.block_type) {
            continue;
        }
        let position = block_world_position(snapshot, hash);
        let distance_squared = (0..3)
            .map(|axis| (position[axis] - center[axis]).powi(2))
            .sum::<f32>();
        if distance_squared <= PRIVATE_RADIUS * PRIVATE_RADIUS {
            output.push((tank, block.block_guid, hash));
        }
    }
}

fn block_exists(room: &ArenaRoom, tank: u64, block: u64, hash: u32) -> bool {
    if !combatant_alive(room, tank) {
        return false;
    }
    if let Some(member) = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == tank)
    {
        return member.entered
            && !member.dismantled
            && member.participation == Participation::Combat
            && member
                .health
                .get(&hash)
                .is_some_and(|health| health.block_guid == block && health.hp > 0);
    }
    room.bots.actor(tank).is_some_and(|actor| actor.is_alive())
        && room
            .bots
            .health(tank)
            .and_then(|health| health.get(&hash))
            .is_some_and(|health| health.block_guid == block && health.hp > 0)
}

impl RoomEmpSilence {
    pub(crate) fn is_silenced(&self, tank: u64, block: u64, now: Instant) -> bool {
        self.active
            .range((tank, block, 0)..=(tank, block, u32::MAX))
            .any(|(_, state)| now < state.expires_at)
    }

    /// Activate only after the calling combat path admits the EMP cast.
    pub(crate) fn activate(
        room: &mut ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        block: u64,
        now: Instant,
    ) -> Vec<ArenaFrame> {
        let Some(cast) = cast(room, catalog, ticket, block, now) else {
            return Vec::new();
        };
        let mut targets = Vec::new();
        for member in room.members.values() {
            let guid = member.player.id.get() as u64;
            if !member.entered
                || member.dismantled
                || member.participation != Participation::Combat
                || member.protected_until.is_some_and(|until| now < until)
                || !hostile(room, cast.owner, guid, false, now)
            {
                continue;
            }
            find_blocks(
                &mut targets,
                catalog,
                guid,
                member.snapshot,
                &member.health,
                cast.center,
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
                || room.bots.is_protected(guid)
                || !hostile(room, cast.owner, guid, true, now)
            {
                continue;
            }
            find_blocks(
                &mut targets,
                catalog,
                guid,
                actor.snapshot(),
                health,
                cast.center,
            );
        }

        let mut frames = Vec::new();
        for (tank, block, block_hash) in targets {
            let state = ActiveSilence {
                block_hash,
                expires_at: cast.expires_at,
            };
            match room.emp_silence.active.entry((tank, block, cast.subtype)) {
                Entry::Vacant(entry) => {
                    entry.insert(state);
                    frames.push(ArenaFrame {
                        to: None,
                        body: encode_buff_add(block, cast.subtype, 0),
                    });
                }
                Entry::Occupied(mut entry) => {
                    entry.insert(state);
                }
            }
        }
        frames
    }

    /// Send one 325 at expiry, or silently discard an already removed entity.
    pub(crate) fn tick(room: &mut ArenaRoom, now: Instant) -> Vec<ArenaFrame> {
        let finished: Vec<_> = room
            .emp_silence
            .active
            .iter()
            .filter_map(|(&(tank, block, subtype), state)| {
                let exists = block_exists(room, tank, block, state.block_hash);
                (!exists || now >= state.expires_at).then_some(((tank, block, subtype), exists))
            })
            .collect();
        let mut frames = Vec::new();
        for ((tank, block, subtype), exists) in finished {
            room.emp_silence.active.remove(&(tank, block, subtype));
            if exists {
                frames.push(ArenaFrame {
                    to: None,
                    body: encode_buff_del(block, subtype, 0),
                });
            }
        }
        frames
    }

    /// Replay only states whose target block is still present in the room.
    pub(crate) fn active_frames(room: &ArenaRoom, now: Instant) -> Vec<Vec<u8>> {
        room.emp_silence
            .active
            .iter()
            .filter_map(|(&(tank, block, subtype), state)| {
                (now < state.expires_at && block_exists(room, tank, block, state.block_hash))
                    .then(|| encode_buff_add(block, subtype, 0))
            })
            .collect()
    }
}
