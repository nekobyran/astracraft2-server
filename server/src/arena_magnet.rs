//! Server-owned 3411020 magnet links.
//!
//! The selected target is taken from this 3041's `target_list`, then checked
//! against room membership, equipment, teams, live state and scene geometry.
//! The seven-second duration comes from the skill catalog. The force scale,
//! spring, damping, near-stop distance and pulse period are private-server
//! choices, not recovered native physics. This module never deals HP damage.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::arena::combat::{CombatCatalog, EquipmentControl, SkillConfig, hitscan};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_builder_visibility::builder_blocks_line;
use crate::arena_infinite::ArenaFrame;
use crate::arena_skills::{PlacedKind, PlacedSkills};
use crate::client_gameplay::ClientSnapshot;
use crate::munitions_scene::vehicle_local_vector;

// The native lock task names 1000 and the client applies TANK_LEN_SCALE=10.
const LOCK_RANGE: f32 = 10_000.0;
// These force constants are compatibility choices, not the recoil value 500.
const PULL_MAX: f32 = 12_000.0;
const PULL_SPRING: f32 = 100.0;
const PULL_DAMPING: f32 = 150.0;
const PULL_STOP_DISTANCE: f32 = 10.0;
const PULL_PERIOD: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MagnetError {
    AlreadyActive,
    InvalidOwner,
    NotEquipped,
    InvalidTargetList,
    InvalidTarget,
    NoAim,
    OutOfRange,
    Blocked,
    InvalidConfig,
    InvalidPose,
    ForceIdsExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetKind {
    Player,
    Robot,
}

/// Admission checked before the caller spends or starts the skill cooldown.
pub(crate) struct PreparedMagnet {
    owner: MemberId,
    owner_guid: u64,
    block: u64,
    target: u64,
    kind: TargetKind,
    config: SkillConfig,
    duration: Duration,
}

struct MagnetLink {
    owner: MemberId,
    owner_guid: u64,
    block: u64,
    target: u64,
    kind: TargetKind,
    config: SkillConfig,
    started: Instant,
    duration: Duration,
    next_force: Instant,
}

pub(crate) struct Finished {
    pub owner: MemberId,
    pub owner_guid: u64,
    pub block: u64,
    pub config: SkillConfig,
}

/// World-space force for the robot runtime, never a Game390 recipient.
pub(crate) struct RobotForce {
    pub owner: MemberId,
    pub block: u64,
    pub guid: u64,
    pub world_force: [f32; 3],
    pub owner_frame: ArenaFrame,
}

#[derive(Default)]
pub(crate) struct MagnetOutput {
    /// 387 is room-wide. Each 390 is addressed to its own human vehicle.
    pub frames: Vec<ArenaFrame>,
    pub finished: Vec<Finished>,
    pub robot_forces: Vec<RobotForce>,
    pub issues: Vec<MagnetError>,
}

#[derive(Default)]
pub(crate) struct RoomMagnets {
    active: BTreeMap<(MemberId, u64), MagnetLink>,
}

fn length(value: [f32; 3]) -> f32 {
    value.iter().map(|axis| axis * axis).sum::<f32>().sqrt()
}

fn normalized(value: [f32; 3]) -> Option<[f32; 3]> {
    let norm = length(value);
    (norm.is_finite() && norm > 1.0e-4).then(|| value.map(|axis| axis / norm))
}

fn alive_owner<F>(
    room: &ArenaRoom,
    owner: MemberId,
    guid: u64,
    block: u64,
    online: &mut F,
) -> Option<ClientSnapshot>
where
    F: FnMut(MemberId) -> bool,
{
    let member = room.members.get(&owner)?;
    if !online(owner)
        || member.player.id.get() as u64 != guid
        || !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || room.combat_alive.get(&guid) == Some(&false)
        || room.infinite.as_ref().is_some_and(|rules| {
            rules.phase() == crate::arena_infinite::ArenaPhase::Ended
                || rules.competitor(guid).is_some_and(|entry| !entry.alive)
        })
        || room.has_spec_perm(guid, crate::combat_status::COMBAT_SPEC_INVISIBLE)
        || room.has_spec_perm(guid, crate::combat_status::COMBAT_SPEC_LOCK_BAN)
        || !member
            .plan
            .plan
            .iter()
            .any(|candidate| candidate.id == block && candidate.block_type == 3411020)
        || !member
            .health
            .values()
            .any(|candidate| candidate.block_guid == block && candidate.hp > 0)
    {
        return None;
    }
    let pose = member.snapshot;
    pose.pos
        .iter()
        .chain(pose.velocity.iter())
        .chain(pose.rotation.iter())
        .all(|axis| axis.is_finite())
        .then_some(pose)
}

fn target_pose<F>(
    room: &ArenaRoom,
    owner_guid: u64,
    target: u64,
    kind: TargetKind,
    now: Instant,
    online: &mut F,
) -> Option<ClientSnapshot>
where
    F: FnMut(MemberId) -> bool,
{
    if !hitscan::targetable_enemy(room, owner_guid, target)
        || room.has_spec_perm(target, crate::combat_status::COMBAT_SPEC_IMMUTE)
        || room.has_spec_perm(target, crate::combat_status::COMBAT_SPEC_LOCK_FREE)
        || room.has_spec_perm(target, crate::combat_status::COMBAT_SPEC_INVISIBLE)
    {
        return None;
    }
    let pair = (owner_guid.min(target), owner_guid.max(target));
    if room.is_creative() && !room.creative_duels.contains(&pair) {
        return None;
    }
    // Team matches need an authoritative team for both ends. A missing
    // projection is not evidence that two vehicles are opponents.
    if !room.is_creative()
        && matches!(
            crate::identity::modes::registry::get(room.match_type).map(|rule| rule.team),
            Some(crate::identity::modes::registry::TeamRule::Fixed { .. })
        )
    {
        let owner_team = *room.combat_teams.get(&owner_guid)?;
        let target_team = room.combat_teams.get(&target).copied().or_else(|| {
            if kind != TargetKind::Robot {
                return None;
            }
            let entry = room.bots.entry(target)?;
            (entry.enable_team != 0)
                .then(|| u8::try_from(entry.team_id).ok())
                .flatten()
        })?;
        if owner_team == target_team {
            return None;
        }
    }
    let pose = match kind {
        TargetKind::Player => {
            let (ticket, member) = room
                .members
                .iter()
                .find(|(_, member)| member.player.id.get() as u64 == target)?;
            if !online(*ticket)
                || !member.entered
                || member.dismantled
                || member.participation != Participation::Combat
                || member.protected_until.is_some_and(|until| now < until)
            {
                return None;
            }
            member.snapshot
        }
        TargetKind::Robot => {
            if !room.bots.can_receive_magnet_force(target) || room.bots.is_protected(target) {
                return None;
            }
            // Team-mode robots also carry a team in their own room entry.
            // Do not treat a missing team projection as proof of hostility.
            let entry = room.bots.entry(target)?;
            if entry.enable_team != 0 {
                let owner_team = *room.combat_teams.get(&owner_guid)?;
                let target_team = room
                    .combat_teams
                    .get(&target)
                    .copied()
                    .map(u32::from)
                    .unwrap_or(entry.team_id);
                if owner_team == 0 || target_team == 0 || u32::from(owner_team) == target_team {
                    return None;
                }
            }
            room.bots.magnet_motion_snapshot(target)?
        }
    };
    pose.pos
        .iter()
        .chain(pose.velocity.iter())
        .chain(pose.rotation.iter())
        .all(|axis| axis.is_finite())
        .then_some(pose)
}

fn scene_visible(
    room: &ArenaRoom,
    placements: Option<&PlacedSkills>,
    from: [f32; 3],
    to: [f32; 3],
) -> bool {
    if !room
        .geometry
        .as_deref()
        .is_some_and(|geometry| geometry.line_of_sight(from, to) == Some(true))
    {
        return false;
    }
    let free_build = room
        .party_build
        .iter()
        .flat_map(|session| session.iter())
        .map(|block| (block.block_type, block.coord, block.rotation));
    let built_by_skill = placements
        .into_iter()
        .flat_map(|skills| skills.iter())
        .filter_map(|item| match item.kind {
            PlacedKind::BuildBlock { block_type } => Some((block_type, item.pos, item.rot)),
            _ => None,
        });
    !builder_blocks_line(
        room.map_scene_id(),
        from,
        to,
        free_build.chain(built_by_skill),
    )
}

fn aim(room: &ArenaRoom, owner: MemberId, block: u64) -> Option<([f32; 3], [f32; 3])> {
    let member = room.members.get(&owner)?;
    let installed = member
        .plan
        .plan
        .iter()
        .find(|candidate| candidate.id == block)?;
    let barrel = member.barrels.get(&block)?;
    if !matches!(barrel.selected, -1 | 0)
        || !barrel
            .positions
            .first()?
            .iter()
            .all(|axis| axis.is_finite())
    {
        return None;
    }
    let direction = normalized(*barrel.directions.first()?)?;
    let grid = <[i16; 3]>::try_from(installed.position.as_slice()).ok()?;
    let origin = crate::arena::volley::block_world_position(
        member.snapshot,
        crate::arena::combat::grid_position_key(grid),
    );
    origin
        .iter()
        .all(|axis| axis.is_finite())
        .then_some((origin, direction))
}

fn finish(link: MagnetLink, output: &mut MagnetOutput) {
    output.frames.push(ArenaFrame {
        to: None,
        body: crate::arena_messages::encode_race_magnet_data(2, &[link.block], &[]),
    });
    output.finished.push(Finished {
        owner: link.owner,
        owner_guid: link.owner_guid,
        block: link.block,
        config: link.config,
    });
}

impl RoomMagnets {
    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub(crate) fn contains(&self, owner: MemberId, block: u64) -> bool {
        self.active.contains_key(&(owner, block))
    }

    pub(crate) fn prepare<F>(
        &self,
        room: &ArenaRoom,
        placements: Option<&PlacedSkills>,
        catalog: &CombatCatalog,
        owner: MemberId,
        block: u64,
        extra_kwargs: &serde_json::Value,
        mut online: F,
    ) -> Result<PreparedMagnet, MagnetError>
    where
        F: FnMut(MemberId) -> bool,
    {
        if self.contains(owner, block) {
            return Err(MagnetError::AlreadyActive);
        }
        let member = room.members.get(&owner).ok_or(MagnetError::InvalidOwner)?;
        let owner_guid = member.player.id.get() as u64;
        let installed = member
            .plan
            .plan
            .iter()
            .find(|candidate| candidate.id == block && candidate.block_type == 3411020)
            .ok_or(MagnetError::NotEquipped)?;
        let weapon = catalog
            .weapon(
                crate::blueprints::garage_mode(member.plan.id),
                installed,
                EquipmentControl::Player,
            )
            .ok_or(MagnetError::NotEquipped)?;
        if weapon.config.skill_type.as_deref() != Some("skill_magnet")
            || !matches!(weapon.weapon_type_id, 3411020 | 3411021)
        {
            return Err(MagnetError::NotEquipped);
        }
        let seconds = weapon
            .config
            .persist_time
            .filter(|value| value.is_finite() && *value > 0.0)
            .ok_or(MagnetError::InvalidConfig)?;
        let duration =
            Duration::try_from_secs_f32(seconds).map_err(|_| MagnetError::InvalidConfig)?;
        let list = extra_kwargs
            .get("target_list")
            .and_then(serde_json::Value::as_array)
            .filter(|list| list.len() == 1)
            .ok_or(MagnetError::InvalidTargetList)?;
        let target = list[0]
            .as_u64()
            .filter(|target| *target != 0 && *target != owner_guid)
            .ok_or(MagnetError::InvalidTargetList)?;
        if self
            .active
            .values()
            .any(|link| link.owner_guid == owner_guid && link.target == target)
        {
            return Err(MagnetError::AlreadyActive);
        }
        alive_owner(room, owner, owner_guid, block, &mut online)
            .ok_or(MagnetError::InvalidOwner)?;
        let kind = if room
            .members
            .values()
            .any(|member| member.player.id.get() as u64 == target)
        {
            TargetKind::Player
        } else if room.bots.can_receive_magnet_force(target) {
            TargetKind::Robot
        } else {
            return Err(MagnetError::InvalidTarget);
        };
        let now = Instant::now();
        let target_pose = target_pose(room, owner_guid, target, kind, now, &mut online)
            .ok_or(MagnetError::InvalidTarget)?;
        let (origin, direction) = aim(room, owner, block).ok_or(MagnetError::NoAim)?;
        let offset: [f32; 3] = std::array::from_fn(|axis| target_pose.pos[axis] - origin[axis]);
        let distance = length(offset);
        if !distance.is_finite() || distance <= 1.0e-4 || distance > LOCK_RANGE {
            return Err(MagnetError::OutOfRange);
        }
        let forward = (0..3)
            .map(|axis| direction[axis] * offset[axis])
            .sum::<f32>();
        if !forward.is_finite() || forward <= 0.0 {
            return Err(MagnetError::InvalidTarget);
        }
        if !scene_visible(room, placements, origin, target_pose.pos) {
            return Err(MagnetError::Blocked);
        }
        Ok(PreparedMagnet {
            owner,
            owner_guid,
            block,
            target,
            kind,
            config: weapon.config,
            duration,
        })
    }

    /// Call immediately after the existing 3041 cooldown/skill admission.
    pub(crate) fn commit(
        &mut self,
        prepared: PreparedMagnet,
        now: Instant,
    ) -> Result<MagnetOutput, MagnetError> {
        if self.contains(prepared.owner, prepared.block)
            || self.active.values().any(|link| {
                link.owner_guid == prepared.owner_guid && link.target == prepared.target
            })
        {
            return Err(MagnetError::AlreadyActive);
        }
        let link = MagnetLink {
            owner: prepared.owner,
            owner_guid: prepared.owner_guid,
            block: prepared.block,
            target: prepared.target,
            kind: prepared.kind,
            config: prepared.config,
            started: now,
            duration: prepared.duration,
            next_force: now,
        };
        let mut output = MagnetOutput::default();
        output.frames.push(ArenaFrame {
            to: None,
            body: crate::arena_messages::encode_race_magnet_data(1, &[link.block], &[link.target]),
        });
        self.active.insert((link.owner, link.block), link);
        Ok(output)
    }

    pub(crate) fn tick<F>(
        &mut self,
        room: &mut ArenaRoom,
        placements: Option<&PlacedSkills>,
        now: Instant,
        room_allowed: bool,
        mut online: F,
    ) -> MagnetOutput
    where
        F: FnMut(MemberId) -> bool,
    {
        if !room_allowed {
            return self.clear_all();
        }
        let mut output = MagnetOutput::default();
        let keys: Vec<_> = self.active.keys().copied().collect();
        for key in keys {
            let Some(mut link) = self.active.remove(&key) else {
                continue;
            };
            let owner = alive_owner(room, link.owner, link.owner_guid, link.block, &mut online);
            let target = target_pose(
                room,
                link.owner_guid,
                link.target,
                link.kind,
                now,
                &mut online,
            );
            if now.saturating_duration_since(link.started) >= link.duration
                || owner.is_none()
                || target.is_none()
            {
                finish(link, &mut output);
                continue;
            }
            let owner = owner.expect("checked owner");
            let target = target.expect("checked target");
            let delta: [f32; 3] = std::array::from_fn(|axis| target.pos[axis] - owner.pos[axis]);
            let distance = length(delta);
            if !distance.is_finite()
                || distance > LOCK_RANGE
                || !scene_visible(room, placements, owner.pos, target.pos)
            {
                finish(link, &mut output);
                continue;
            }
            if now >= link.next_force && distance > 1.0e-4 {
                let direction = delta.map(|axis| axis / distance);
                let separation = (0..3)
                    .map(|axis| (target.velocity[axis] - owner.velocity[axis]) * direction[axis])
                    .sum::<f32>();
                let magnitude = ((distance - PULL_STOP_DISTANCE).max(0.0) * PULL_SPRING
                    + separation * PULL_DAMPING)
                    .clamp(0.0, PULL_MAX);
                if !magnitude.is_finite() {
                    output.issues.push(MagnetError::InvalidPose);
                    finish(link, &mut output);
                    continue;
                }
                if magnitude > 0.0 {
                    let world_force = direction.map(|axis| axis * magnitude);
                    let owner_local = vehicle_local_vector(owner.rotation, world_force);
                    let target_local = match link.kind {
                        TargetKind::Player => {
                            vehicle_local_vector(target.rotation, world_force.map(|axis| -axis))
                        }
                        TargetKind::Robot => Some([0.0; 3]),
                    };
                    let count = if link.kind == TargetKind::Player {
                        2
                    } else {
                        1
                    };
                    let next = room.next_force_id.checked_add(count);
                    if owner_local.is_none() || target_local.is_none() || next.is_none() {
                        output.issues.push(if next.is_none() {
                            MagnetError::ForceIdsExhausted
                        } else {
                            MagnetError::InvalidPose
                        });
                        finish(link, &mut output);
                        continue;
                    }
                    let first = room.next_force_id;
                    room.next_force_id = next.expect("checked force ids");
                    let owner_frame = ArenaFrame {
                        to: Some(link.owner_guid),
                        body: crate::arena_messages::add_server_continuous_force(
                            first,
                            owner_local.expect("checked rotation"),
                            [0.0; 3],
                            0,
                            1,
                        ),
                    };
                    if link.kind == TargetKind::Player {
                        output.frames.push(owner_frame);
                        output.frames.push(ArenaFrame {
                            to: Some(link.target),
                            body: crate::arena_messages::add_server_continuous_force(
                                first + 1,
                                target_local.expect("checked rotation"),
                                [0.0; 3],
                                0,
                                1,
                            ),
                        });
                    } else {
                        output.robot_forces.push(RobotForce {
                            owner: link.owner,
                            block: link.block,
                            guid: link.target,
                            world_force: world_force.map(|axis| -axis),
                            owner_frame,
                        });
                    }
                }
                link.next_force = now + PULL_PERIOD;
            }
            self.active.insert(key, link);
        }
        output
    }

    pub(crate) fn cancel(&mut self, owner: MemberId, block: u64) -> MagnetOutput {
        let mut output = MagnetOutput::default();
        if let Some(link) = self.active.remove(&(owner, block)) {
            finish(link, &mut output);
        }
        output
    }

    pub(crate) fn remove_player(&mut self, guid: u64) -> MagnetOutput {
        let mut output = MagnetOutput::default();
        let keys: Vec<_> = self
            .active
            .iter()
            .filter_map(|(key, link)| {
                (link.owner_guid == guid || link.target == guid).then_some(*key)
            })
            .collect();
        for key in keys {
            if let Some(link) = self.active.remove(&key) {
                finish(link, &mut output);
            }
        }
        output
    }

    pub(crate) fn clear_all(&mut self) -> MagnetOutput {
        let mut output = MagnetOutput::default();
        for (_, link) in std::mem::take(&mut self.active) {
            finish(link, &mut output);
        }
        output
    }

    /// FULL resets stale mappings, including when the current list is empty.
    /// The caller sends this only to the entering member after entities exist.
    pub(crate) fn snapshot_frames(&self) -> Vec<ArenaFrame> {
        let blocks: Vec<_> = self.active.values().map(|link| link.block).collect();
        let targets: Vec<_> = self.active.values().map(|link| link.target).collect();
        vec![ArenaFrame {
            to: None,
            body: crate::arena_messages::encode_race_magnet_data(0, &blocks, &targets),
        }]
    }
}
