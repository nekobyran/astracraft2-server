//! Active aircraft pose and skill finishing in a live match.

use std::time::Instant;

use super::{
    ClearFrame, GameSession, IdentityCore, IdentityError, identity_magnet, placed_state_frame,
    response, unix_millis,
};
use crate::arena::combat::bomb_plane_flight::{BombPlaneFlight, FlightIssue};
use crate::arena::combat::{EquipmentControl, block_message, bomb_plane, bomb_plane_action};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_infinite::{ArenaPhase, DamageSource};

fn live_plane(room: &ArenaRoom, ticket: MemberId, block: u64, now: Instant) -> bool {
    let Some(member) = room.members.get(&ticket) else {
        return false;
    };
    let owner = member.player.id.get() as u64;
    member.entered
        && !member.dismantled
        && member.participation == Participation::Combat
        && member
            .health
            .values()
            .any(|cell| cell.block_guid == block && cell.hp > 0)
        && room.combat_alive.get(&owner) != Some(&false)
        && !room.emp_silence.is_silenced(owner, block, now)
        && !room.infinite.as_ref().is_some_and(|rules| {
            rules.phase() == ArenaPhase::Ended
                || rules.competitor(owner).is_some_and(|entry| !entry.alive)
        })
}

impl IdentityCore {
    pub(super) fn game_bomb_plane_pose(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let Some((block, pose)) = bomb_plane::decode_pose(payload) else {
            return Ok(Vec::new());
        };
        if !self.held_weapons_allowed(room_id) {
            return Ok(Vec::new());
        }
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        let Some(member) = room
            .members
            .get(&game.ticket)
            .filter(|member| member.entered)
        else {
            return Ok(Vec::new());
        };
        let Some(equipped) = member
            .plan
            .plan
            .iter()
            .find(|equipped| equipped.id == block)
        else {
            return Ok(Vec::new());
        };
        let Some(weapon) = self.config.combat.weapon(
            crate::blueprints::garage_mode(member.plan.id),
            equipped,
            EquipmentControl::Player,
        ) else {
            return Ok(Vec::new());
        };
        if weapon.config.skill_type.as_deref() != Some("skill_bomb_plane") {
            return Ok(Vec::new());
        }
        let now = Instant::now();
        if bomb_plane::manages(equipped.block_type, weapon.weapon_type_id)
            && (!live_plane(room, game.ticket, block, now)
                || !room.bomb_planes.save_pose(game.ticket, block, pose, now))
        {
            return Ok(Vec::new());
        }
        let targets: Vec<_> = room
            .members
            .iter()
            .filter_map(|(ticket, member)| {
                (*ticket != game.ticket && member.entered).then_some(*ticket)
            })
            .collect();
        let frame = response(370, payload.to_vec())?;
        for ticket in targets {
            self.deliver_frames(ticket, vec![frame.clone()])?;
        }
        Ok(Vec::new())
    }

    pub(super) fn tick_room_bomb_planes(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get(room_id) else {
                continue;
            };
            let tickets: Vec<_> = room.bomb_planes.keys().collect();
            let allowed = self.held_weapons_allowed(room_id);
            for ticket in tickets {
                let present = self
                    .game_sessions
                    .get(&ticket)
                    .and_then(Option::as_ref)
                    .is_some_and(|game| {
                        game.arena == Some(room_id)
                            && !game.leaving_arena
                            && game.disconnected_at.is_none()
                    });
                let Some(room) = self.rooms.get_mut(room_id) else {
                    break;
                };
                let Some(cast) = room.bomb_planes.get(ticket) else {
                    continue;
                };
                if !present
                    || !allowed
                    || now >= cast.ends_at
                    || !live_plane(room, ticket, cast.block, now)
                {
                    room.bomb_planes.clear(ticket);
                    if present {
                        self.deliver(ticket, vec![block_message(352, cast.block)])?;
                    }
                    self.broadcast_room(room_id, block_message(367, cast.block), Some(ticket))?;
                    continue;
                }
                if !room.bomb_planes.take_due(ticket, now) {
                    continue;
                }
                let member = &room.members[&ticket];
                let owner = member.player.id.get() as u64;
                let Some(shots) = bomb_plane_action::prepare(
                    &self.config.combat,
                    member,
                    cast.block,
                    cast.pose.map(|pose| pose.position),
                ) else {
                    // The plane can be active before the first native 3040.
                    continue;
                };
                let mut launched = Vec::with_capacity(2);
                for shot in shots {
                    if (shot.muzzle_speed, shot.max_distance) != (500.0, 500.0) {
                        eprintln!(
                            "terminal salute has unsupported kinematics for weapon {} barrel {}",
                            shot.weapon_type, shot.barrel_index
                        );
                        continue;
                    }
                    if let Some(flight) = BombPlaneFlight::new(
                        owner,
                        shot.weapon_type,
                        cast.block,
                        shot.muzzle,
                        shot.direction,
                        now,
                    ) {
                        room.bomb_planes.flights.push(flight);
                        launched.push(shot.frame);
                    }
                }
                for frame in launched {
                    self.broadcast_room(room_id, frame, None)?;
                }
            }
            if allowed {
                self.tick_bomb_plane_flights(room_id, now)?;
            } else if let Some(room) = self.rooms.get_mut(room_id) {
                room.bomb_planes.flights.clear();
            }
        }
        Ok(())
    }

    fn tick_bomb_plane_flights(
        &mut self,
        room_id: crate::arena::RoomId,
        now: Instant,
    ) -> Result<(), IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        if room.bomb_planes.flights.is_empty() {
            return Ok(());
        }
        if room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == ArenaPhase::Ended)
        {
            room.bomb_planes.flights.clear();
            return Ok(());
        }
        identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
        let geometry = room
            .geometry
            .clone()
            .unwrap_or_else(|| self.arena_geometry.clone());
        let pending = std::mem::take(&mut room.bomb_planes.flights);
        for mut flight in pending {
            let Some(room) = self.rooms.get_mut(room_id) else {
                break;
            };
            let tick = flight.tick(
                room,
                &self.config.combat,
                &geometry,
                self.skill_placements.get(&room_id),
                now,
            );
            if let Some(issue) = tick
                .issue
                .filter(|issue| *issue != FlightIssue::OutsideScene)
            {
                eprintln!(
                    "terminal salute flight issue {issue:?} for slot {} at {:?}",
                    flight.source_block, tick.position
                );
            }
            if !tick.finished {
                room.bomb_planes.flights.push(flight);
            }
            if let Some(hit) = tick.hit {
                let tick = self.room_hit_tick(
                    room_id,
                    hit.outcome,
                    DamageSource::shot_by(hit.attacker, hit.weapon_type),
                    unix_millis()? as f64 / 1000.0,
                )?;
                self.apply_arena_tick(room_id, None, tick)?;
            }
            if let Some(building) = tick.building
                && let Some(hit) = self
                    .skill_placements
                    .get_mut(&room_id)
                    .and_then(|placed| placed.hit(building.guid, building.damage))
            {
                let frame = if hit.after_hp <= 0.0 {
                    if let Some(room) = self.rooms.get_mut(room_id) {
                        room.remove_party_block_guid(building.guid);
                    }
                    Some(hit.item.destroy_frame())
                } else {
                    placed_state_frame(&hit)
                };
                if let Some(frame) = frame {
                    self.broadcast_room(room_id, frame, None)?;
                }
            }
        }
        Ok(())
    }
}
