//! Server-side finite flight for an admitted 1204070/2013030 emission.
//!
//! Speed 500 is from the static emitter. The 5000-unit maximum is a private
//! compatibility rule derived from a 500-cell candidate, not a measured
//! native trajectory. Each room tick sweeps only the distance actually flown.
//! The source branch uses a line, not the radius from the trigger branch.
//! Vehicle cells use the existing server's 10-unit block proxy. Scene and
//! builder shapes reuse the installed Parry library (Apache-2.0),
//! <https://github.com/dimforge/parry/blob/master/crates/parry3d/examples/solid_ray_cast3d.rs>.
//! Unknown builder shapes are skipped because their geometry is not recovered.

use std::collections::BTreeMap;
use std::time::Instant;

use parry3d_f64::math::{Pose, Rotation, Vector};
use parry3d_f64::query::{Ray, RayCast};
use parry3d_f64::shape::Cuboid;

use super::{CombatCatalog, CombatHit, hitscan};
use crate::arena::volley::{BLOCK_SIZE, block_world_position};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_geometry::{ArenaGeometry, KnownBounds, RaySample};
use crate::arena_infinite::ArenaPhase;
use crate::arena_skills::{PlacedKind, PlacedSkills};
use crate::client_gameplay::ClientSnapshot;

const SPEED: f64 = 500.0;
const MAX_DISTANCE: f32 = 5000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlightIssue {
    OutsideScene,
    MissingDamage,
    NonMonotonicTime,
}

pub(crate) struct BuildingHit {
    pub guid: u64,
    pub damage: u16,
}

pub(crate) struct FlightTick {
    pub position: [f32; 3],
    pub finished: bool,
    pub hit: Option<CombatHit>,
    pub building: Option<BuildingHit>,
    pub issue: Option<FlightIssue>,
}

pub(crate) struct BombPlaneFlight {
    pub owner: u64,
    pub weapon_type: u32,
    pub source_block: u64,
    origin: [f32; 3],
    position: [f32; 3],
    direction: [f32; 3],
    travelled: f32,
    last_tick: Instant,
    finished: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Contact {
    Scene,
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

impl Contact {
    fn priority(self) -> u8 {
        match self {
            Self::Scene => 0,
            Self::Building { .. } => 1,
            Self::Member { shield: true, .. } | Self::Bot { shield: true, .. } => 2,
            _ => 3,
        }
    }
}

pub(crate) fn alive(room: &ArenaRoom, guid: u64) -> bool {
    room.combat_alive.get(&guid) != Some(&false)
        && room
            .infinite
            .as_ref()
            .and_then(|rules| rules.competitor(guid))
            .is_none_or(|entry| entry.alive)
}

pub(crate) fn hostile(
    room: &ArenaRoom,
    owner: u64,
    target: u64,
    robot: bool,
    now: Instant,
) -> bool {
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

fn cell_pose(snapshot: ClientSnapshot, hash: u32) -> Option<Pose> {
    if !snapshot
        .pos
        .iter()
        .chain(snapshot.rotation.iter())
        .all(|v| v.is_finite())
    {
        return None;
    }
    let center = block_world_position(snapshot, hash);
    if !center.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [x, y, z, w] = snapshot.rotation.map(f64::from);
    let length = (x * x + y * y + z * z + w * w).sqrt();
    let rotation = if length <= f64::from(f32::EPSILON) {
        Rotation::IDENTITY
    } else {
        Rotation::from_xyzw(x / length, y / length, z / length, w / length)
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

pub(crate) fn consider(best: &mut Option<(f32, Contact)>, distance: f32, contact: Contact) {
    if !distance.is_finite() || distance < 0.0 {
        return;
    }
    if best.is_none_or(|(old_distance, old)| {
        distance < old_distance || (distance == old_distance && contact.priority() < old.priority())
    }) {
        *best = Some((distance, contact));
    }
}

pub(crate) fn tank_contacts(
    best: &mut Option<(f32, Contact)>,
    ray: &Ray,
    max_distance: f32,
    snapshot: ClientSnapshot,
    health: &BTreeMap<u32, super::BlockHealth>,
    target: impl Fn(u32, bool) -> Contact,
) {
    let half = f64::from(BLOCK_SIZE) * 0.5;
    let cube = Cuboid::new(Vector::new(half, half, half));
    for (&hash, block) in health {
        if block.hp == 0 {
            continue;
        }
        let Some(pose) = cell_pose(snapshot, hash) else {
            continue;
        };
        let Some(distance) = cube.cast_ray(&pose, ray, f64::from(max_distance), true) else {
            continue;
        };
        let shield = super::is_shield_block(block.block_type)
            || super::is_ult_shield_block(block.block_type);
        consider(best, distance as f32, target(hash, shield));
    }
}

pub(crate) fn tank_contact_normal(
    snapshot: ClientSnapshot,
    hash: u32,
    ray: &Ray,
    max_distance: f32,
) -> Option<[f32; 3]> {
    let half = f64::from(BLOCK_SIZE) * 0.5;
    let cube = Cuboid::new(Vector::new(half, half, half));
    let pose = cell_pose(snapshot, hash)?;
    let hit = cube.cast_ray_and_get_normal(&pose, ray, f64::from(max_distance), true)?;
    if hit.time_of_impact <= 0.0 {
        return None;
    }
    crate::arena_geometry::checked_ray_normal([hit.normal.x as f32, hit.normal.y as f32, hit.normal.z as f32])
}

/// Return the known part of the requested segment. A later part outside the
/// exported domain is never treated as clear geometry.
pub(crate) fn known_step(
    bounds: KnownBounds,
    origin: [f32; 3],
    dir: [f32; 3],
    requested: f32,
) -> Option<(f32, bool)> {
    if !(0..3).all(|i| bounds.min[i] <= origin[i] && origin[i] <= bounds.max[i]) {
        return None;
    }
    let mut allowed = requested;
    let mut exits = false;
    for i in 0..3 {
        let distance = if dir[i] > 0.0 {
            (bounds.max[i] - origin[i]) / dir[i]
        } else if dir[i] < 0.0 {
            (bounds.min[i] - origin[i]) / dir[i]
        } else {
            continue;
        };
        if distance < allowed {
            allowed = distance.max(0.0);
            exits = true;
        }
    }
    Some((allowed, exits))
}

impl BombPlaneFlight {
    /// The owner, equipment and emission session have already been admitted.
    pub(crate) fn new(
        owner: u64,
        weapon_type: u32,
        source_block: u64,
        muzzle: [f32; 3],
        direction: [f32; 3],
        born: Instant,
    ) -> Option<Self> {
        if owner == 0
            || source_block == 0
            || !matches!(weapon_type, 1204070 | 2013030)
            || !muzzle
                .iter()
                .chain(direction.iter())
                .all(|value| value.is_finite())
        {
            return None;
        }
        let length = direction
            .iter()
            .map(|axis| f64::from(*axis).powi(2))
            .sum::<f64>()
            .sqrt();
        if !length.is_finite() || length <= f64::EPSILON {
            return None;
        }
        Some(Self {
            owner,
            weapon_type,
            source_block,
            origin: muzzle,
            position: muzzle,
            direction: direction.map(|axis| (f64::from(axis) / length) as f32),
            travelled: 0.0,
            last_tick: born,
            finished: false,
        })
    }

    fn output(&self, issue: Option<FlightIssue>) -> FlightTick {
        FlightTick {
            position: self.position,
            finished: self.finished,
            hit: None,
            building: None,
            issue,
        }
    }

    /// Advance from the previous instant and settle the first actual contact.
    pub(crate) fn tick(
        &mut self,
        room: &mut ArenaRoom,
        catalog: &CombatCatalog,
        geometry: &ArenaGeometry,
        placements: Option<&PlacedSkills>,
        now: Instant,
    ) -> FlightTick {
        if self.finished {
            return self.output(None);
        }
        let Some(elapsed) = now.checked_duration_since(self.last_tick) else {
            return self.output(Some(FlightIssue::NonMonotonicTime));
        };
        let remaining = (MAX_DISTANCE - self.travelled).max(0.0);
        let requested = (elapsed.as_secs_f64() * SPEED).min(f64::from(remaining)) as f32;
        if requested <= 0.0 {
            return self.output(None);
        }
        let Some((step, exits)) = known_step(
            geometry.known_bounds(),
            self.position,
            self.direction,
            requested,
        ) else {
            self.finished = true;
            return self.output(Some(FlightIssue::OutsideScene));
        };
        if step <= 0.0 {
            self.finished = true;
            return self.output(Some(FlightIssue::OutsideScene));
        }
        let mut best = None;
        match geometry.raycast(self.position, self.direction, step) {
            RaySample::Hit { distance, .. } => consider(&mut best, distance, Contact::Scene),
            RaySample::Clear => {}
            RaySample::OutsideDomain => {
                self.finished = true;
                return self.output(Some(FlightIssue::OutsideScene));
            }
        }
        let [x, y, z] = self.position.map(f64::from);
        let [dx, dy, dz] = self.direction.map(f64::from);
        let ray = Ray::new(Vector::new(x, y, z), Vector::new(dx, dy, dz));
        // Every live body is a physical stop. Only a hostile, unprotected
        // target can take damage after the first contact has been chosen.
        for (&ticket, member) in &room.members {
            let guid = member.player.id.get() as u64;
            if guid == self.owner
                || !member.entered
                || member.dismantled
                || member.participation != Participation::Combat
                || !alive(room, guid)
            {
                continue;
            }
            tank_contacts(
                &mut best,
                &ray,
                step,
                member.snapshot,
                &member.health,
                |hash, shield| Contact::Member {
                    ticket,
                    guid,
                    hash,
                    shield,
                },
            );
        }
        for guid in room.bots.guids() {
            let (Some(actor), Some(health)) = (room.bots.actor(guid), room.bots.health(guid))
            else {
                continue;
            };
            if guid == self.owner || !actor.is_alive() || !alive(room, guid) {
                continue;
            }
            tank_contacts(
                &mut best,
                &ray,
                step,
                actor.snapshot(),
                health,
                |hash, shield| Contact::Bot { guid, hash, shield },
            );
        }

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
                continue;
            };
            if let Some(distance) = shape.cast_ray(&pose, &ray, f64::from(step), true) {
                consider(
                    &mut best,
                    distance as f32,
                    Contact::Building {
                        guid,
                        owner,
                        damageable,
                    },
                );
            }
        }

        let distance = best.map_or(step, |(distance, _)| distance);
        self.position =
            std::array::from_fn(|axis| self.position[axis] + self.direction[axis] * distance);
        self.travelled += distance;
        self.last_tick = now;
        let Some((_, target)) = best else {
            if exits {
                self.finished = true;
                return self.output(Some(FlightIssue::OutsideScene));
            }
            self.finished = self.travelled >= MAX_DISTANCE;
            return self.output(None);
        };
        self.finished = true;
        let mut output = self.output(None);
        let Some(damage) = catalog.weapon_damage(self.weapon_type) else {
            output.issue = Some(FlightIssue::MissingDamage);
            return output;
        };
        let action = format!("damage_{}", self.weapon_type);
        let break_core = !room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == ArenaPhase::Running);
        match target {
            Contact::Scene => {}
            Contact::Member {
                ticket, guid, hash, ..
            } => {
                let protected = room
                    .members
                    .get(&ticket)
                    .is_none_or(|member| member.protected_until.is_some_and(|until| now < until));
                if !protected && hostile(room, self.owner, guid, false, now) {
                    if let Some(outcome) = room.resolve_member_hit(
                        ticket,
                        hash,
                        damage.damage_vs_module,
                        action.as_bytes(),
                        self.owner,
                        self.origin,
                        break_core,
                        catalog,
                    ) {
                        room.reveal_after_damage_at(guid, now);
                        output.hit = Some(CombatHit {
                            outcome,
                            attacker: self.owner,
                            weapon_type: self.weapon_type,
                        });
                    }
                }
            }
            Contact::Bot { guid, hash, .. } => {
                if !room.bots.is_protected(guid) && hostile(room, self.owner, guid, true, now) {
                    if let Some(outcome) = room.resolve_bot_hit_from(
                        self.owner,
                        guid,
                        hash,
                        damage.damage_vs_module,
                        action.as_bytes(),
                        break_core,
                        catalog,
                    ) {
                        room.reveal_after_damage_at(guid, now);
                        output.hit = Some(CombatHit {
                            outcome,
                            attacker: self.owner,
                            weapon_type: self.weapon_type,
                        });
                    }
                }
            }
            Contact::Building {
                guid,
                owner,
                damageable,
            } => {
                let owner_live = room.members.values().any(|member| {
                    member.player.id.get() as u64 == owner
                        && member.entered
                        && !member.dismantled
                        && member.participation == Participation::Combat
                        && alive(room, owner)
                }) || room.bots.actor(owner).is_some_and(|actor| actor.is_alive());
                if damageable
                    && owner_live
                    && hostile(
                        room,
                        self.owner,
                        owner,
                        room.bots.actor(owner).is_some(),
                        now,
                    )
                {
                    if let Some(damage) = damage.damage_vs_building {
                        output.building = Some(BuildingHit { guid, damage });
                    }
                }
            }
        }
        output
    }
}


