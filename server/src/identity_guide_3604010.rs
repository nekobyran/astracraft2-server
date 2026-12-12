//! Room admission, flight and shield settlement for 3604010.
//!
//! The original lock-to-emitter scheduling and projectile speed are not
//! established. This private server uses the existing admitted 3041, a
//! 350-unit/s speed and the domain's fixed-step steering. Its swept centre
//! line does not reproduce the configured long cuboid. Known builder boxes
//! and slopes block that line; unknown builder shapes are not guessed.
//! Scene and vehicle intersections reuse the installed Parry-backed room
//! geometry and the project's existing munition adapter. The Parry ray API
//! is documented at <https://github.com/dimforge/parry/blob/master/crates/parry3d/examples/solid_ray_cast3d.rs>.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parry3d_f64::math::{Pose, Vector};
use parry3d_f64::query::Ray;
use parry3d_f64::shape::Shape;

use super::{IdentityCore, IdentityError, identity_gravity_gun, identity_magnet, unix_millis};
use crate::arena::combat::{
    CombatCatalog, CombatRequest, EquipmentControl, skill_emitter::SkillEmitter,
};
use crate::arena::volley::munition_tanks;
use crate::arena::{ArenaRoom, MemberId, Participation, RoomId};
use crate::arena_geometry::ArenaGeometry;
use crate::arena_guide_3604010::{
    self as guide, GuideContactKind, GuideEnd, GuideError, GuideFlight,
};
use crate::arena_infinite::{ArenaPhase, DamageSource};
use crate::arena_messages::{self, EmitterDestroyReason};
use crate::arena_skills::{PlacedKind, PlacedSkills};
use crate::munitions::{Bounds, MunitionOrigin, SceneSweep, SweepHit, SweepTarget, Vec3};
use crate::munitions_scene::{MunitionScene, TankColliders, TriangleScene};

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    block_type == guide::WEAPON_TYPE && weapon_type == guide::WEAPON_TYPE
}

#[derive(Debug)]
pub(crate) enum GuideLaunchError {
    WrongWeapon,
    InvalidOwner,
    InvalidBarrel,
    InvalidTargetList,
    OfflineTarget,
    SceneUnavailable,
    Domain(GuideError),
}

pub(crate) struct GuideProjectile {
    emitter: SkillEmitter,
    flight: GuideFlight,
    target: u64,
    last_tick: Instant,
    origin: Vec3,
    create_frame: Vec<u8>,
}

/// Add after the entering client has received the source vehicle.
pub(crate) fn entry_frames(room: &ArenaRoom) -> Vec<Vec<u8>> {
    room.guide_projectiles
        .iter()
        .flat_map(|projectile| {
            [
                projectile.create_frame.clone(),
                arena_messages::physics_full(projectile.emitter.guid, &projectile.emitter.pose),
            ]
        })
        .collect()
}

pub(super) struct RoomScene {
    scene: MunitionScene,
    builders: Vec<(Pose, &'static dyn Shape)>,
}

impl RoomScene {
    pub(super) fn new(
        room: &ArenaRoom,
        mesh: Arc<TriangleScene>,
        tanks: Arc<Vec<TankColliders>>,
        placements: Option<&PlacedSkills>,
        owner: u64,
    ) -> Self {
        let mut scene = MunitionScene::from_shared(mesh);
        scene.set_shared_tanks(tanks);
        scene.ignore_player(Some(owner));
        let mut blocks = BTreeMap::new();
        if let Some(party) = &room.party_build {
            for block in party.iter() {
                blocks.insert(block.guid, (block.block_type, block.coord, block.rotation));
            }
        }
        if let Some(placements) = placements {
            for item in placements.iter() {
                if let PlacedKind::BuildBlock { block_type } = item.kind {
                    blocks.insert(item.guid, (block_type, item.pos, item.rot));
                }
            }
        }
        let builders = blocks
            .into_values()
            .filter_map(|(kind, coord, rotation)| {
                crate::arena_builder_visibility::builder_shape(
                    room.map_scene_id(),
                    kind,
                    coord,
                    rotation,
                )
            })
            .collect();
        Self { scene, builders }
    }
}

impl SceneSweep for RoomScene {
    fn bounds(&self) -> Option<Bounds> {
        self.scene.bounds()
    }

    fn sweep(&self, from: Vec3, to: Vec3) -> Option<SweepHit> {
        let mut best = self.scene.sweep(from, to);
        let delta: Vec3 = std::array::from_fn(|axis| to[axis] - from[axis]);
        let distance = delta.iter().map(|v| v * v).sum::<f32>().sqrt();
        if !distance.is_finite() || distance <= f32::EPSILON {
            return best;
        }
        let direction = delta.map(|v| v / distance);
        let ray = Ray::new(
            Vector::new(f64::from(from[0]), f64::from(from[1]), f64::from(from[2])),
            Vector::new(
                f64::from(direction[0]),
                f64::from(direction[1]),
                f64::from(direction[2]),
            ),
        );
        for (pose, shape) in &self.builders {
            let Some(hit) = shape.cast_ray_and_get_normal(pose, &ray, f64::from(distance), true)
            else {
                continue;
            };
            let at = hit.time_of_impact as f32;
            if !at.is_finite() || at < 0.0 || best.as_ref().is_some_and(|old| old.distance <= at) {
                continue;
            }
            best = Some(SweepHit {
                distance: at,
                point: std::array::from_fn(|axis| from[axis] + direction[axis] * at),
                normal: [
                    hit.normal.x as f32,
                    hit.normal.y as f32,
                    hit.normal.z as f32,
                ],
                target: None,
            });
        }
        best
    }
}

/// Prepare without consuming ammunition or entering the room's live list.
/// The caller sends these frames and stores the projectile only if the same
/// normal Game3041 receives its Game1047 success.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare<F>(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    request: &CombatRequest,
    fallback_geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    now: Instant,
    online: F,
) -> Result<(GuideProjectile, [Vec<u8>; 2]), GuideLaunchError>
where
    F: Fn(MemberId) -> bool,
{
    let CombatRequest::Skill {
        tank_guid,
        block_guid,
        extra_kwargs,
    } = request
    else {
        return Err(GuideLaunchError::WrongWeapon);
    };
    let target = extra_kwargs
        .get("target_list")
        .and_then(serde_json::Value::as_array)
        .filter(|list| list.len() == 1)
        .and_then(|list| list[0].as_u64())
        .filter(|guid| *guid != 0)
        .ok_or(GuideLaunchError::InvalidTargetList)?;
    let selected = extra_kwargs
        .get("select_barrel")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value < 3)
        .ok_or(GuideLaunchError::InvalidBarrel)?;
    if let Some((&target_ticket, _)) = room
        .members
        .iter()
        .find(|(_, member)| member.player.id.get() as u64 == target)
        && !online(target_ticket)
    {
        return Err(GuideLaunchError::OfflineTarget);
    }
    let (emitter, frames) = {
        let member = room
            .members
            .get(&ticket)
            .ok_or(GuideLaunchError::InvalidOwner)?;
        let owner = member.player.id.get() as u64;
        if !online(ticket)
            || *tank_guid != owner
            || !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || !crate::arena::combat::bomb_plane_flight::alive(room, owner)
        {
            return Err(GuideLaunchError::InvalidOwner);
        }
        let block = member
            .plan
            .plan
            .iter()
            .find(|block| block.id == *block_guid)
            .ok_or(GuideLaunchError::WrongWeapon)?;
        let weapon = catalog
            .weapon(
                crate::blueprints::garage_mode(member.plan.id),
                block,
                EquipmentControl::Player,
            )
            .filter(|weapon| {
                manages(block.block_type, weapon.weapon_type_id)
                    && weapon.config.component() == Some("skill_guide_missile")
            })
            .ok_or(GuideLaunchError::WrongWeapon)?;
        if !member
            .health
            .values()
            .any(|health| health.block_guid == block.id && health.hp > 0)
        {
            return Err(GuideLaunchError::InvalidOwner);
        }
        let barrel = member
            .barrels
            .get(block_guid)
            .ok_or(GuideLaunchError::InvalidBarrel)?;
        if usize::try_from(barrel.selected).ok() != Some(selected)
            || barrel.positions.len() != 3
            || barrel.directions.len() != 3
        {
            return Err(GuideLaunchError::InvalidBarrel);
        }
        SkillEmitter::prepare_with_speed(
            catalog,
            member,
            block,
            &weapon,
            request,
            guide::PRIVATE_SPEED,
        )
        .ok_or(GuideLaunchError::InvalidBarrel)?
    };
    let geometry = room.geometry.as_deref().unwrap_or(fallback_geometry);
    let mesh = room
        .munitions
        .ensure_mesh(geometry)
        .ok_or(GuideLaunchError::SceneUnavailable)?;
    let scene = RoomScene::new(
        room,
        mesh,
        Arc::new(munition_tanks(room)),
        placements,
        emitter.owner,
    );
    let origin = MunitionOrigin {
        owner: emitter.owner,
        team: u32::from(room.combat_teams.get(&emitter.owner).copied().unwrap_or(0)),
        weapon: u64::from(guide::WEAPON_TYPE),
        block: emitter.block,
    };
    let flight = GuideFlight::new(
        room,
        origin,
        emitter.pose.pos,
        emitter.direction,
        &[target],
        now,
        &scene,
    )
    .map_err(GuideLaunchError::Domain)?;
    let create_frame = frames[0].clone();
    Ok((
        GuideProjectile {
            origin: emitter.pose.pos,
            emitter,
            flight,
            target,
            last_tick: now,
            create_frame,
        },
        frames,
    ))
}

pub(super) fn shield_kind(room: &ArenaRoom, target: SweepTarget) -> GuideContactKind {
    let Ok(hash) = u32::try_from(target.block) else {
        return GuideContactKind::WorldOrHull;
    };
    if let Some(member) = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == target.player)
    {
        let Some(block) = member.health.get(&hash) else {
            return GuideContactKind::WorldOrHull;
        };
        if crate::arena::combat::is_ult_shield_block(block.block_type) {
            return if member.skills.get(&block.block_guid).is_some_and(|state| {
                let sync = state.shield_sync();
                state.is_ultimate_shield()
                    && sync.enabled
                    && sync.status.is_some_and(|value| value > 0.0)
            }) {
                GuideContactKind::UltimateShield
            } else {
                GuideContactKind::WorldOrHull
            };
        }
        if crate::arena::combat::is_shield_block(block.block_type)
            && member.shields.get(hash).map_or_else(
                || {
                    crate::combat_shield::ordinary_shield_capacity(block.block_type).is_some()
                        && member
                            .skills
                            .get(&block.block_guid)
                            .is_none_or(|state| state.shield_sync().enabled)
                },
                |pool| pool.enabled && pool.remaining > 0.0,
            )
        {
            return GuideContactKind::OrdinaryShield;
        }
    } else if let Some(block) = room
        .bots
        .health(target.player)
        .and_then(|health| health.get(&hash))
    {
        if crate::arena::combat::is_shield_block(block.block_type)
            && !crate::arena::combat::is_ult_shield_block(block.block_type)
            && room
                .bots
                .ordinary_shield_active(target.player, hash)
                .unwrap_or_else(|| {
                    crate::combat_shield::ordinary_shield_capacity(block.block_type).is_some()
                })
        {
            return GuideContactKind::OrdinaryShield;
        }
    }
    GuideContactKind::WorldOrHull
}

impl IdentityCore {
    /// Run once per room clock. The emitter's 110 poses and 510 deletion are
    /// produced by the actual authoritative flight, never by client reports.
    pub(super) fn tick_room_guide_3604010(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            if room.guide_projectiles.is_empty() {
                continue;
            }
            if allowed {
                identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
            }
            let mut pending: VecDeque<_> = std::mem::take(&mut room.guide_projectiles).into();
            while let Some(projectile) = pending.pop_front() {
                if let Err(error) = self.tick_guide_3604010_one(room_id, projectile, now) {
                    if let Some(room) = self.rooms.get_mut(room_id) {
                        room.guide_projectiles.extend(pending);
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn tick_guide_3604010_one(
        &mut self,
        room_id: RoomId,
        mut projectile: GuideProjectile,
        now: Instant,
    ) -> Result<(), IdentityError> {
        let allowed = self.held_weapons_allowed(room_id);
        let sessions = &self.game_sessions;
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        let (owner_present, target_online) = {
            let online = |guid: u64| {
                room.members
                    .iter()
                    .find(|(_, member)| member.player.id.get() as u64 == guid)
                    .is_some_and(|(ticket, member)| {
                        member.entered
                            && !member.dismantled
                            && member.participation == Participation::Combat
                            && identity_gravity_gun::session_can_control(
                                sessions.get(ticket).and_then(Option::as_ref),
                                room_id,
                            )
                    })
            };
            (
                online(projectile.emitter.owner)
                    && crate::arena::combat::bomb_plane_flight::alive(
                        room,
                        projectile.emitter.owner,
                    ),
                room.bots.actor(projectile.target).is_some() || online(projectile.target),
            )
        };
        if !target_online {
            projectile.flight.lose_target();
        }
        let running = allowed
            && owner_present
            && room.accepting_entrants
            && !room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
        let guid = projectile.emitter.guid;
        let mut terminal = None;
        let mut hit = None;
        let mut body = None;
        let mut keep = false;
        if running {
            let Some(elapsed) = now.checked_duration_since(projectile.last_tick) else {
                eprintln!("guide flight {guid} has non-monotonic room time");
                room.guide_projectiles.push(projectile);
                return Ok(());
            };
            let geometry = room
                .geometry
                .clone()
                .unwrap_or_else(|| self.arena_geometry.clone());
            if let Some(mesh) = room.munitions.ensure_mesh(&geometry) {
                let scene = RoomScene::new(
                    room,
                    mesh,
                    Arc::new(munition_tanks(room)),
                    self.skill_placements.get(&room_id),
                    projectile.emitter.owner,
                );
                let tick = projectile.flight.advance(elapsed, now, room, &scene);
                projectile.last_tick = now;
                projectile.emitter.pose.frame_cnt =
                    projectile.emitter.pose.frame_cnt.wrapping_add(1);
                projectile.emitter.pose.pos = tick.position;
                let velocity_length = tick.velocity.iter().map(|v| v * v).sum::<f32>().sqrt();
                if velocity_length.is_finite() && velocity_length > f32::EPSILON {
                    let direction = tick.velocity.map(|v| v / velocity_length);
                    projectile.emitter.pose.rotation =
                        crate::arena::volley::player_emitter_rotation(direction);
                }
                projectile.emitter.pose.velocity = tick.velocity;
                body = Some(arena_messages::physics_full(guid, &projectile.emitter.pose));
                match tick.end {
                    None => keep = true,
                    Some(GuideEnd::Contact {
                        target,
                        flight_time,
                        ..
                    }) => {
                        if let Some(target) = target {
                            let target_online = room.bots.actor(target.player).is_some()
                                || room
                                    .members
                                    .iter()
                                    .find(|(_, member)| {
                                        member.player.id.get() as u64 == target.player
                                    })
                                    .is_some_and(|(ticket, member)| {
                                        member.entered
                                            && !member.dismantled
                                            && member.participation == Participation::Combat
                                            && identity_gravity_gun::session_can_control(
                                                sessions.get(ticket).and_then(Option::as_ref),
                                                room_id,
                                            )
                                    });
                            hit = settle_guide_shield(
                                room,
                                &self.config.combat,
                                &projectile,
                                target,
                                flight_time,
                                now,
                                target_online,
                            );
                        }
                        terminal = Some(EmitterDestroyReason::Hit);
                    }
                    Some(_) => terminal = Some(EmitterDestroyReason::Removed),
                }
            } else {
                eprintln!("guide flight {guid} ended because the room mesh is unavailable");
                projectile.flight.cancel();
                terminal = Some(EmitterDestroyReason::Removed);
            }
        } else {
            projectile.flight.cancel();
            terminal = Some(EmitterDestroyReason::Removed);
        }
        if keep {
            room.guide_projectiles.push(projectile);
        }
        let mut error = None;
        if let Some(body) = body {
            error = self.broadcast_room(room_id, body, None).err();
        }
        if let Some((outcome, attacker)) = hit {
            let result = unix_millis()
                .and_then(|millis| {
                    self.room_hit_tick(
                        room_id,
                        outcome,
                        DamageSource::shot_by(attacker, guide::WEAPON_TYPE),
                        millis as f64 / 1000.0,
                    )
                })
                .and_then(|tick| self.apply_arena_tick(room_id, None, tick).map(|_| ()));
            if let Err(issue) = result {
                if error.is_none() {
                    error = Some(issue);
                } else {
                    eprintln!("guide hit settlement failed: {issue}");
                }
            }
        }
        if let Some(reason) = terminal {
            if let Err(issue) = self.broadcast_room(
                room_id,
                arena_messages::delete_emitter(guid, guide::WEAPON_TYPE, reason),
                None,
            ) {
                if error.is_none() {
                    error = Some(issue);
                } else {
                    eprintln!("guide emitter deletion failed: {issue}");
                }
            }
        }
        error.map_or(Ok(()), Err)
    }
}

fn settle_guide_shield(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    projectile: &GuideProjectile,
    target: SweepTarget,
    flight_time: Duration,
    now: Instant,
    online: bool,
) -> Option<(crate::arena::HitOutcome, u64)> {
    let attacker = projectile.emitter.owner;
    let hash = u32::try_from(target.block).ok()?;
    let member = room
        .members
        .iter()
        .find(|(_, member)| member.player.id.get() as u64 == target.player)
        .map(|(&ticket, _)| ticket);
    let robot = member.is_none();
    if !online
        || !crate::arena::combat::bomb_plane_flight::hostile(
            room,
            attacker,
            target.player,
            robot,
            now,
        )
        || room.bots.is_protected(target.player)
        || member.is_some_and(|ticket| {
            room.members[&ticket]
                .protected_until
                .is_some_and(|until| now < until)
        })
        || shield_kind(room, target) != GuideContactKind::OrdinaryShield
    {
        return None;
    }
    let action = guide::contact_actions(GuideContactKind::OrdinaryShield, flight_time)
        .iter()
        .find(|action| action.starts_with("attr_subshield_"))?;
    let Some(damage) = catalog.shield_damage_for_action(action.as_bytes()) else {
        eprintln!("guide shield action {action} has no recovered pool damage");
        return None;
    };
    let outcome = match member {
        Some(ticket) => room.resolve_member_shield_hit(
            ticket,
            hash,
            damage,
            action.as_bytes(),
            attacker,
            projectile.origin,
            catalog,
        ),
        None => room.resolve_bot_shield_hit(
            attacker,
            target.player,
            hash,
            damage,
            action.as_bytes(),
            catalog,
        ),
    }?;
    Some((outcome, attacker))
}
