//! Room delivery for thrown and armed mines.

use std::sync::Arc;
use std::time::Instant;

use super::{IdentityCore, IdentityError, identity_magnet, unix_millis};
use crate::arena::combat::mines;
use crate::arena::volley::munition_tanks;
use crate::arena_infinite::{ArenaFrame, ArenaPhase, DamageSource};
use crate::arena_messages::{self, EmitterDestroyReason};
use crate::arena_mine_lifecycle::{MineLanding, MineTick};
use crate::arena_mine_placement::MinePlacementEnd;
use crate::munitions_scene::MunitionScene;

impl IdentityCore {
    pub(super) fn tick_room_mines(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            if room.minelayers.flight.is_empty() && room.minelayers.landed.is_empty() {
                continue;
            }
            let running = allowed
                && room.accepting_entrants
                && !room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
            let mut state = std::mem::take(&mut room.minelayers);
            let mut frames = Vec::new();
            let mut hits = Vec::new();
            let mut forces = Vec::new();
            let mut add = |body| frames.push(ArenaFrame { to: None, body });
            let tick = if running {
                identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
                let tanks = Arc::new(munition_tanks(room));
                if !state.flight.is_empty() {
                    let geometry = room
                        .geometry
                        .clone()
                        .unwrap_or_else(|| self.arena_geometry.clone());
                    let mesh = room.munitions.ensure_mesh(&geometry);
                    if let Some(mesh) = mesh {
                        let mut scene = MunitionScene::from_shared(mesh);
                        scene.set_shared_tanks(Arc::clone(&tanks));
                        for mut mine in std::mem::take(&mut state.flight) {
                            let emitter = &mut mine.emitter;
                            scene.ignore_player(Some(emitter.owner));
                            let flight = mine
                                .placement
                                .advance(now.saturating_duration_since(mine.last_tick), &scene);
                            mine.last_tick = now;
                            emitter.pose.pos = flight.position;
                            emitter.pose.velocity = flight.velocity;
                            emitter.pose.frame_cnt = emitter.pose.frame_cnt.wrapping_add(1);
                            if let Some(MinePlacementEnd::Landed { position, .. }) = flight.end {
                                let landing = MineLanding {
                                    scene_id: room.scene_id(),
                                    projectile_guid: emitter.guid,
                                    indicator_guid: crate::world::next_entity_guid(),
                                    weapon_type: emitter.weapon_type,
                                    owner: emitter.owner,
                                    position,
                                    landed_at: now,
                                };
                                match state.landed.land(landing) {
                                    Ok(()) => {
                                        emitter.pose.grounded = 1;
                                        emitter.pose.in_contact = 1;
                                        add(arena_messages::physics_full(
                                            emitter.guid,
                                            &emitter.pose,
                                        ));
                                        continue;
                                    }
                                    Err(error) => eprintln!(
                                        "mine {} could not be placed in room {room_id}: {error:?}",
                                        emitter.guid
                                    ),
                                }
                            }
                            if flight.finished {
                                add(arena_messages::delete_emitter(
                                    emitter.guid,
                                    emitter.weapon_type,
                                    EmitterDestroyReason::Removed,
                                ));
                            } else {
                                if emitter.pose.frame_cnt % 2 == 0 {
                                    add(arena_messages::physics_interval(
                                        emitter.guid,
                                        &emitter.pose,
                                        2,
                                    ));
                                }
                                state.flight.push(mine);
                            }
                        }
                    } else {
                        eprintln!("minelayers cannot resolve scene geometry in room {room_id}");
                        for mine in state.flight.drain(..) {
                            add(arena_messages::delete_emitter(
                                mine.emitter.guid,
                                mine.emitter.weapon_type,
                                EmitterDestroyReason::Removed,
                            ));
                        }
                    }
                }
                state.landed.tick(room, now, &tanks)
            } else {
                for mine in state.flight.drain(..) {
                    add(arena_messages::delete_emitter(
                        mine.emitter.guid,
                        mine.emitter.weapon_type,
                        EmitterDestroyReason::Removed,
                    ));
                }
                MineTick {
                    ended: state.landed.clear_round(),
                    ..MineTick::default()
                }
            };
            for issue in tick.issues {
                eprintln!("mine lifecycle in room {room_id}: {issue:?}");
            }
            for appeared in tick.armed {
                for body in mines::armed_frames(appeared) {
                    add(body);
                }
            }
            for end in tick.ended {
                match mines::end_frames(end) {
                    Ok(ended) => ended.into_iter().for_each(&mut add),
                    Err(error) => eprintln!(
                        "mine {} could not send its final lifecycle: {error}",
                        end.landing.projectile_guid
                    ),
                }
                let (force, hit) = mines::trigger_effects(room, &self.config.combat, end, now);
                forces.extend(force);
                hits.extend(hit);
            }
            frames.extend(forces);
            let (_, deliveries) = Self::split_arena_frames(room, frames, None);
            room.minelayers = state;
            for (recipient, messages) in deliveries {
                self.deliver(recipient, messages)?;
            }
            for hit in hits.drain(..) {
                let tick = self.room_hit_tick(
                    room_id,
                    hit.outcome,
                    DamageSource::shot_by(hit.attacker, hit.weapon_type),
                    unix_millis()? as f64 / 1000.0,
                )?;
                self.apply_arena_tick(room_id, None, tick)?;
            }
        }
        Ok(())
    }
}
