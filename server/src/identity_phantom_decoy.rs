//! Room-owned experimental appearance for the 1071 phantom core.
//!
//! One three-second copy and its ten-unit left offset are private rules. The
//! original server's phantom count, lifetime, type id and skin are unknown.
//! This entity never enters the room's player, robot, collision or HP ledgers.
//! Its client-side ColPick body can still contact scene and builder geometry.
//!
//! The recovered client creates 540 robots with the `robot` tag, and its
//! player_fire.can_fire returns false for that tag. A NONE-controlled remote
//! robot also does not acquire a local skill component. No fire, skill, aim
//! or combat action is forwarded here. Other client-side behavior still needs
//! two-client validation before this appearance is treated as complete.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::arena::combat::{CombatCatalog, EquipmentControl, grid_position_key};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::client_gameplay::ClientSnapshot;
use crate::trial_messages::{BlueprintData, StaticBlueprintData, TankUpdateSource};
use crate::{arena_messages, fields};

pub(crate) const BLOCK_TYPE: u32 = 1071;
const PRIVATE_LIFETIME: Duration = Duration::from_secs(3);
const PRIVATE_SIDE_OFFSET: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhantomError {
    InvalidOwner,
    NotEquipped,
    InvalidPose,
    InvalidBlueprint,
    Encoding,
}

struct Phantom {
    owner: MemberId,
    owner_guid: u64,
    source_block: u64,
    guid: u64,
    expires_at: Instant,
    source_plan: BlueprintData,
    offset: [f32; 3],
    last_owner_pose: ClientSnapshot,
    create: Vec<u8>,
    update: Vec<u8>,
}

pub(crate) struct PreparedPhantom(Phantom);

#[derive(Default)]
pub(crate) struct RoomPhantomDecoys {
    active: BTreeMap<MemberId, Phantom>,
}

fn frame(body: Vec<u8>) -> ArenaFrame {
    ArenaFrame { to: None, body }
}

fn owner_is_active(room: &ArenaRoom, owner: MemberId, guid: u64, block: u64) -> bool {
    let Some(member) = room.members.get(&owner) else {
        return false;
    };
    if member.player.id.get() as u64 != guid
        || !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || room.combat_alive.get(&guid) == Some(&false)
        || room.infinite.as_ref().is_some_and(|rules| {
            rules.phase() == ArenaPhase::Ended
                || rules.competitor(guid).is_some_and(|entry| !entry.alive)
        })
    {
        return false;
    }
    let Some(source) = member
        .plan
        .plan
        .iter()
        .find(|source| source.id == block && source.block_type == BLOCK_TYPE)
    else {
        return false;
    };
    let Ok(grid) = <[i16; 3]>::try_from(source.position.as_slice()) else {
        return false;
    };
    member
        .health
        .get(&grid_position_key(grid))
        .is_some_and(|health| health.block_guid == block && health.hp > 0)
}

fn live_owner<'a>(room: &'a ArenaRoom, phantom: &Phantom) -> Option<&'a crate::arena::ArenaMember> {
    let member = room.members.get(&phantom.owner)?;
    (owner_is_active(
        room,
        phantom.owner,
        phantom.owner_guid,
        phantom.source_block,
    ) && member.plan == phantom.source_plan)
        .then_some(member)
}

fn valid_pose(pose: ClientSnapshot) -> bool {
    pose.pos
        .iter()
        .chain(pose.rotation.iter())
        .chain(pose.velocity.iter())
        .chain(pose.angular_velocity.iter())
        .all(|axis| axis.is_finite())
}

fn side_offset(rotation: [f32; 4]) -> Option<[f32; 3]> {
    let [x, y, z, w] = rotation;
    // The existing helper rotates a world vector into local space. Its inverse
    // quaternion therefore transforms the owner's local left into the world.
    let left = crate::munitions_scene::vehicle_local_vector([-x, -y, -z, w], [-1.0, 0.0, 0.0])?;
    let length = (left[0] * left[0] + left[2] * left[2]).sqrt();
    if !length.is_finite() {
        return None;
    }
    if length < 1.0e-4 {
        return Some([-PRIVATE_SIDE_OFFSET, 0.0, 0.0]);
    }
    Some([
        left[0] * PRIVATE_SIDE_OFFSET / length,
        0.0,
        left[2] * PRIVATE_SIDE_OFFSET / length,
    ])
}

fn phantom_pose(mut owner: ClientSnapshot, offset: [f32; 3]) -> Option<ClientSnapshot> {
    if !valid_pose(owner) {
        return None;
    }
    for (axis, offset) in owner.pos.iter_mut().zip(offset) {
        *axis += offset;
    }
    valid_pose(owner).then_some(owner)
}

fn create_frame(
    guid: u64,
    owner_guid: u64,
    name: &[u8],
    pose: ClientSnapshot,
    plan: &BlueprintData,
    team: Option<u8>,
    collision_id: u32,
) -> Result<Vec<u8>, PhantomError> {
    // Type 90 is an existing private-server robot template, not a recovered
    // 1071 phantom type. The following 1000 carries the owner's real plan.
    let mut body = arena_messages::create_robot(
        guid,
        name,
        crate::arena_bot_runtime::ORIGINAL_BOT_TANK_ID,
        pose.pos,
        pose.rotation,
        owner_guid,
        u32::from(team.unwrap_or(0)),
        collision_id,
        true,
        0,
        0,
    )
    .map_err(|_| PhantomError::Encoding)?;

    // The shared helper writes master=1, team=1, ctrl=0 and an empty painting
    // list. Keep its 540 prefix, replace that tail with this room's relation
    // flags and the actual saved painting plans.
    if !body.ends_with(&[1, 1, 0, 0]) {
        return Err(PhantomError::Encoding);
    }
    body.truncate(body.len() - 4);
    body.extend_from_slice(&[1, u8::from(team.is_some()), 0]);
    body.extend(fields::encode_uleb32(plan.painting_plans.len()));
    for painting in &plan.painting_plans {
        body.extend(fields::encode_u32(painting.type_id));
        body.extend(fields::encode_uleb32(painting.colors.len()));
        for color in &painting.colors {
            body.extend(fields::encode_u32(*color));
        }
    }
    Ok(body)
}

impl RoomPhantomDecoys {
    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// Validate and encode before normal 3041 admission. This does not publish
    /// or register an entity. Commit only after that same activation succeeds.
    pub(crate) fn prepare(
        room: &ArenaRoom,
        owner: MemberId,
        block: u64,
        catalog: &CombatCatalog,
        collision_id: u32,
        now: Instant,
    ) -> Result<PreparedPhantom, PhantomError> {
        let member = room.members.get(&owner).ok_or(PhantomError::InvalidOwner)?;
        let owner_guid = member.player.id.get() as u64;
        if !owner_is_active(room, owner, owner_guid, block) {
            return Err(PhantomError::NotEquipped);
        }
        let source = member
            .plan
            .plan
            .iter()
            .find(|source| source.id == block)
            .ok_or(PhantomError::NotEquipped)?;
        let garage = crate::blueprints::garage_mode(member.plan.id);
        let weapon = catalog
            .weapon(garage, source, EquipmentControl::Player)
            .ok_or(PhantomError::NotEquipped)?;
        if weapon.weapon_type_id != BLOCK_TYPE
            || weapon.config.skill_type.as_deref() != Some("skill_phantom_core")
        {
            return Err(PhantomError::NotEquipped);
        }
        let offset = side_offset(member.snapshot.rotation).ok_or(PhantomError::InvalidPose)?;
        let pose = phantom_pose(member.snapshot, offset).ok_or(PhantomError::InvalidPose)?;
        let expires_at = now
            .checked_add(PRIVATE_LIFETIME)
            .ok_or(PhantomError::InvalidPose)?;
        let static_plan = StaticBlueprintData::from_blueprint(&member.plan);
        let plan = crate::arena::instantiate_blueprint(&static_plan);
        let mass = catalog
            .total_mass(garage, &plan)
            .map_err(|_| PhantomError::InvalidBlueprint)?;
        if !mass.is_finite() || mass <= 0.0 {
            return Err(PhantomError::InvalidBlueprint);
        }
        let guid = crate::world::next_entity_guid();
        let team = room.combat_teams.get(&owner_guid).copied();
        let create = create_frame(
            guid,
            owner_guid,
            member.player.name.as_bytes(),
            pose,
            &plan,
            team,
            collision_id,
        )?;
        let update = arena_messages::update_tank_plan(
            guid,
            &plan,
            mass,
            TankUpdateSource::Init3,
            catalog,
            garage,
        )
        .map_err(|_| PhantomError::Encoding)?;
        Ok(PreparedPhantom(Phantom {
            owner,
            owner_guid,
            source_block: block,
            guid,
            expires_at,
            source_plan: member.plan.clone(),
            offset,
            last_owner_pose: member.snapshot,
            create,
            update,
        }))
    }

    /// Replace an older private decoy before publishing the new one.
    pub(crate) fn commit(&mut self, prepared: PreparedPhantom) -> Vec<ArenaFrame> {
        let phantom = prepared.0;
        let mut frames = self.remove_owner(phantom.owner);
        let pose = phantom_pose(phantom.last_owner_pose, phantom.offset)
            .expect("prepared phantom pose remains valid");
        frames.push(frame(phantom.create.clone()));
        frames.push(frame(phantom.update.clone()));
        frames.push(frame(arena_messages::physics_full(phantom.guid, &pose)));
        self.active.insert(phantom.owner, phantom);
        frames
    }

    /// Room ticks consume only the owner's accepted room snapshot. The caller
    /// clears the controller when a non-infinite mode ends.
    pub(crate) fn tick<F>(
        &mut self,
        room: &ArenaRoom,
        now: Instant,
        mut online: F,
    ) -> Vec<ArenaFrame>
    where
        F: FnMut(MemberId) -> bool,
    {
        let mut frames = Vec::new();
        self.active.retain(|owner, phantom| {
            if now >= phantom.expires_at || !online(*owner) {
                frames.push(frame(arena_messages::delete_entity(phantom.guid)));
                return false;
            }
            let Some(member) = live_owner(room, phantom) else {
                frames.push(frame(arena_messages::delete_entity(phantom.guid)));
                return false;
            };
            let Some(pose) = phantom_pose(member.snapshot, phantom.offset) else {
                frames.push(frame(arena_messages::delete_entity(phantom.guid)));
                return false;
            };
            if member.snapshot != phantom.last_owner_pose {
                let stride = member
                    .snapshot
                    .frame_cnt
                    .checked_sub(phantom.last_owner_pose.frame_cnt)
                    .and_then(|delta| u8::try_from(delta).ok())
                    .filter(|delta| *delta > 0)
                    .unwrap_or(1);
                frames.push(frame(arena_messages::physics_interval(
                    phantom.guid,
                    &pose,
                    stride,
                )));
                phantom.last_owner_pose = member.snapshot;
            }
            true
        });
        frames
    }

    pub(crate) fn remove_owner(&mut self, owner: MemberId) -> Vec<ArenaFrame> {
        self.active
            .remove(&owner)
            .map(|phantom| vec![frame(arena_messages::delete_entity(phantom.guid))])
            .unwrap_or_default()
    }

    pub(crate) fn clear(&mut self) -> Vec<ArenaFrame> {
        std::mem::take(&mut self.active)
            .into_values()
            .map(|phantom| frame(arena_messages::delete_entity(phantom.guid)))
            .collect()
    }

    /// Replay only to the joining session after its owner entity exists.
    /// Disconnect cleanup must run before this call.
    pub(crate) fn entry_frames(&self, room: &ArenaRoom, now: Instant) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for phantom in self.active.values() {
            if now >= phantom.expires_at {
                continue;
            }
            let Some(member) = live_owner(room, phantom) else {
                continue;
            };
            let Some(pose) = phantom_pose(member.snapshot, phantom.offset) else {
                continue;
            };
            frames.push(phantom.create.clone());
            frames.push(phantom.update.clone());
            frames.push(arena_messages::physics_full(phantom.guid, &pose));
        }
        frames
    }
}


