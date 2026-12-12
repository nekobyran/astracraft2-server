//! Room-owned private-server gravity gun state for vehicles and football.
//!
//! Search/control/persist times and force values come from the catalog. Range,
//! aim cone, single-target limit, hold position, force scheduling, ball speed
//! and assigning the catalog force value to pull/release are private rules.
//! They are not claims about original-server target selection or physics.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::arena::combat::{CombatCatalog, EquipmentControl, SkillConfig, hitscan};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_infinite::ArenaFrame;
use crate::client_gameplay::ClientSnapshot;
use crate::munitions_scene::vehicle_local_vector;

const PRIVATE_RANGE: f32 = 200.0;
const PRIVATE_CONE_COS: f32 = std::f32::consts::FRAC_1_SQRT_2;
const PRIVATE_HOLD_DISTANCE: f32 = 30.0;
const PRIVATE_BALL_SPEED: f32 = 200.0;
const PRIVATE_FORCE_PERIOD: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BallSnapshot {
    pub guid: u64,
    pub pos: [f32; 3],
    pub velocity: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BallCommand {
    Hold {
        guid: u64,
        owner_guid: u64,
        hold_pos: [f32; 3],
    },
    Launch {
        guid: u64,
        owner_guid: u64,
        velocity: [f32; 3],
    },
    Release {
        guid: u64,
        owner_guid: u64,
    },
}

pub(crate) struct TargetUpdate {
    pub owner_guid: u64,
    pub block: u64,
    pub target: Option<u64>,
}

pub(crate) struct Shot {
    pub owner_guid: u64,
    pub block: u64,
}

pub(crate) struct Finished {
    pub owner: MemberId,
    pub owner_guid: u64,
    pub block: u64,
    pub config: SkillConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GravityError {
    AlreadyActive,
    InvalidOwner,
    NotEquipped,
    InvalidConfig,
    InvalidForce(u64),
    InvalidRotation(u64),
    ForceIdsExhausted,
}

#[derive(Default)]
pub(crate) struct GravityOutput {
    pub targets: Vec<TargetUpdate>,
    pub frames: Vec<ArenaFrame>,
    pub shots: Vec<Shot>,
    pub finished: Vec<Finished>,
    pub balls: Vec<BallCommand>,
    pub issues: Vec<GravityError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GravityTarget {
    Vehicle(u64),
    Ball(u64),
}

impl GravityTarget {
    fn guid(self) -> u64 {
        match self {
            Self::Vehicle(guid) | Self::Ball(guid) => guid,
        }
    }
}

struct GravityGun {
    owner: MemberId,
    owner_guid: u64,
    block: u64,
    config: SkillConfig,
    search_time: Duration,
    control_time: Duration,
    persist_time: Duration,
    strength: f32,
    started: Instant,
    target: Option<GravityTarget>,
    controlled_at: Option<Instant>,
    next_force_at: Instant,
}

#[derive(Default)]
pub(crate) struct RoomGravityGuns {
    active: BTreeMap<(MemberId, u64), GravityGun>,
}

fn duration(value: Option<f32>) -> Option<Duration> {
    let value = value.filter(|value| value.is_finite() && *value > 0.0)?;
    Duration::try_from_secs_f32(value).ok()
}

fn length(vector: [f32; 3]) -> f32 {
    vector.iter().map(|value| value * value).sum::<f32>().sqrt()
}

fn normalized(vector: [f32; 3]) -> Option<[f32; 3]> {
    let norm = length(vector);
    (norm.is_finite() && norm > 1.0e-4).then(|| vector.map(|value| value / norm))
}

fn owner_valid<F>(room: &ArenaRoom, gun: &GravityGun, online: &mut F) -> bool
where
    F: FnMut(MemberId) -> bool,
{
    let Some(member) = room.members.get(&gun.owner) else {
        return false;
    };
    online(gun.owner)
        && member.player.id.get() as u64 == gun.owner_guid
        && member.entered
        && !member.dismantled
        && member.participation == Participation::Combat
        && room.combat_alive.get(&gun.owner_guid) != Some(&false)
        && room.infinite.as_ref().is_none_or(|rules| {
            rules.phase() != crate::arena_infinite::ArenaPhase::Ended
                && rules
                    .competitor(gun.owner_guid)
                    .is_none_or(|entry| entry.alive)
        })
        && !room.has_spec_perm(gun.owner_guid, crate::combat_status::COMBAT_SPEC_INVISIBLE)
        && member
            .plan
            .plan
            .iter()
            .any(|block| block.id == gun.block && block.block_type == 3211010)
        && member
            .health
            .values()
            .any(|block| block.block_guid == gun.block && block.hp > 0)
}

fn aim(room: &ArenaRoom, gun: &GravityGun) -> Option<([f32; 3], [f32; 3])> {
    let member = room.members.get(&gun.owner)?;
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == gun.block)?;
    let barrel = member.barrels.get(&gun.block)?;
    if !matches!(barrel.selected, -1 | 0) {
        return None;
    }
    let position = *barrel.positions.first()?;
    if !position.iter().all(|value| value.is_finite()) {
        return None;
    }
    let direction = normalized(*barrel.directions.first()?)?;
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let origin = crate::arena::volley::block_world_position(
        member.snapshot,
        crate::arena::combat::grid_position_key(grid),
    );
    origin
        .iter()
        .all(|value| value.is_finite())
        .then_some((origin, direction))
}

fn visible(room: &ArenaRoom, from: [f32; 3], to: [f32; 3]) -> bool {
    room.geometry
        .as_deref()
        .is_none_or(|geometry| geometry.line_of_sight(from, to) != Some(false))
}

fn vehicle_pose<F>(
    room: &ArenaRoom,
    owner_guid: u64,
    target: u64,
    now: Instant,
    online: &mut F,
) -> Option<ClientSnapshot>
where
    F: FnMut(MemberId) -> bool,
{
    let (ticket, member) = room
        .members
        .iter()
        .find(|(_, member)| member.player.id.get() as u64 == target)?;
    let pair = (owner_guid.min(target), owner_guid.max(target));
    if !online(*ticket)
        || !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || member.protected_until.is_some_and(|until| now < until)
        || !hitscan::targetable_enemy(room, owner_guid, target)
        || room.has_spec_perm(target, crate::combat_status::COMBAT_SPEC_IMMUTE)
        || room.has_spec_perm(target, crate::combat_status::COMBAT_SPEC_INVISIBLE)
        || (room.is_creative() && !room.creative_duels.contains(&pair))
    {
        return None;
    }
    let pose = member.snapshot;
    pose.pos
        .iter()
        .chain(pose.velocity.iter())
        .chain(pose.rotation.iter())
        .all(|value| value.is_finite())
        .then_some(pose)
}

fn target_position<F>(
    room: &ArenaRoom,
    gun: &GravityGun,
    ball: Option<BallSnapshot>,
    now: Instant,
    online: &mut F,
) -> Option<([f32; 3], Option<ClientSnapshot>)>
where
    F: FnMut(MemberId) -> bool,
{
    match gun.target? {
        GravityTarget::Vehicle(guid) => {
            let pose = vehicle_pose(room, gun.owner_guid, guid, now, online)?;
            Some((pose.pos, Some(pose)))
        }
        GravityTarget::Ball(guid) => {
            let ball =
                ball.filter(|ball| ball.guid == guid && ball.pos.iter().all(|v| v.is_finite()))?;
            Some((ball.pos, None))
        }
    }
}

fn in_cone(origin: [f32; 3], direction: [f32; 3], target: [f32; 3]) -> Option<f32> {
    let offset: [f32; 3] = std::array::from_fn(|axis| target[axis] - origin[axis]);
    let distance = length(offset);
    if !distance.is_finite() || distance <= 1.0e-4 || distance > PRIVATE_RANGE {
        return None;
    }
    let dot = (0..3)
        .map(|axis| direction[axis] * offset[axis])
        .sum::<f32>()
        / distance;
    (dot >= PRIVATE_CONE_COS).then_some(distance)
}

fn force_frame(
    room: &mut ArenaRoom,
    recipient: u64,
    rotation: [f32; 4],
    force: [f32; 3],
) -> Result<Option<ArenaFrame>, GravityError> {
    let magnitude = length(force);
    if !magnitude.is_finite() {
        return Err(GravityError::InvalidForce(recipient));
    }
    if magnitude <= 1.0e-4 {
        return Ok(None);
    }
    let local =
        vehicle_local_vector(rotation, force).ok_or(GravityError::InvalidRotation(recipient))?;
    let next = room
        .next_force_id
        .checked_add(1)
        .ok_or(GravityError::ForceIdsExhausted)?;
    let id = room.next_force_id;
    room.next_force_id = next;
    Ok(Some(ArenaFrame {
        to: Some(recipient),
        body: crate::arena_messages::add_server_continuous_force(id, local, [0.0; 3], 0, 1),
    }))
}

fn finish(gun: GravityGun, output: &mut GravityOutput, ball_launched: bool) {
    if let Some(target) = gun.target {
        output.targets.push(TargetUpdate {
            owner_guid: gun.owner_guid,
            block: gun.block,
            target: None,
        });
        if let GravityTarget::Ball(guid) = target
            && !ball_launched
        {
            output.balls.push(BallCommand::Release {
                guid,
                owner_guid: gun.owner_guid,
            });
        }
    }
    output.finished.push(Finished {
        owner: gun.owner,
        owner_guid: gun.owner_guid,
        block: gun.block,
        config: gun.config,
    });
}

impl RoomGravityGuns {
    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub(crate) fn contains(&self, owner: MemberId, block: u64) -> bool {
        self.active.contains_key(&(owner, block))
    }

    /// Called after the normal skill and cooldown admission. A barrel is not
    /// required here because 3040 may arrive during the search window.
    pub(crate) fn begin(
        &mut self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        owner: MemberId,
        block: u64,
        now: Instant,
    ) -> Result<(), GravityError> {
        if self.contains(owner, block) {
            return Err(GravityError::AlreadyActive);
        }
        let member = room.members.get(&owner).ok_or(GravityError::InvalidOwner)?;
        let owner_guid = member.player.id.get() as u64;
        let blueprint = member
            .plan
            .plan
            .iter()
            .find(|item| item.id == block && item.block_type == 3211010)
            .ok_or(GravityError::NotEquipped)?;
        let weapon = catalog
            .weapon(
                crate::blueprints::garage_mode(member.plan.id),
                blueprint,
                EquipmentControl::Player,
            )
            .ok_or(GravityError::NotEquipped)?;
        if weapon.config.component() != Some("skill_gravity_gun") {
            return Err(GravityError::NotEquipped);
        }
        let search_time =
            duration(weapon.config.gravity_gun_search_time).ok_or(GravityError::InvalidConfig)?;
        let control_time =
            duration(weapon.config.gravity_gun_ctrl_time).ok_or(GravityError::InvalidConfig)?;
        let persist_time =
            duration(weapon.config.persist_time).ok_or(GravityError::InvalidConfig)?;
        let strength = catalog
            .actions
            .get(&format!("force_{}", weapon.weapon_type_id))
            .and_then(|row| row.get("value"))
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32)
            .filter(|value| value.is_finite() && *value > 0.0)
            .ok_or(GravityError::InvalidConfig)?;
        let gun = GravityGun {
            owner,
            owner_guid,
            block,
            config: weapon.config,
            search_time,
            control_time,
            persist_time,
            strength,
            started: now,
            target: None,
            controlled_at: None,
            next_force_at: now,
        };
        if !owner_valid(room, &gun, &mut |_| true) {
            return Err(GravityError::InvalidOwner);
        }
        self.active.insert((owner, block), gun);
        Ok(())
    }

    pub(crate) fn tick<F>(
        &mut self,
        room: &mut ArenaRoom,
        ball: Option<BallSnapshot>,
        now: Instant,
        room_allowed: bool,
        mut online: F,
    ) -> GravityOutput
    where
        F: FnMut(MemberId) -> bool,
    {
        if !room_allowed {
            return self.clear_all();
        }
        let mut output = GravityOutput::default();
        let keys: Vec<_> = self.active.keys().copied().collect();
        for key in keys {
            let Some(mut gun) = self.active.remove(&key) else {
                continue;
            };
            if !owner_valid(room, &gun, &mut online)
                || now.saturating_duration_since(gun.started) >= gun.persist_time
                || gun
                    .controlled_at
                    .is_some_and(|start| now.saturating_duration_since(start) >= gun.control_time)
            {
                finish(gun, &mut output, false);
                continue;
            }
            if gun.target.is_none() {
                if now.saturating_duration_since(gun.started) >= gun.search_time {
                    finish(gun, &mut output, false);
                    continue;
                }
                if let Some((origin, direction)) = aim(room, &gun) {
                    let held: Vec<_> = self
                        .active
                        .values()
                        .filter_map(|other| other.target.map(GravityTarget::guid))
                        .collect();
                    let mut best: Option<(f32, GravityTarget)> = None;
                    for member in room.members.values() {
                        let guid = member.player.id.get() as u64;
                        if held.contains(&guid) {
                            continue;
                        }
                        let Some(pose) = vehicle_pose(room, gun.owner_guid, guid, now, &mut online)
                        else {
                            continue;
                        };
                        let Some(distance) = in_cone(origin, direction, pose.pos) else {
                            continue;
                        };
                        if visible(room, origin, pose.pos)
                            && best.is_none_or(|(prior, _)| distance < prior)
                        {
                            best = Some((distance, GravityTarget::Vehicle(guid)));
                        }
                    }
                    if let Some(ball) = ball.filter(|ball| {
                        ball.guid != 0
                            && !held.contains(&ball.guid)
                            && ball
                                .pos
                                .iter()
                                .chain(ball.velocity.iter())
                                .all(|v| v.is_finite())
                    }) && let Some(distance) = in_cone(origin, direction, ball.pos)
                        && visible(room, origin, ball.pos)
                        && best.is_none_or(|(prior, _)| distance < prior)
                    {
                        best = Some((distance, GravityTarget::Ball(ball.guid)));
                    }
                    if let Some((_, target)) = best {
                        gun.target = Some(target);
                        gun.controlled_at = Some(now);
                        output.targets.push(TargetUpdate {
                            owner_guid: gun.owner_guid,
                            block: gun.block,
                            target: Some(target.guid()),
                        });
                    }
                }
            }
            if let Some(target) = gun.target {
                let Some((origin, direction)) = aim(room, &gun) else {
                    finish(gun, &mut output, false);
                    continue;
                };
                let Some((position, pose)) = target_position(room, &gun, ball, now, &mut online)
                else {
                    finish(gun, &mut output, false);
                    continue;
                };
                let distance = length(std::array::from_fn(|axis| position[axis] - origin[axis]));
                if !distance.is_finite()
                    || distance > PRIVATE_RANGE
                    || !visible(room, origin, position)
                {
                    finish(gun, &mut output, false);
                    continue;
                }
                let hold_pos = std::array::from_fn(|axis| {
                    origin[axis] + direction[axis] * PRIVATE_HOLD_DISTANCE
                });
                match (target, pose) {
                    (GravityTarget::Ball(guid), _) => output.balls.push(BallCommand::Hold {
                        guid,
                        owner_guid: gun.owner_guid,
                        hold_pos,
                    }),
                    (GravityTarget::Vehicle(guid), Some(pose)) if now >= gun.next_force_at => {
                        let desired: [f32; 3] = std::array::from_fn(|axis| {
                            (hold_pos[axis] - pose.pos[axis])
                                * (gun.strength / PRIVATE_HOLD_DISTANCE)
                                - pose.velocity[axis] * (gun.strength * 0.02)
                        });
                        let magnitude = length(desired);
                        let force = if magnitude > gun.strength {
                            desired.map(|value| value * gun.strength / magnitude)
                        } else {
                            desired
                        };
                        match force_frame(room, guid, pose.rotation, force) {
                            Ok(Some(frame)) => output.frames.push(frame),
                            Ok(None) => {}
                            Err(error) => {
                                output.issues.push(error);
                                finish(gun, &mut output, false);
                                continue;
                            }
                        }
                        gun.next_force_at = now + PRIVATE_FORCE_PERIOD;
                    }
                    _ => {}
                }
            }
            self.active.insert(key, gun);
        }
        output
    }

    pub(crate) fn release<F>(
        &mut self,
        room: &mut ArenaRoom,
        ball: Option<BallSnapshot>,
        owner: MemberId,
        block: u64,
        now: Instant,
        mut online: F,
    ) -> GravityOutput
    where
        F: FnMut(MemberId) -> bool,
    {
        let mut output = GravityOutput::default();
        let Some(gun) = self.active.remove(&(owner, block)) else {
            return output;
        };
        let mut shot = false;
        let mut ball_launched = false;
        if owner_valid(room, &gun, &mut online)
            && now.saturating_duration_since(gun.started) < gun.persist_time
            && gun
                .controlled_at
                .is_some_and(|start| now.saturating_duration_since(start) < gun.control_time)
            && let Some((origin, direction)) = aim(room, &gun)
            && let Some((position, pose)) = target_position(room, &gun, ball, now, &mut online)
            && length(std::array::from_fn(|axis| position[axis] - origin[axis])) <= PRIVATE_RANGE
            && visible(room, origin, position)
        {
            match (gun.target, pose) {
                (Some(GravityTarget::Vehicle(guid)), Some(pose)) => {
                    match force_frame(
                        room,
                        guid,
                        pose.rotation,
                        direction.map(|value| value * gun.strength),
                    ) {
                        Ok(Some(frame)) => {
                            output.frames.push(frame);
                            shot = true;
                        }
                        Ok(None) => {}
                        Err(error) => output.issues.push(error),
                    }
                }
                (Some(GravityTarget::Ball(guid)), _) => {
                    output.balls.push(BallCommand::Launch {
                        guid,
                        owner_guid: gun.owner_guid,
                        velocity: direction.map(|value| value * PRIVATE_BALL_SPEED),
                    });
                    shot = true;
                    ball_launched = true;
                }
                _ => {}
            }
        }
        if shot {
            output.shots.push(Shot {
                owner_guid: gun.owner_guid,
                block: gun.block,
            });
        }
        finish(gun, &mut output, ball_launched);
        output
    }

    pub(crate) fn cancel(&mut self, owner: MemberId, block: u64) -> GravityOutput {
        let mut output = GravityOutput::default();
        if let Some(gun) = self.active.remove(&(owner, block)) {
            finish(gun, &mut output, false);
        }
        output
    }

    pub(crate) fn remove_owner(&mut self, guid: u64) -> GravityOutput {
        let mut output = GravityOutput::default();
        let keys: Vec<_> = self
            .active
            .iter()
            .filter_map(|(key, gun)| {
                (gun.owner_guid == guid || gun.target.is_some_and(|target| target.guid() == guid))
                    .then_some(*key)
            })
            .collect();
        for key in keys {
            if let Some(gun) = self.active.remove(&key) {
                finish(gun, &mut output, false);
            }
        }
        output
    }

    pub(crate) fn clear_all(&mut self) -> GravityOutput {
        let mut output = GravityOutput::default();
        for (_, gun) in std::mem::take(&mut self.active) {
            finish(gun, &mut output, false);
        }
        output
    }

    /// The caller sends these bodies only to the newly entered member, after
    /// that member has received the target entities themselves.
    pub(crate) fn snapshot_target_frames(&self) -> Vec<ArenaFrame> {
        self.active
            .values()
            .filter_map(|gun| {
                let target = gun.target?;
                Some(ArenaFrame {
                    to: None,
                    body: crate::arena_messages::gravity_gun_targets(
                        gun.owner_guid,
                        gun.block,
                        &[target.guid()],
                    ),
                })
            })
            .collect()
    }
}


