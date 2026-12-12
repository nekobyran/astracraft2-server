//! Runs passive contact once for a member's coalesced room pose.

use std::time::Instant;

use super::{IdentityCore, IdentityError, Phase, unix_millis};
use crate::arena::{MemberId, Participation, RoomId, combat::passive_melee};
use crate::arena_infinite::DamageSource;
use crate::client_gameplay::ClientSnapshot;

pub(super) struct PendingPhysics {
    pub(super) before: ClientSnapshot,
    pub(super) after: ClientSnapshot,
}

impl PendingPhysics {
    pub(super) fn moving(&self) -> bool {
        self.before.frame_cnt != 0
            && self.after.frame_cnt > self.before.frame_cnt
            && (self.before.pos != self.after.pos || self.before.rotation != self.after.rotation)
    }
}

impl IdentityCore {
    // A stopped car can stay in contact without sending another pose. Recheck
    // the last accepted pair of transforms against the current live cells.
    // The equipped skill owns the interval between damage events.
    pub(super) fn tick_active_melee_trials(&mut self, now: Instant) -> Result<(), IdentityError> {
        let active: Vec<_> = self
            .game_sessions
            .iter()
            .filter_map(|(&ticket, slot)| {
                let game = slot.as_ref()?;
                let trial = game.trial.as_ref()?;
                if game.phase != Phase::GameConnected
                    || game.leaving_arena
                    || game.disconnected_at.is_some()
                    || trial.editor_open()
                    || trial.melee_stage_task().is_none()
                {
                    return None;
                }
                let after = *trial.snapshot().filter(|pose| pose.frame_cnt != 0)?;
                Some((
                    game.arena?,
                    ticket,
                    PendingPhysics {
                        before: after,
                        after,
                    },
                ))
            })
            .collect();
        for (room_id, ticket, movement) in active {
            self.settle_passive_melee(room_id, ticket, movement, now)?;
        }
        Ok(())
    }

    pub(super) fn settle_passive_melee(
        &mut self,
        room_id: RoomId,
        sender: MemberId,
        movement: PendingPhysics,
        now: Instant,
    ) -> Result<(), IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(());
        };
        let melee_stage = room.match_type() == 800 && room.map_scene_id() == 111;
        let Some(member) = room.members.get(&sender).filter(|member| {
            member.entered
                && !member.dismantled
                && member.participation == Participation::Combat
                && member.snapshot == movement.after
        }) else {
            return Ok(());
        };
        let moved = member.player.id.get() as u64;
        let mut killed = None;
        if let Some(hit) = passive_melee::settle_accepted_move(
            room,
            moved,
            movement.before,
            &self.config.combat,
            now,
        ) {
            if melee_stage
                && self
                    .native_physics_qa
                    .is_some_and(|qa| qa.player.get() as u64 == hit.attacker)
            {
                super::identity_native_physics_qa::stage_hit(1012, hit.weapon_type, &hit.outcome);
            }
            if hit.outcome.broken && crate::arena::combat::is_core(hit.outcome.block_type) {
                killed = Some((hit.outcome.target, hit.attacker));
            }
            let tick = self.room_hit_tick(
                room_id,
                hit.outcome,
                DamageSource::shot_by(hit.attacker, hit.weapon_type),
                unix_millis()? as f64 / 1000.0,
            )?;
            self.apply_arena_tick(room_id, None, tick)?;
        }
        if melee_stage {
            self.finish_passive_melee_stage(room_id, sender, killed)?;
        }
        Ok(())
    }
}
