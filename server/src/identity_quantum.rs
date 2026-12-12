//! Quantum projectile lifecycle and native physics delivery.

use std::time::Instant;

use super::{CombatBuffCast, IdentityCore, IdentityError, identity_magnet};
use crate::arena::combat::{quantum_flight::QuantumEndKind, quantum_pull};
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::arena_messages::{self, EmitterDestroyReason};
use crate::combat_skill_effects::{SkillEffectSpec, SkillParams, SkillRow};
use crate::combat_status::TeamScope;

fn status_cast(
    owner: u64,
    block_guid: u64,
    skin_type: u32,
) -> Result<CombatBuffCast, IdentityError> {
    let row = SkillRow {
        type_id: Some(2_013_010),
        skill_type: Some("skill_black_hole".into()),
        component: Some("skill_black_hole".into()),
        persist_time: Some(0.5),
        cd: Some(1.0),
        delay_cd: Some(0),
        target_radius: Some(50.0),
        ..SkillRow::default()
    };
    let params = SkillParams {
        skin_type,
        team_scope: Some(TeamScope::Any),
    };
    // The pull step already enforced room targeting. The original buff row
    // uses the explicit-removal sentinel, so keep the reconstructed half-second window.
    let mut spec =
        SkillEffectSpec::from_official_rows(&row, Some(2_013_010), params).map_err(|error| {
            eprintln!("quantum target status could not resolve the base row: {error}");
            IdentityError::Protocol
        })?;
    let buff = spec.buff.as_mut().ok_or(IdentityError::Protocol)?;
    buff.duration = 0.5;
    Ok(CombatBuffCast {
        source: owner,
        targets: Vec::new(),
        skin_type,
        block_guid,
        spec,
    })
}

impl IdentityCore {
    pub(super) fn tick_room_quantum(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            if room.quantum.flights.is_empty() && room.quantum.fields.is_empty() {
                continue;
            }
            let running = allowed
                && !room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
            let mut frames = Vec::new();
            let mut statuses = Vec::new();
            if running {
                identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
                let geometry = room
                    .geometry
                    .clone()
                    .unwrap_or_else(|| self.arena_geometry.clone());
                for mut projectile in std::mem::take(&mut room.quantum.flights) {
                    let tick = projectile.flight.tick(
                        room,
                        &geometry,
                        self.skill_placements.get(&room_id),
                        now,
                    );
                    let guid = projectile.flight.projectile_guid;
                    if let Some(issue) = tick.issue {
                        eprintln!(
                            "quantum flight {guid} ended or stalled at {:?}: {issue:?}",
                            tick.position
                        );
                    }
                    projectile.pose.pos = tick.position;
                    projectile.pose.frame_cnt = projectile.pose.frame_cnt.wrapping_add(1);
                    if tick.finished || projectile.pose.frame_cnt % 2 == 0 {
                        frames.push(ArenaFrame {
                            to: None,
                            body: arena_messages::physics_interval(guid, &projectile.pose, 2),
                        });
                    }
                    if !tick.finished {
                        room.quantum.flights.push(projectile);
                        continue;
                    }
                    let reason = if tick.end.as_ref().is_some_and(|end| {
                        matches!(
                            end.kind,
                            QuantumEndKind::Scene
                                | QuantumEndKind::Vehicle { .. }
                                | QuantumEndKind::OrdinaryShield { .. }
                                | QuantumEndKind::UltimateShield { .. }
                                | QuantumEndKind::Building { .. }
                        )
                    }) {
                        EmitterDestroyReason::Hit
                    } else {
                        EmitterDestroyReason::Removed
                    };
                    frames.push(ArenaFrame {
                        to: None,
                        body: arena_messages::delete_emitter(
                            guid,
                            projectile.flight.weapon_type,
                            reason,
                        ),
                    });
                    if let Some(end) = tick.end {
                        // Game331's native area type is not in the available
                        // archives. Do not send the action name as a numeric area.
                        if end.area_action.is_some() && end.overlap_action.is_some() {
                            room.quantum
                                .fields
                                .push(projectile.field(end.position, now));
                        }
                    }
                }

                for mut field in std::mem::take(&mut room.quantum.fields) {
                    if now >= field.until {
                        continue;
                    }
                    let mut pull = quantum_pull::tick(room, field.owner, field.center, now);
                    for issue in pull.issues {
                        eprintln!(
                            "quantum pull for owner {} could not emit a frame: {issue:?}",
                            field.owner
                        );
                    }
                    for force in pull.robot_forces {
                        if !room.bots.queue_magnet_force(force.guid, force.world_force) {
                            pull.targets.retain(|guid| *guid != force.guid);
                        }
                    }
                    frames.extend(pull.frames);
                    if let Some((block, skin)) = field.initial_status.take()
                        && !pull.targets.is_empty()
                    {
                        statuses.push((field.owner, block, skin, pull.targets));
                    }
                    room.quantum.fields.push(field);
                }
            } else {
                for projectile in room.quantum.flights.drain(..) {
                    frames.push(ArenaFrame {
                        to: None,
                        body: arena_messages::delete_emitter(
                            projectile.flight.projectile_guid,
                            projectile.flight.weapon_type,
                            EmitterDestroyReason::Removed,
                        ),
                    });
                }
                room.quantum.fields.clear();
            }

            let (_, deliveries) = Self::split_arena_frames(room, frames, None);
            for (ticket, frames) in deliveries {
                self.deliver(ticket, frames)?;
            }
            for (owner, block, skin, targets) in statuses {
                let cast = status_cast(owner, block, skin)?;
                for target in targets {
                    if let Some(body) = self.apply_room_buff(room_id, &cast, target)? {
                        self.broadcast_room(room_id, body, None)?;
                    }
                }
            }
        }
        Ok(())
    }
}
