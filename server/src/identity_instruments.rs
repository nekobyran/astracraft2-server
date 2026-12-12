//! Tool-module server state recovered from the original NXS scripts.
//!
//! Only fields that the archived scripts expose are used here:
//!
//! * `module/space_beacon.nxs`: `MAX_POS_NUM = 60`,
//!   `xgame/system/space_beacon.nxs __tick_interval__ = 0.04`, and
//!   `Module.get_target_pos` returns `pos_deque[1]` when the deque holds more
//!   than one sample. `component_skill_space_beacon` forwards that value as the
//!   `target_pos` DTO field of `s_perform_skill` (3041).
//! * `catalog skills.3111020`: `max_distance = 400`, `target_radius = 50`,
//!   and `detect_last_time = 3`. The private detector lasts three seconds
//!   after an actual projectile contact and reports the nearest visible enemy.
//! * `catalog skills.3111050` with `min_skill_phase = 1`,
//!   `max_skill_phase = 2`; `component_skill_data_storage` picks the repair-kit
//!   phase and the second press sends `target_list`.
//! * `block_trumpet_data.trumpet_sound_id` stores a lobby-item setting id.
//!   The matching lobby-item row supplies the sound id and sound type.
//!   The receiving client separately resolves the block skin for the effect.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use crate::arena::{ArenaRoom, Participation};
use crate::arena_infinite::ArenaFrame;
use crate::arena_messages;
use crate::client_gameplay::ClientSnapshot;
use crate::trial_messages::BlueprintData;

#[path = "trumpet_sounds_12010.rs"]
mod trumpet_sounds;

/// `catalog skills.3111020.max_distance`.
pub const DETECTOR_MAX_DISTANCE: f32 = 400.0;
/// `catalog skills.3111020.target_radius`.
pub const DETECTOR_TARGET_RADIUS: f32 = 50.0;
/// Private active lifetime after contact, using `skills.3111020.detect_last_time`.
pub const DETECTOR_LIFETIME: f64 = 3.0;

fn distance_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// One enemy pose handed to a detector.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InstrumentTarget {
    pub guid: u64,
    pub pos: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DetectorAnchor {
    World { sight_offset: [f32; 3] },
    Vehicle { target: u64, local: [f32; 3] },
}

/// Server-owned contact point. No client-side attachment model is implied.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectorEntity {
    pub guid: u64,
    pub owner: u64,
    pub block_guid: u64,
    pub weapon_type: u32,
    pub skin_type: u32,
    pub position: [f32; 3],
    pub expires_at: f64,
    expires_at_instant: Option<Instant>,
    /// Targets already reported with 382 so the same target is not re-sent.
    pub spotted: BTreeSet<u64>,
    anchor: DetectorAnchor,
}

/// Detection diff for one tick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DetectorTick {
    pub entered: Vec<u64>,
    pub left: Vec<u64>,
}

impl DetectorEntity {
    pub fn new(
        guid: u64,
        owner: u64,
        block_guid: u64,
        weapon_type: u32,
        skin_type: u32,
        position: [f32; 3],
        now: f64,
    ) -> Self {
        Self {
            guid,
            owner,
            block_guid,
            weapon_type,
            skin_type,
            position,
            expires_at: now + DETECTOR_LIFETIME,
            expires_at_instant: None,
            spotted: BTreeSet::new(),
            anchor: DetectorAnchor::World {
                sight_offset: [0.0; 3],
            },
        }
    }

    /// Keep a real scene contact fixed, but start visibility queries just on
    /// the incoming side of its surface. The 0.01 offset is a private choice.
    pub(crate) fn attach_to_world(&mut self, incoming: [f32; 3]) {
        self.anchor = DetectorAnchor::World {
            sight_offset: incoming.map(|axis| -axis * 0.01),
        };
    }

    pub(crate) fn set_expiry_instant(&mut self, expires_at: Instant) {
        self.expires_at_instant = Some(expires_at);
    }

    fn expired_at(&self, now: f64, monotonic_now: Instant) -> bool {
        self.expires_at_instant
            .map_or_else(|| self.expired(now), |end| monotonic_now >= end)
    }

    /// Follow the struck vehicle using the actual contact's local offset.
    /// The original dynamic attachment behavior has not been recovered.
    pub(crate) fn attach_to_vehicle(&mut self, target: u64, pose: ClientSnapshot) -> bool {
        let world_offset = std::array::from_fn(|axis| self.position[axis] - pose.pos[axis]);
        let Some(local) = crate::munitions_scene::vehicle_local_vector(pose.rotation, world_offset)
        else {
            return false;
        };
        self.anchor = DetectorAnchor::Vehicle { target, local };
        true
    }

    fn update_anchor(&mut self, poses: &BTreeMap<u64, ClientSnapshot>) -> bool {
        match self.anchor {
            DetectorAnchor::World { .. } => true,
            DetectorAnchor::Vehicle { target, local } => {
                let Some(pose) = poses.get(&target) else {
                    return false;
                };
                let [x, y, z, w] = pose.rotation;
                let Some(world) =
                    crate::munitions_scene::vehicle_local_vector([-x, -y, -z, w], local)
                else {
                    return false;
                };
                self.position = std::array::from_fn(|axis| pose.pos[axis] + world[axis]);
                true
            }
        }
    }

    fn sight_origin(&self) -> [f32; 3] {
        match self.anchor {
            DetectorAnchor::World { sight_offset } => {
                std::array::from_fn(|axis| self.position[axis] + sight_offset[axis])
            }
            DetectorAnchor::Vehicle { .. } => self.position,
        }
    }

    /// Pick the nearest visible hostile as the existing private-server rule.
    /// A single-target frame alone does not establish an original target cap.
    pub fn tick<F>(
        &mut self,
        now: f64,
        owner_pos: Option<[f32; 3]>,
        candidates: &[InstrumentTarget],
        hostile: &BTreeMap<u64, u8>,
        visible: &F,
    ) -> DetectorTick
    where
        F: Fn([f32; 3], [f32; 3]) -> bool,
    {
        self.tick_with_expiration(
            now >= self.expires_at,
            owner_pos,
            candidates,
            hostile,
            visible,
        )
    }

    fn tick_with_expiration<F>(
        &mut self,
        expired: bool,
        owner_pos: Option<[f32; 3]>,
        candidates: &[InstrumentTarget],
        hostile: &BTreeMap<u64, u8>,
        visible: &F,
    ) -> DetectorTick
    where
        F: Fn([f32; 3], [f32; 3]) -> bool,
    {
        if expired
            || owner_pos.is_none_or(|owner| {
                distance_sq(owner, self.position) > DETECTOR_MAX_DISTANCE.powi(2)
            })
        {
            let mut tick = DetectorTick::default();
            tick.left.extend(self.spotted.iter().copied());
            self.spotted.clear();
            return tick;
        }
        let sight_origin = self.sight_origin();
        let nearest = candidates
            .iter()
            .filter(|candidate| candidate.guid != self.owner)
            .filter(|candidate| hostile_between(hostile, self.owner, candidate.guid))
            .filter(|candidate| {
                distance_sq(self.position, candidate.pos) <= DETECTOR_TARGET_RADIUS.powi(2)
            })
            .filter(|candidate| visible(sight_origin, candidate.pos))
            .min_by(|left, right| {
                distance_sq(self.position, left.pos)
                    .total_cmp(&distance_sq(self.position, right.pos))
            })
            .map(|candidate| candidate.guid);
        let mut tick = DetectorTick::default();
        if let Some(target) = nearest {
            tick.left
                .extend(self.spotted.iter().copied().filter(|guid| *guid != target));
            if !self.spotted.contains(&target) {
                tick.entered.push(target);
            }
            self.spotted.clear();
            self.spotted.insert(target);
        } else {
            tick.left.extend(self.spotted.iter().copied());
            self.spotted.clear();
        }
        tick
    }

    pub fn expired(&self, now: f64) -> bool {
        now >= self.expires_at
    }
}

fn hostile_between(teams: &BTreeMap<u64, u8>, owner: u64, target: u64) -> bool {
    if owner == target {
        return false;
    }
    match (teams.get(&owner), teams.get(&target)) {
        (Some(owner_team), Some(target_team)) => owner_team != target_team,
        _ => false,
    }
}

/// Advance the room's detectors. 382/383 go only to the owning player as a
/// private information policy. Expiry and lost attachments clear each spot.
pub fn tick_detectors<F>(room: &mut ArenaRoom, now: f64, visible: F) -> Vec<ArenaFrame>
where
    F: Fn([f32; 3], [f32; 3]) -> bool,
{
    let monotonic_now = Instant::now();
    let poses: BTreeMap<u64, ClientSnapshot> = room
        .members
        .values()
        .filter(|member| {
            member.entered
                && !member.dismantled
                && member.participation == Participation::Combat
                && crate::arena::combat::bomb_plane_flight::alive(
                    room,
                    member.player.id.get() as u64,
                )
        })
        .map(|member| (member.player.id.get() as u64, member.snapshot))
        .chain(room.bots.guids().into_iter().filter_map(|guid| {
            room.bots
                .actor(guid)
                .filter(|actor| {
                    actor.is_alive() && crate::arena::combat::bomb_plane_flight::alive(room, guid)
                })
                .map(|actor| (guid, actor.snapshot()))
        }))
        .collect();
    let candidates: Vec<InstrumentTarget> = poses
        .iter()
        .map(|(&guid, pose)| InstrumentTarget {
            guid,
            pos: pose.pos,
        })
        .collect();
    let teams = room.combat_teams.clone();
    let mut frames = Vec::new();
    let mut index = 0;
    while index < room.detectors.len() {
        let detector = &mut room.detectors[index];
        let anchor_alive = detector.update_anchor(&poses);
        let owner_pos = poses.get(&detector.owner).map(|pose| pose.pos);
        let expired = detector.expired_at(now, monotonic_now);
        let tick = detector.tick_with_expiration(
            expired || !anchor_alive,
            owner_pos,
            &candidates,
            &teams,
            &visible,
        );
        for target in tick.entered {
            frames.push(ArenaFrame {
                to: Some(detector.owner),
                body: arena_messages::encode_detector_find_target(
                    target,
                    detector.owner,
                    detector.guid,
                    detector.weapon_type,
                    detector.skin_type,
                    true,
                ),
            });
        }
        for target in tick.left {
            frames.push(ArenaFrame {
                to: Some(detector.owner),
                body: arena_messages::encode_clear_detector_spot(
                    target,
                    detector.owner,
                    detector.guid,
                ),
            });
        }
        if expired || !anchor_alive || owner_pos.is_none() {
            room.detectors.remove(index);
        } else {
            index += 1;
        }
    }
    frames
}

/// Clear one owner's detectors, or all detectors when the room ends.
pub(crate) fn clear_detectors(room: &mut ArenaRoom, owner: Option<u64>) -> Vec<ArenaFrame> {
    let mut frames = Vec::new();
    room.detectors.retain(|detector| {
        if owner.is_some_and(|owner| owner != detector.owner) {
            return true;
        }
        for &target in &detector.spotted {
            frames.push(ArenaFrame {
                to: Some(detector.owner),
                body: arena_messages::encode_clear_detector_spot(
                    target,
                    detector.owner,
                    detector.guid,
                ),
            });
        }
        false
    });
    frames
}

/// Rebuild an owner's active spots only after the target entities are present.
pub(crate) fn detector_entry_frames(room: &ArenaRoom, owner: u64, now: f64) -> Vec<Vec<u8>> {
    let monotonic_now = Instant::now();
    room.detectors
        .iter()
        .filter(|detector| detector.owner == owner && !detector.expired_at(now, monotonic_now))
        .flat_map(|detector| {
            detector.spotted.iter().map(move |target| {
                arena_messages::encode_detector_find_target(
                    *target,
                    detector.owner,
                    detector.guid,
                    detector.weapon_type,
                    detector.skin_type,
                    false,
                )
            })
        })
        .collect()
}

/// `block_hash` of one plan block, packed exactly like `block_skin_type`.
pub fn block_grid_hash(plan: &BlueprintData, block_guid: u64) -> Option<u32> {
    let block = plan.plan.iter().find(|block| block.id == block_guid)?;
    let [x, y, z] = match block.position.as_slice() {
        [x, y, z, ..] => [*x, *y, *z],
        _ => return None,
    };
    Some(crate::arena::combat::grid_position_key([x, y, z]))
}

/// Resolve the block's stored lobby-item setting into (sound id, sound type).
/// A block without a setting does not initiate sound in the original client.
pub fn trumpet_sound(plan: &BlueprintData, block_guid: u64) -> Option<(u32, u32)> {
    let hash = block_grid_hash(plan, block_guid)?;
    let setting = plan.trumpet_plans
        .iter()
        .find(|entry| entry.block_hash == hash)?
        .trumpet_sound_id;
    match trumpet_sounds::resolve(setting) {
        Some(sound) => Some(sound),
        None => {
            eprintln!("unknown trumpet setting id: {setting}");
            None
        }
    }
}

/// Decode the `target_pos` field of `s_perform_skill extra_kwargs`.
///
/// The client serialises `math3d.vector` with `share_func.MathEncoder`:
/// `{"custom_json_type":"vector","value":[x,y,z]}`. A plain three-item array or
/// an `{x,y,z}` object carry the same vector and are accepted.
pub fn target_pos_from_extra(value: &serde_json::Value) -> Option<[f32; 3]> {
    fn triple(items: &[serde_json::Value]) -> Option<[f32; 3]> {
        if items.len() < 3 {
            return None;
        }
        let mut out = [0.0f32; 3];
        for (slot, item) in out.iter_mut().zip(items.iter()) {
            *slot = item.as_f64()? as f32;
        }
        out.iter().all(|value| value.is_finite()).then_some(out)
    }
    if let Some(items) = value.as_array() {
        return triple(items);
    }
    let object = value.as_object()?;
    if let Some(items) = object.get("value").and_then(serde_json::Value::as_array) {
        return triple(items);
    }
    let x = object.get("x")?.as_f64()? as f32;
    let y = object.get("y")?.as_f64()? as f32;
    let z = object.get("z")?.as_f64()? as f32;
    [x, y, z]
        .iter()
        .all(|value| value.is_finite())
        .then_some([x, y, z])
}


