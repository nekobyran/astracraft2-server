//! Room-owned flight endpoints for quantum and 3111010 / 3111012 shock bombs.
//!
//! The static rows provide speed 150, no custom gravity and a 1.78-second
//! lifetime. Using the skill's distance 100 as scene units is a private-server
//! choice. The projectile sweeps only the distance flown in this tick, using
//! the same finite room queries as bomb-plane flight. Unknown builder shapes
//! remain unmodeled. This module emits no network frames, HP changes or force.
//! The shock bomb uses its own 500-unit range and emitter lifetimes. Treating
//! the static range field as scene units is a private-server choice.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use parry3d_f64::math::Vector;
use parry3d_f64::query::Ray;

use super::bomb_plane_flight::{
    Contact, alive, consider, hostile, known_step, tank_contact_normal, tank_contacts,
};
use crate::arena::{ArenaRoom, Participation};
use crate::arena_geometry::{ArenaGeometry, RaySample};
use crate::arena_skills::{PlacedKind, PlacedSkills};

const SPEED: f64 = 150.0;
const RANGE: f32 = 100.0;
const LIFETIME: Duration = Duration::from_millis(1780);
const SHOCK_RANGE: f32 = 500.0;
const SHOCK_3111012_LIFETIME: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuantumIssue {
    OutsideScene,
    NonMonotonicTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuantumEndKind {
    Scene,
    Vehicle {
        guid: u64,
        block_hash: u32,
        hostile: bool,
    },
    Building {
        guid: u64,
        owner: u64,
        hostile: bool,
    },
    OrdinaryShield {
        guid: u64,
        block_hash: u32,
        hostile: bool,
    },
    UltimateShield {
        guid: u64,
        block_hash: u32,
        hostile: bool,
    },
    Range,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QuantumEnd {
    pub position: [f32; 3],
    pub kind: QuantumEndKind,
    pub normal: Option<[f32; 3]>,
    pub area_action: Option<&'static str>,
    pub overlap_action: Option<&'static str>,
}

pub(crate) struct QuantumTick {
    pub position: [f32; 3],
    pub finished: bool,
    pub end: Option<QuantumEnd>,
    pub issue: Option<QuantumIssue>,
}

pub(crate) struct QuantumFlight {
    pub owner: u64,
    pub weapon_type: u32,
    pub source_block: u64,
    pub projectile_guid: u64,
    position: [f32; 3],
    direction: [f32; 3],
    travelled: f32,
    range: f32,
    is_shock: bool,
    last_tick: Instant,
    expires_at: Instant,
    finished: bool,
}

fn standard_actions(weapon_type: u32) -> (&'static str, &'static str) {
    match weapon_type {
        1204050 => ("effect_area_1204050", "overlap_1204050"),
        1204051 => ("effect_area_1204051", "overlap_1204051"),
        // The 2013012/2013013 garage rows reuse emit_2013010.
        _ => ("effect_area_2013010", "overlap_2013010"),
    }
}

fn member_shield(room: &ArenaRoom, ticket: crate::arena::MemberId, hash: u32) -> u8 {
    let Some(member) = room.members.get(&ticket) else {
        return 0;
    };
    let Some(block) = member.health.get(&hash) else {
        return 0;
    };
    if super::is_ult_shield_block(block.block_type) {
        return if member.skills.get(&block.block_guid).is_some_and(|state| {
            let sync = state.shield_sync();
            state.is_ultimate_shield()
                && sync.enabled
                && sync.status.is_some_and(|value| value > 0.0)
        }) {
            2
        } else {
            0
        };
    }
    if !super::is_shield_block(block.block_type) {
        return 0;
    }
    let active = member.shields.get(hash).map_or_else(
        || {
            crate::combat_shield::ordinary_shield_capacity(block.block_type).is_some()
                && member
                    .skills
                    .get(&block.block_guid)
                    .is_none_or(|state| state.shield_sync().enabled)
        },
        |pool| pool.enabled && pool.remaining > 0.0,
    );
    u8::from(active)
}

fn bot_shield(room: &ArenaRoom, guid: u64, hash: u32) -> u8 {
    let Some(block) = room.bots.health(guid).and_then(|health| health.get(&hash)) else {
        return 0;
    };
    // The robot runtime owns ordinary shield pools. Its initial pool is seeded
    // lazily at full capacity; it has no ultimate-shield energy ledger.
    if super::is_shield_block(block.block_type)
        && room
            .bots
            .ordinary_shield_active(guid, hash)
            .unwrap_or_else(|| {
                crate::combat_shield::ordinary_shield_capacity(block.block_type).is_some()
            })
    {
        1
    } else {
        0
    }
}

impl QuantumFlight {
    /// The caller already admitted the real source block and emitter session.
    pub(crate) fn new(
        owner: u64,
        weapon_type: u32,
        source_block: u64,
        projectile_guid: u64,
        origin: [f32; 3],
        direction: [f32; 3],
        born: Instant,
    ) -> Option<Self> {
        if !matches!(weapon_type, 1204050 | 1204051 | 2013010 | 2013012 | 2013013) {
            return None;
        }
        Self::create(
            owner,
            weapon_type,
            source_block,
            projectile_guid,
            origin,
            direction,
            born,
        )
    }

    /// Create a shock bomb without attaching the quantum family's actions.
    pub(crate) fn new_shock(
        owner: u64,
        weapon_type: u32,
        source_block: u64,
        projectile_guid: u64,
        origin: [f32; 3],
        direction: [f32; 3],
        born: Instant,
    ) -> Option<Self> {
        if !matches!(weapon_type, 3111010 | 3111012) {
            return None;
        }
        Self::create(
            owner,
            weapon_type,
            source_block,
            projectile_guid,
            origin,
            direction,
            born,
        )
    }

    fn create(
        owner: u64,
        weapon_type: u32,
        source_block: u64,
        projectile_guid: u64,
        origin: [f32; 3],
        direction: [f32; 3],
        born: Instant,
    ) -> Option<Self> {
        let (range, lifetime, is_shock) = match weapon_type {
            1204050 | 1204051 | 2013010 | 2013012 | 2013013 => (RANGE, LIFETIME, false),
            3111010 => (SHOCK_RANGE, LIFETIME, true),
            3111012 => (SHOCK_RANGE, SHOCK_3111012_LIFETIME, true),
            _ => return None,
        };
        if owner == 0
            || source_block == 0
            || projectile_guid == 0
            || !origin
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
            projectile_guid,
            position: origin,
            direction: direction.map(|axis| (f64::from(axis) / length) as f32),
            travelled: 0.0,
            range,
            is_shock,
            last_tick: born,
            expires_at: born.checked_add(lifetime)?,
            finished: false,
        })
    }

    fn result(&self, end: Option<QuantumEnd>, issue: Option<QuantumIssue>) -> QuantumTick {
        QuantumTick {
            position: self.position,
            finished: self.finished,
            end,
            issue,
        }
    }

    fn finish(&mut self, kind: QuantumEndKind, normal: Option<[f32; 3]>) -> QuantumTick {
        self.finished = true;
        let (area_action, overlap_action) = if self.is_shock {
            (None, None)
        } else {
            match kind {
                QuantumEndKind::OrdinaryShield { .. } => (Some("effect_area_2013010"), None),
                QuantumEndKind::UltimateShield { .. } => (None, None),
                _ => {
                    let (area, overlap) = standard_actions(self.weapon_type);
                    (Some(area), Some(overlap))
                }
            }
        };
        let end = QuantumEnd {
            position: self.position,
            kind,
            normal,
            area_action,
            overlap_action,
        };
        self.result(Some(end), None)
    }

    /// Advance the admitted projectile without mutating any room state.
    pub(crate) fn tick(
        &mut self,
        room: &ArenaRoom,
        geometry: &ArenaGeometry,
        placements: Option<&PlacedSkills>,
        now: Instant,
    ) -> QuantumTick {
        if self.finished {
            return self.result(None, None);
        }
        let Some(elapsed) = now.checked_duration_since(self.last_tick) else {
            return self.result(None, Some(QuantumIssue::NonMonotonicTime));
        };
        let remaining_life = self.expires_at.saturating_duration_since(self.last_tick);
        let allowed_time = elapsed.min(remaining_life);
        let remaining_range = (self.range - self.travelled).max(0.0);
        let requested = (allowed_time.as_secs_f64() * SPEED).min(f64::from(remaining_range)) as f32;
        if requested <= 0.0 {
            if now >= self.expires_at {
                return self.finish(QuantumEndKind::Expired, None);
            }
            return self.result(None, None);
        }
        let Some((step, exits)) = known_step(
            geometry.known_bounds(),
            self.position,
            self.direction,
            requested,
        ) else {
            self.finished = true;
            return self.result(None, Some(QuantumIssue::OutsideScene));
        };
        if step <= 0.0 {
            self.finished = true;
            return self.result(None, Some(QuantumIssue::OutsideScene));
        }
        let mut best = None;
        let (scene_sample, scene_normal) = if self.is_shock {
            geometry.raycast_with_normal(self.position, self.direction, step)
        } else {
            (geometry.raycast(self.position, self.direction, step), None)
        };
        match scene_sample {
            RaySample::Hit { distance, .. } => consider(&mut best, distance, Contact::Scene),
            RaySample::Clear => {}
            RaySample::OutsideDomain => {
                self.finished = true;
                return self.result(None, Some(QuantumIssue::OutsideScene));
            }
        }
        let [x, y, z] = self.position.map(f64::from);
        let [dx, dy, dz] = self.direction.map(f64::from);
        let ray = Ray::new(Vector::new(x, y, z), Vector::new(dx, dy, dz));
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
        if let Some((_, contact)) = best {
            let normal = if self.is_shock {
                match contact {
                    Contact::Scene => scene_normal,
                    Contact::Member { ticket, hash, .. } => room
                        .members
                        .get(&ticket)
                        .and_then(|member| tank_contact_normal(member.snapshot, hash, &ray, step)),
                    Contact::Bot { guid, hash, .. } => room
                        .bots
                        .actor(guid)
                        .and_then(|actor| tank_contact_normal(actor.snapshot(), hash, &ray, step)),
                    Contact::Building { .. } => None,
                }
            } else {
                None
            };
            let kind = match contact {
                Contact::Scene => QuantumEndKind::Scene,
                Contact::Member {
                    ticket, guid, hash, ..
                } => {
                    let protected = room.members.get(&ticket).is_none_or(|member| {
                        member.protected_until.is_some_and(|until| now < until)
                    });
                    let permitted = !protected && hostile(room, self.owner, guid, false, now);
                    match member_shield(room, ticket, hash) {
                        1 => QuantumEndKind::OrdinaryShield {
                            guid,
                            block_hash: hash,
                            hostile: permitted,
                        },
                        2 => QuantumEndKind::UltimateShield {
                            guid,
                            block_hash: hash,
                            hostile: permitted,
                        },
                        _ => QuantumEndKind::Vehicle {
                            guid,
                            block_hash: hash,
                            hostile: permitted,
                        },
                    }
                }
                Contact::Bot { guid, hash, .. } => {
                    let permitted =
                        !room.bots.is_protected(guid) && hostile(room, self.owner, guid, true, now);
                    if bot_shield(room, guid, hash) == 1 {
                        QuantumEndKind::OrdinaryShield {
                            guid,
                            block_hash: hash,
                            hostile: permitted,
                        }
                    } else {
                        QuantumEndKind::Vehicle {
                            guid,
                            block_hash: hash,
                            hostile: permitted,
                        }
                    }
                }
                Contact::Building { guid, owner, .. } => {
                    let owner_live =
                        room.members.values().any(|member| {
                            member.player.id.get() as u64 == owner
                                && member.entered
                                && !member.dismantled
                                && member.participation == Participation::Combat
                                && alive(room, owner)
                        }) || room.bots.actor(owner).is_some_and(|actor| actor.is_alive());
                    let permitted = owner_live
                        && hostile(
                            room,
                            self.owner,
                            owner,
                            room.bots.actor(owner).is_some(),
                            now,
                        );
                    QuantumEndKind::Building {
                        guid,
                        owner,
                        hostile: permitted,
                    }
                }
            };
            return self.finish(kind, normal);
        }
        if exits {
            self.finished = true;
            return self.result(None, Some(QuantumIssue::OutsideScene));
        }
        if self.travelled >= self.range {
            return self.finish(QuantumEndKind::Range, None);
        }
        if now >= self.expires_at {
            return self.finish(QuantumEndKind::Expired, None);
        }
        self.result(None, None)
    }
}


