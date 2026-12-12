//! Private radial repulsion with one finite local force window per target.
//! The radius, caster-centered origin, and use of the catalog magnitude as
//! wire strength are private-server choices. No HP changes or robot forces.

use crate::arena::combat::{CombatCatalog, EquipmentControl, hitscan};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_infinite::ArenaFrame;
use crate::combat_skill_effects::{
    TargetCandidate, TargetError, TargetPolicy, force_template, select_targets,
};
use crate::combat_status::TeamScope;
use crate::munitions_scene::vehicle_local_vector;
use std::time::Instant;

const PRIVATE_RADIUS: f32 = 120.0;
const PRIVATE_FORCE_FRAMES: u32 = 1;

pub(crate) fn activate(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    block_guid: u64,
) -> Result<Vec<ArenaFrame>, RepulsionError> {
    let Some(member) = room.members.get(&ticket) else {
        return Ok(Vec::new());
    };
    let garage = crate::blueprints::garage_mode(member.plan.id);
    let Some(weapon) = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid)
        .and_then(|block| catalog.weapon(garage, block, EquipmentControl::Player))
    else {
        return Ok(Vec::new());
    };
    let Some(magnitude) = force_template(weapon.weapon_type_id)
        .map(|force| force.magnitude)
        .or_else(|| {
            // Football has a recovered strength but no original pos_delta.
            // The private pulse uses the same target-centred impulse as the
            // other variants and does not apply it to the ball.
            if (garage, weapon.weapon_type_id) != (15, 3_211_041) {
                return None;
            }
            catalog
                .actions
                .get("force_3211041")?
                .get("value")?
                .as_f64()
                .map(|strength| strength as f32)
        })
    else {
        return Ok(Vec::new());
    };
    let caster = member.player.id.get() as u64;
    let origin = member.snapshot.pos;
    let eligible = room_candidates(room, caster, origin);
    let forces = plan(
        caster,
        origin,
        PRIVATE_RADIUS,
        u32::MAX,
        magnitude,
        &eligible,
    )?;
    frames(&forces, &mut room.next_force_id, PRIVATE_FORCE_FRAMES)
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    guid: u64,
    position: [f32; 3],
    /// The recipient tank's current world rotation, in x/y/z/w order.
    rotation: [f32; 4],
}

#[derive(Debug, PartialEq)]
struct PlannedForce {
    recipient: u64,
    local_force: [f32; 3],
}

#[derive(Debug)]
pub(crate) enum RepulsionError {
    Target(TargetError),
    InvalidMagnitude,
    InvalidRotation(u64),
    ForceIdsExhausted,
    EmptyWindow,
}

/// Select only entered, unprotected live enemy players with clear scene LOS.
/// As in the existing melee path, missing or unknown geometry does not block.
/// The caster's origin should be taken from the current room pose by the host.
fn room_candidates(room: &ArenaRoom, caster: u64, origin: [f32; 3]) -> Vec<Candidate> {
    let now = Instant::now();
    room.members
        .values()
        .filter_map(|member| {
            let guid = member.player.id.get() as u64;
            let position = member.snapshot.pos;
            (member.entered
                && !member.dismantled
                && member.participation == Participation::Combat
                && !member.protected_until.is_some_and(|until| now < until)
                && hitscan::targetable_enemy(room, caster, guid)
                && room
                    .geometry
                    .as_deref()
                    .is_none_or(|geometry| geometry.line_of_sight(origin, position) != Some(false)))
            .then_some(Candidate {
                guid,
                position,
                rotation: member.snapshot.rotation,
            })
        })
        .collect()
}

/// Candidates must already pass participation, team and occlusion checks.
/// Radius is in room scene units. Closest targets win up to the private cap.
/// A target exactly at the origin has no defined radial direction and is omitted.
fn plan(
    caster: u64,
    origin: [f32; 3],
    radius: f32,
    max_targets: u32,
    magnitude: f32,
    candidates: &[Candidate],
) -> Result<Vec<PlannedForce>, RepulsionError> {
    if !magnitude.is_finite() || magnitude <= 0.0 {
        return Err(RepulsionError::InvalidMagnitude);
    }
    let eligible: Vec<_> = candidates
        .iter()
        .filter(|candidate| candidate.guid != caster && candidate.position != origin)
        .map(|candidate| TargetCandidate {
            guid: candidate.guid,
            team: 0,
            pos: candidate.position,
        })
        .collect();
    let policy = TargetPolicy {
        radius: Some(radius),
        scope: Some(TeamScope::Any),
        max_targets: Some(max_targets),
    };
    let selected = select_targets(&policy, origin, 0, &eligible).map_err(RepulsionError::Target)?;
    selected
        .into_iter()
        .map(|target| {
            // Room GUIDs are unique, and `target` came from the candidate slice.
            let candidate = candidates
                .iter()
                .find(|candidate| candidate.guid == target.guid)
                .unwrap();
            let offset = std::array::from_fn::<_, 3, _>(|axis| target.pos[axis] - origin[axis]);
            let distance = offset.iter().map(|axis| axis * axis).sum::<f32>().sqrt();
            let world_force = offset.map(|axis| axis / distance * magnitude);
            let local_force = vehicle_local_vector(candidate.rotation, world_force)
                .ok_or(RepulsionError::InvalidRotation(target.guid))?;
            Ok(PlannedForce {
                recipient: candidate.guid,
                local_force,
            })
        })
        .collect()
}

/// Allocate distinct IDs from the room's shared sequence before any delivery.
/// A single finite window is used per target, with no pulse renewal.
fn frames(
    forces: &[PlannedForce],
    next_force_id: &mut u32,
    lasting_frames: u32,
) -> Result<Vec<ArenaFrame>, RepulsionError> {
    if lasting_frames == 0 {
        return Err(RepulsionError::EmptyWindow);
    }
    let count = u32::try_from(forces.len()).map_err(|_| RepulsionError::ForceIdsExhausted)?;
    let next = next_force_id
        .checked_add(count)
        .ok_or(RepulsionError::ForceIdsExhausted)?;
    let first = *next_force_id;
    *next_force_id = next;
    Ok(forces
        .iter()
        .enumerate()
        .map(|(offset, force)| {
            let force_id = first + offset as u32;
            ArenaFrame {
                to: Some(force.recipient),
                body: crate::arena_messages::add_server_continuous_force(
                    force_id,
                    force.local_force,
                    [0.0; 3],
                    0,
                    lasting_frames,
                ),
            }
        })
        .collect())
}


