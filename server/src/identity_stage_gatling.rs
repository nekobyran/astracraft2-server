//! Private-server Gatling settlement in the 1010 weapons tutorial.

use std::time::{Duration, Instant};

use super::{GameSession, IdentityCore, IdentityError, identity_stage_battle, unix_millis};
use crate::arena::combat::{firegun_hit::tutorial_gatling_target, skill_emitter::SkillEmitter};
use crate::arena::{MemberId, Participation};
use crate::arena_infinite::DamageSource;

const WEAPON: u32 = 1_004_042;
const DAMAGE_ACTION: &[u8] = b"damage_1004042";
// The 1004042 archive provides range but no pulse interval. Use the
// 4040 sibling's 0.1 s archive median as the private cadence.
const PULSE: Duration = Duration::from_millis(100);
const SAVE_RETRY: Duration = Duration::from_secs(1);

pub(super) fn owns(game: &GameSession, weapon: u32) -> bool {
    game.trial.as_ref().is_some_and(|trial| matches!(
        (trial.stage(), weapon),
        (crate::trial::FIRST_STAGE_ID, WEAPON) | (crate::trial::WAVE_STAGE_ID, 4040)
    ))
}

#[derive(Clone, Copy)]
pub(crate) struct Burst {
    ticket: MemberId,
    block: u64,
    due: Instant,
}

impl Burst {
    pub(super) fn new(ticket: MemberId, block: u64, due: Instant) -> Self {
        Self { ticket, block, due }
    }
}

impl IdentityCore {
    pub(super) fn tick_stage_gatling(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            let Some(burst) = room.stage_gatling else {
                continue;
            };
            let Some(game) = self
                .game_sessions
                .get_mut(&burst.ticket)
                .and_then(Option::as_mut)
                .filter(|game| game.arena == Some(room_id) && !game.leaving_arena)
            else {
                room.stage_gatling = None;
                continue;
            };
            let Some(trial) = game.trial.as_ref() else {
                room.stage_gatling = None;
                continue;
            };
            if trial.pending_first_stage_kill().is_some() {
                if burst.due <= now {
                    room.stage_gatling = Some(Burst {
                        due: now + SAVE_RETRY,
                        ..burst
                    });
                    let output =
                        identity_stage_battle::persist_first_stage_kill(&self.store, game)?;
                    room.stage_gatling = None;
                    self.deliver(burst.ticket, output)?;
                }
                continue;
            }
            let Some(npc) = trial
                .first_stage_npc()
                .filter(|_| trial.first_stage_task_is(60))
            else {
                room.stage_gatling = None;
                continue;
            };
            let Some(member) = room.members.get(&burst.ticket).filter(|member| {
                game.disconnected_at.is_none()
                    && member.entered
                    && !member.dismantled
                    && member.participation == Participation::Combat
                    && member
                        .health
                        .values()
                        .any(|cell| cell.block_guid == burst.block && cell.hp > 0)
                    && member
                        .skills
                        .get(&burst.block)
                        .is_some_and(|skill| skill.is_consuming_fuel())
            }) else {
                room.stage_gatling = None;
                continue;
            };
            if now < burst.due {
                continue;
            }
            room.stage_gatling = Some(Burst {
                due: now + PULSE,
                ..burst
            });
            let catalog = &self.config.combat;
            let Some(damage) = catalog.weapon_damage(WEAPON) else {
                return Err(IdentityError::Protocol);
            };
            let attacker = member.player.id.get() as u64;
            let Some(block) = member
                .plan
                .plan
                .iter()
                .find(|block| block.id == burst.block)
            else {
                continue;
            };
            let Some(barrel) = member.barrels.get(&block.id) else {
                continue;
            };
            let index = if barrel.selected == -1 && barrel.positions.len() == 1 {
                0
            } else if let Ok(index) = usize::try_from(barrel.selected) {
                index
            } else {
                continue;
            };
            let Some((origin, direction)) = SkillEmitter::barrel_pose(member, block, index) else {
                continue;
            };
            let Some(block_hash) = tutorial_gatling_target(room, attacker, npc, origin, direction)
            else {
                continue;
            };
            let Some(outcome) = room.resolve_bot_hit_from(
                attacker,
                npc,
                block_hash,
                damage.damage_vs_module,
                DAMAGE_ACTION,
                true,
                catalog,
            ) else {
                continue;
            };
            if self
                .native_physics_qa
                .is_some_and(|qa| qa.player == game.player)
            {
                super::identity_native_physics_qa::stage_hit(1010, WEAPON, &outcome);
            }
            let source = DamageSource::shot_by(attacker, WEAPON);
            let tick =
                self.room_hit_tick(room_id, outcome, source, unix_millis()? as f64 / 1000.0)?;
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if room.bots.actor(npc).is_some_and(|actor| !actor.is_alive()) {
                let game = self
                    .game_sessions
                    .get_mut(&burst.ticket)
                    .and_then(Option::as_mut)
                    .ok_or(IdentityError::WrongPhase)?;
                game.trial
                    .as_mut()
                    .ok_or(IdentityError::WrongPhase)?
                    .note_first_stage_kill(npc);
                room.stage_gatling = Some(Burst {
                    due: now + SAVE_RETRY,
                    ..burst
                });
            }
            self.apply_arena_tick(room_id, None, tick)?;
            let game = self
                .game_sessions
                .get_mut(&burst.ticket)
                .and_then(Option::as_mut)
                .ok_or(IdentityError::WrongPhase)?;
            let output = identity_stage_battle::persist_first_stage_kill(&self.store, game)?;
            if !output.is_empty() {
                self.rooms
                    .get_mut(room_id)
                    .ok_or(IdentityError::WrongPhase)?
                    .stage_gatling = None;
                self.deliver(burst.ticket, output)?;
            }
        }
        Ok(())
    }
}
