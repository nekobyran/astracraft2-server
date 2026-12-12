//! Connect actual settled room hits to private round messages.
use std::collections::BTreeMap;
use std::time::Instant;

use super::{IdentityCore, IdentityError, identity_pk_1201_round_wire};
use crate::arena::{HitOutcome, Participation, RoomId};
use crate::arena_infinite::{ArenaFrame, ArenaTick, DamageSource};
use crate::identity::identity_pk_1201_round_core::{ObservationState, SettledHit};

pub(super) struct PkBatch {
    roster: Vec<(u64, u32)>,
    hits: Vec<SettledHit>,
    fatal_sources: BTreeMap<u64, Option<DamageSource>>,
}

impl IdentityCore {
    pub(super) fn pk_1201_scene_death(
        &mut self,
        room_id: RoomId,
        victim: u64,
        source: DamageSource,
        now: f64,
    ) -> Result<ArenaTick, IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let mut tick = ArenaTick::default();
        if !room.pk_1201_damage_allowed() {
            return Ok(tick);
        }
        let roster: Vec<_> = room
            .members
            .values()
            .filter(|member| {
                member.entered
                    && !member.dismantled
                    && member.participation == Participation::Combat
            })
            .map(|member| (member.player.id.get() as u64, member.respawn_plan.id))
            .collect();
        if !roster.iter().any(|(guid, _)| *guid == victim) {
            return Ok(tick);
        }
        let batch = PkBatch {
            roster,
            hits: vec![SettledHit::scene_death(victim)],
            fatal_sources: BTreeMap::from([(victim, Some(source))]),
        };
        self.apply_pk_1201_batch(room_id, Some(batch), now, &mut tick)?;
        Ok(tick)
    }

    pub(super) fn capture_pk_1201_batch(
        &self,
        room_id: RoomId,
        outcome: &HitOutcome,
        direct_source_matches: bool,
        source: DamageSource,
    ) -> Result<Option<PkBatch>, IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let Some(_) = room.pk_1201_round.as_ref() else {
            return Ok(None);
        };
        let roster = room
            .members
            .values()
            .filter(|member| {
                member.entered
                    && !member.dismantled
                    && member.participation == Participation::Combat
            })
            .map(|member| (member.player.id.get() as u64, member.respawn_plan.id))
            .collect();
        let hits = std::iter::once((outcome, direct_source_matches))
            .chain(room.pending_blast_hits().map(|hit| (hit, true)))
            .filter_map(|(hit, trusted)| SettledHit::from_outcome(hit, trusted))
            .collect();
        let mut fatal_sources: BTreeMap<u64, Option<DamageSource>> = BTreeMap::new();
        for (hit, direct) in std::iter::once((outcome, true))
            .chain(room.pending_blast_hits().map(|hit| (hit, false)))
        {
            if !(hit.core_broken || (hit.broken && crate::arena::combat::is_core(hit.block_type))) {
                continue;
            }
            let fatal = if direct && direct_source_matches {
                Some(source)
            } else if !direct && hit.damage_attacker != 0 {
                crate::arena::combat::CombatCatalog::damage_weapon_type(&hit.action_type)
                    .map(|weapon| DamageSource::shot_by(hit.damage_attacker, weapon))
            } else {
                None
            };
            fatal_sources
                .entry(hit.target)
                .and_modify(|existing| {
                    if *existing != fatal {
                        *existing = None;
                    }
                })
                .or_insert(fatal);
        }
        Ok(Some(PkBatch {
            roster,
            hits,
            fatal_sources,
        }))
    }

    pub(super) fn apply_pk_1201_batch(
        &mut self,
        room_id: RoomId,
        batch: Option<PkBatch>,
        now: f64,
        tick: &mut ArenaTick,
    ) -> Result<(), IdentityError> {
        let Some(batch) = batch else {
            return Ok(());
        };
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let Some(round) = room.pk_1201_round.as_mut() else {
            return Err(IdentityError::WrongPhase);
        };
        let already_incomplete = matches!(&round.state, ObservationState::Incomplete);
        let was_terminal = matches!(
            &round.state,
            ObservationState::Complete(_) | ObservationState::Incomplete | ObservationState::Ended
        );
        round.observe(batch.roster, batch.hits, Instant::now());
        let result = match &round.state {
            ObservationState::Complete(result) if !was_terminal => Some(result.clone()),
            _ => None,
        };
        if let Some(result) = result {
            if round.record_result(&result, Instant::now()) {
                match identity_pk_1201_round_wire::result(round, &result, now) {
                    Ok(frames) => {
                        for victim in &result.defeated {
                            let source = batch
                                .fatal_sources
                                .get(victim)
                                .copied()
                                .flatten()
                                .unwrap_or_else(|| {
                                    DamageSource::environment(
                                        *victim,
                                        crate::arena_infinite::DMG_SRC_UNKNOWN,
                                    )
                                });
                            for seat in &result.contestants {
                                tick.frames.push(ArenaFrame {
                                    to: Some(seat.guid),
                                    body: if seat.guid == *victim {
                                        crate::arena_infinite::encode_tank_hero_die(source, 0.0)
                                    } else {
                                        crate::arena_infinite::encode_tank_die(*victim, source)
                                    },
                                });
                            }
                        }
                        tick.frames
                            .extend(frames.into_iter().map(|body| ArenaFrame { to: None, body }));
                    }
                    Err(error) => {
                        eprintln!("pk 1201 result encoding failed: {error}");
                        round.invalidate();
                    }
                }
            }
        }
        if !already_incomplete && matches!(&round.state, ObservationState::Incomplete) {
            eprintln!(
                "pk 1201 round incomplete: roster, profiles or damage attribution unavailable"
            );
        }
        Ok(())
    }
}
