//! Server-side contact checks for native client-reported missile movement.
//!
//! Game3031 supplies world positions, not server-simulated velocity. The first
//! sample establishes a starting point; only a subsequent pair of positions
//! can prove that the reported segment crossed the current scene or a tank.
//! This deliberately does not assume the Game3030 socket coordinate shares
//! the same basis, nor infer a collision merely from Game3032.

use std::collections::BTreeMap;

use crate::arena::combat::CombatCatalog;
use crate::arena::volley::{self, BlastHit, MissileBlast};
use crate::arena::{ArenaRoom, HitOutcome};
use crate::arena_geometry::ArenaGeometry;
use crate::munitions::{Bounds, SceneSweep, SweepHit, Vec3};
use crate::munitions_scene::{MunitionScene, TankColliders};

/// Numerical separation from the triangle just hit. This is not a missile or
/// explosion size; it lets the visibility ray start on the incident side.
const SURFACE_RAY_EPSILON: f32 = 0.01;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuidedError {
    InvalidPosition,
    OutsideDomain,
    SceneUnavailable,
    AlreadyBound,
    UnknownMissile,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum GuidedMotion {
    Flying(Vec3),
    /// The first blocking surface or eligible vehicle on a reported segment.
    Collision(SweepHit),
    /// This track already reached the locked collision; do not settle again.
    Stopped(SweepHit),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum GuidedEnd {
    /// A scene or vehicle contact observed on two adjacent position samples.
    Collision(SweepHit),
    /// A client ended the missile with no server-observed segment collision.
    ClientReported(Vec3),
}

#[derive(Clone, Copy, Debug)]
struct GuidedTrack {
    last_position: Vec3,
    collision: Option<SweepHit>,
}

/// Limit an out-of-domain report to the known part of its segment. A contact
/// inside that part remains observable; an empty clipped sweep is not proof
/// that the unknown continuation is clear.
fn known_segment_end(from: Vec3, to: Vec3, bounds: Bounds) -> Result<(Vec3, bool), GuidedError> {
    if !bounds.contains(from) {
        return Err(GuidedError::OutsideDomain);
    }
    if bounds.contains(to) {
        return Ok((to, false));
    }
    let mut fraction = 1.0_f64;
    for axis in 0..3 {
        let start = f64::from(from[axis]);
        let delta = f64::from(to[axis]) - start;
        if to[axis] < bounds.min[axis] {
            fraction = fraction.min((f64::from(bounds.min[axis]) - start) / delta);
        } else if to[axis] > bounds.max[axis] {
            fraction = fraction.min((f64::from(bounds.max[axis]) - start) / delta);
        }
    }
    if fraction <= 0.0 || !fraction.is_finite() {
        return Err(GuidedError::OutsideDomain);
    }
    let end = std::array::from_fn(|axis| {
        let start = f64::from(from[axis]);
        let value = start + (f64::from(to[axis]) - start) * fraction;
        value.clamp(f64::from(bounds.min[axis]), f64::from(bounds.max[axis])) as f32
    });
    Ok((end, true))
}

/// Per-room tracks; only bind the first Game3031 after VolleyLedger accepted
/// the owner and missile ID. Remove tracks on collision, 3032 or owner exit.
#[derive(Default)]
pub(crate) struct GuidedMissileTracker {
    tracks: BTreeMap<(u64, u64), GuidedTrack>,
}

impl GuidedMissileTracker {
    /// Record the first world-space position without inventing an earlier leg.
    pub(crate) fn bind(
        &mut self,
        owner: u64,
        bullet: u64,
        position: Vec3,
    ) -> Result<(), GuidedError> {
        if !position.iter().all(|value| value.is_finite()) {
            return Err(GuidedError::InvalidPosition);
        }
        let key = (owner, bullet);
        if self.tracks.contains_key(&key) {
            return Err(GuidedError::AlreadyBound);
        }
        self.tracks.insert(
            key,
            GuidedTrack {
                last_position: position,
                collision: None,
            },
        );
        Ok(())
    }

    /// Resolve the next actual client-reported segment against the same room
    /// triangle cache and live block boxes already used by room munitions.
    pub(crate) fn advance(
        &mut self,
        owner: u64,
        bullet: u64,
        position: Vec3,
        room: &mut ArenaRoom,
        geometry: &ArenaGeometry,
    ) -> Result<GuidedMotion, GuidedError> {
        let track = self
            .tracks
            .get(&(owner, bullet))
            .ok_or(GuidedError::UnknownMissile)?;
        if let Some(hit) = track.collision {
            return Ok(GuidedMotion::Stopped(hit));
        }
        if !position.iter().all(|value| value.is_finite()) {
            return Err(GuidedError::InvalidPosition);
        }
        let mesh = room
            .munitions
            .ensure_mesh(geometry)
            .ok_or(GuidedError::SceneUnavailable)?;
        let mut tanks = volley::munition_tanks(room);
        filter_collision_tanks(&mut tanks, owner, &room.combat_teams);
        let mut scene = MunitionScene::from_shared(mesh);
        scene.set_tanks(tanks);
        scene.ignore_player(Some(owner));
        self.advance_in_scene(owner, bullet, position, &scene)
    }

    fn advance_in_scene(
        &mut self,
        owner: u64,
        bullet: u64,
        position: Vec3,
        scene: &impl SceneSweep,
    ) -> Result<GuidedMotion, GuidedError> {
        let track = self
            .tracks
            .get_mut(&(owner, bullet))
            .ok_or(GuidedError::UnknownMissile)?;
        if let Some(hit) = track.collision {
            return Ok(GuidedMotion::Stopped(hit));
        }
        if !position.iter().all(|value| value.is_finite()) {
            return Err(GuidedError::InvalidPosition);
        }
        let bounds = scene.bounds().ok_or(GuidedError::SceneUnavailable)?;
        let (end, truncated) = known_segment_end(track.last_position, position, bounds)?;
        if end == track.last_position {
            return if truncated {
                Err(GuidedError::OutsideDomain)
            } else {
                Ok(GuidedMotion::Flying(position))
            };
        }
        if let Some(hit) = scene.sweep(track.last_position, end) {
            track.collision = Some(hit);
            track.last_position = hit.point;
            return Ok(GuidedMotion::Collision(hit));
        }
        if truncated {
            return Err(GuidedError::OutsideDomain);
        }
        track.last_position = position;
        Ok(GuidedMotion::Flying(position))
    }

    /// Consume a track exactly once. A report without observed collision is
    /// returned separately and is not a proven impact or damage event.
    pub(crate) fn finish(&mut self, owner: u64, bullet: u64) -> Option<GuidedEnd> {
        let track = self.tracks.remove(&(owner, bullet))?;
        Some(match track.collision {
            Some(hit) => GuidedEnd::Collision(hit),
            None => GuidedEnd::ClientReported(track.last_position),
        })
    }

    pub(crate) fn remove_owner(&mut self, owner: u64) {
        self.tracks
            .retain(|(track_owner, _), _| *track_owner != owner);
    }

    pub(crate) fn contains(&self, owner: u64, bullet: u64) -> bool {
        self.tracks.contains_key(&(owner, bullet))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }
}

/// Match existing free-for-all and known-team damage rules: the shooter and a
/// known teammate cannot hide a later enemy along the swept segment.
fn filter_collision_tanks(tanks: &mut Vec<TankColliders>, owner: u64, teams: &BTreeMap<u64, u8>) {
    let owner_team = teams.get(&owner);
    tanks.retain(|tank| {
        tank.player != owner
            && !owner_team
                .zip(teams.get(&tank.player))
                .is_some_and(|(a, b)| a == b)
    });
}

fn target_block_center(room: &ArenaRoom, target: u64, block_hash: u32) -> Option<Vec3> {
    let snapshot = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == target)
        .map(|member| member.snapshot)
        .or_else(|| room.bots.actor(target).map(|actor| actor.snapshot()))?;
    Some(volley::block_world_position(snapshot, block_hash))
}

fn visible_from_impact(geometry: &ArenaGeometry, impact: SweepHit, target: Vec3) -> bool {
    // A world triangle's normal points toward the incoming side. Begin a
    // numerical epsilon on that side so a target behind the wall remains
    // occluded and the hit face does not block all targets on the near side.
    let start = if impact.target.is_none() {
        std::array::from_fn(|axis| impact.point[axis] + impact.normal[axis] * SURFACE_RAY_EPSILON)
    } else {
        impact.point
    };
    if start == target {
        return true;
    }
    geometry.line_of_sight(start, target) == Some(true)
}

/// Apply the existing private missile damage and 40-unit blast policy, but
/// select at most one *visible* live block per eligible target. The policy is
/// not presented as a recovered original missile damage or blast radius.
pub(crate) fn resolve_guided_blast(
    room: &mut ArenaRoom,
    blast: &MissileBlast,
    impact: SweepHit,
    geometry: &ArenaGeometry,
    catalog: &CombatCatalog,
    break_core: bool,
) -> Vec<HitOutcome> {
    let direct = impact.target.and_then(|target| {
        u32::try_from(target.block)
            .ok()
            .map(|block| (target.player, block))
    });
    let mut visible = BTreeMap::<u64, BlastHit>::new();
    for candidate in volley::grenade_targets(
        room,
        blast.owner,
        impact.point,
        volley::MISSILE_BLAST_RADIUS,
        None,
    ) {
        let Some(center) = target_block_center(room, candidate.target, candidate.block_hash) else {
            continue;
        };
        if !visible_from_impact(geometry, impact, center) {
            continue;
        }
        let is_direct = direct == Some((candidate.target, candidate.block_hash));
        visible
            .entry(candidate.target)
            .and_modify(|selected| {
                let selected_direct = direct == Some((selected.target, selected.block_hash));
                if (is_direct && !selected_direct)
                    || (is_direct == selected_direct && candidate.distance < selected.distance)
                {
                    *selected = candidate;
                }
            })
            .or_insert(candidate);
    }
    volley::resolve_missile_hits(
        room,
        blast,
        impact.point,
        visible.into_values(),
        catalog,
        break_core,
    )
}


