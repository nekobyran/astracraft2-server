//! Autonomous fire for player-deployed projection tanks.
//!
//! Native player auto guns report their own contacts in Game3049.  The
//! `weapon_big_auto_gun` on a projection is excluded from that local firing
//! loop, so this path uses the room's existing tank/triangle sweep and hit
//! settlement.  Game373 addresses the projection for visual playback, while
//! damage and match credit belong to the player who placed it.

#[path = "identity_lobby_play.rs"]
mod lobby_play;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use super::{IdentityCore, IdentityError, modes, unix_millis};
use crate::arena::combat::{self, EquipmentControl};
use crate::arena::{ArenaRoom, Participation, RoomId};
use crate::arena_skills::{PlacedItem, PlacedKind};
use crate::munitions::SceneSweep;
use crate::munitions_scene::MunitionScene;
use crate::trial_messages::BlueprintBlock;

/// `info_skill_const.BIG_AUTO_GUN_SHOOT_INTERVAL`, in seconds.
const SHOT_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct ProjectionSchedule {
    last_shot: BTreeMap<(RoomId, u64), Instant>,
    lobby_play: lobby_play::LobbyPlaySchedule,
}

impl ProjectionSchedule {
    pub(crate) fn discard_room(&mut self, room_id: RoomId) {
        self.last_shot.retain(|key, _| key.0 != room_id);
    }

    fn retain(&mut self, live: &BTreeSet<(RoomId, u64)>) {
        self.last_shot.retain(|key, _| live.contains(key));
    }

    fn ready(&self, room: RoomId, guid: u64, now: Instant) -> bool {
        self.last_shot
            .get(&(room, guid))
            .is_none_or(|last| now.duration_since(*last) >= SHOT_INTERVAL)
    }

    fn fired(&mut self, room: RoomId, guid: u64, now: Instant) {
        self.last_shot.insert((room, guid), now);
    }
}

/// The native targeting policy is not present in the saved official trace.
/// Select the nearest visible eligible block through the shared room sweep;
/// neither distance nor a client claim is itself a collision.
fn contact(
    room: &mut ArenaRoom,
    mode: Option<&modes::ModeMatch>,
    geometry: &crate::arena_geometry::ArenaGeometry,
    placed: &PlacedItem,
    range: f32,
) -> Option<(u64, u32)> {
    let team = |guid| {
        mode.and_then(|entry| entry.participant_team(guid))
            .or_else(|| room.combat_teams.get(&guid).copied())
    };
    let permitted = |guid: u64| {
        let duel = (placed.owner.min(guid), placed.owner.max(guid));
        guid != placed.owner
            && mode
                .and_then(|entry| entry.participant_alive(guid))
                .unwrap_or(true)
            && room.combat_alive.get(&guid) != Some(&false)
            && room
                .infinite
                .as_ref()
                .and_then(|rules| rules.competitor(guid))
                .is_none_or(|entry| entry.alive)
            && !team(placed.owner)
                .zip(team(guid))
                .is_some_and(|(a, b)| a == b)
            && (!room.is_creative() || room.creative_duels.contains(&duel))
    };
    let mut tanks = crate::arena::volley::munition_tanks(room);
    tanks.retain(|tank| {
        tank.player == placed.owner
            || !team(placed.owner)
                .zip(team(tank.player))
                .is_some_and(|(a, b)| a == b)
    });
    let mut candidates = Vec::new();
    for tank in &tanks {
        if !permitted(tank.player) {
            continue;
        }
        for block in &tank.blocks {
            let distance2: f32 = (0..3)
                .map(|axis| (block.center[axis] - placed.pos[axis]).powi(2))
                .sum();
            if distance2.is_finite() && distance2 > 0.0 && distance2 <= range * range {
                candidates.push((distance2, tank.player, block.center));
            }
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    if candidates.is_empty() {
        return None;
    }

    let mesh = room.munitions.ensure_mesh(geometry)?;
    let mut scene = MunitionScene::from_shared(mesh);
    scene.set_tanks(tanks);
    scene.ignore_player(Some(placed.owner));
    let bounds = scene.bounds()?;
    if !bounds.contains(placed.pos) {
        return None;
    }
    for (_, aimed_tank, point) in candidates {
        if !bounds.contains(point) {
            continue;
        }
        let Some(hit) = scene.sweep(placed.pos, point) else {
            continue;
        };
        let Some(target) = hit.target else {
            continue;
        };
        if target.player == aimed_tank {
            return Some((target.player, u32::try_from(target.block).ok()?));
        }
    }
    None
}

impl IdentityCore {
    pub(super) fn tick_projection_combat(&mut self, now: Instant) -> Result<(), IdentityError> {
        let projections: Vec<_> = self
            .skill_placements
            .iter()
            .flat_map(|(room, placed)| {
                placed.iter().filter_map(move |item| {
                    matches!(item.kind, PlacedKind::Projection { .. })
                        .then(|| (*room, item.clone()))
                })
            })
            .collect();
        let live = projections
            .iter()
            .map(|(room, placed)| (*room, placed.guid))
            .collect();
        self.projection_schedule.retain(&live);

        for (room_id, placed) in projections {
            if !self.projection_schedule.ready(room_id, placed.guid, now)
                || self
                    .mode_matches
                    .get(&room_id)
                    .is_some_and(|mode| mode.is_preparing_capture() || mode.is_ended())
                || self
                    .skill_placements
                    .get(&room_id)
                    .and_then(|items| items.get(placed.guid))
                    .is_none()
            {
                continue;
            }
            let PlacedKind::Projection { tank_type } = placed.kind else {
                continue;
            };
            let Some(plan) = crate::world::recovered_tank_blueprint(tank_type) else {
                continue;
            };
            let (weapon_type, is_shield, outcome, target, block_hash, recipients) = {
                let Some(room) = self.rooms.get_mut(room_id) else {
                    continue;
                };
                if room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
                {
                    continue;
                }
                let Some(owner) = room.members.values().find(|member| {
                    member.player.id.get() as u64 == placed.owner
                        && member.entered
                        && member.participation == Participation::Combat
                        && !member.dismantled
                }) else {
                    continue;
                };
                let mode = self.mode_matches.get(&room_id);
                if mode.and_then(|mode| mode.participant_alive(placed.owner)) == Some(false)
                    || room.combat_alive.get(&placed.owner) == Some(&false)
                    || room
                        .infinite
                        .as_ref()
                        .and_then(|rules| rules.competitor(placed.owner))
                        .is_some_and(|entry| !entry.alive)
                {
                    continue;
                }
                let garage = crate::blueprints::garage_mode(owner.plan.id);
                let weapon = plan.plan.iter().find_map(|static_block| {
                    let block = BlueprintBlock {
                        id: 0,
                        block_type: static_block.block_type,
                        rotation: static_block.rotation,
                        position: static_block.position.clone(),
                    };
                    let weapon = self.config.combat.weapon(
                        garage,
                        &block,
                        EquipmentControl::AutonomousRobot,
                    )?;
                    (weapon.config.weapon_component.as_deref() == Some("weapon_big_auto_gun"))
                        .then_some(weapon)
                });
                let Some(weapon) = weapon else {
                    continue;
                };
                let Some(range) = weapon.config.max_distance.filter(|value| *value > 0.0) else {
                    continue;
                };
                let Some(damage) =
                    combat::reported_shot_damage(weapon.weapon_type_id, weapon.config.damage)
                else {
                    continue;
                };
                let action = self
                    .config
                    .combat
                    .damage_action_id(weapon.weapon_type_id)
                    .map(str::as_bytes)
                    .map(Vec::from);
                let Some(action) = action else {
                    continue;
                };
                let scene_geometry = room.geometry.clone();
                let geometry = scene_geometry.as_deref().unwrap_or(&self.arena_geometry);
                let Some((target, block_hash)) = contact(
                    room,
                    mode,
                    geometry,
                    &placed,
                    range * crate::arena::volley::BLOCK_SIZE,
                ) else {
                    continue;
                };
                let rules_running = room.infinite.as_ref().is_some_and(|rules| {
                    rules.phase() == crate::arena_infinite::ArenaPhase::Running
                });
                let ticket = room.members.iter().find_map(|(ticket, member)| {
                    (member.player.id.get() as u64 == target).then_some(*ticket)
                });
                let outcome = match ticket {
                    Some(ticket) => room.resolve_member_hit(
                        ticket,
                        block_hash,
                        damage,
                        &action,
                        placed.owner,
                        placed.pos,
                        !rules_running,
                        &self.config.combat,
                    ),
                    None => room.resolve_bot_hit_from(
                        placed.owner,
                        target,
                        block_hash,
                        damage,
                        &action,
                        !rules_running,
                        &self.config.combat,
                    ),
                };
                let Some(outcome) = outcome else {
                    continue;
                };
                let recipients = room
                    .members
                    .iter()
                    .filter_map(|(ticket, member)| {
                        (member.entered && member.participation == Participation::Combat)
                            .then_some(*ticket)
                    })
                    .collect::<Vec<_>>();
                (
                    weapon.weapon_type_id,
                    outcome.shield.is_some(),
                    outcome,
                    target,
                    block_hash,
                    recipients,
                )
            };
            self.projection_schedule.fired(room_id, placed.guid, now);
            let performance = crate::arena_messages::auto_gun_performance(
                placed.guid,
                target,
                u64::from(block_hash),
                is_shield,
            );
            for ticket in recipients {
                self.deliver(ticket, vec![performance.clone()])?;
            }
            let tick = self.room_hit_tick(
                room_id,
                outcome,
                crate::arena_infinite::DamageSource::shot_by(placed.owner, weapon_type),
                unix_millis()? as f64 / 1000.0,
            )?;
            self.apply_arena_tick(room_id, None, tick)?;
        }
        self.tick_lobby_play(now)?;
        Ok(())
    }
}
