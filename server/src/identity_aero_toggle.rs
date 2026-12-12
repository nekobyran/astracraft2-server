//! Room state for the two client-operated aircraft switches.
//!
//! The 12020 wing and 3612050 propeller start closed. Their recovered skill
//! rows select `cd_1` for phase 1 -> 2 and `cd_2` for phase 2 -> 1. The
//! client reads `enable` and `sync_reason` through Game1215, then performs its
//! own aerodynamics or propeller force. This module does not add server force.
//!
//! The 1215/1216 payloads below are private-server compatibility messages
//! formed from the recovered client consumers. No original frame sequence for
//! these two blocks has been captured. Fixed wings and speed-sound accessories
//! are deliberately outside this state machine.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::arena::combat::{CombatCatalog, EquipmentControl};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::{arena_messages, fields, wire};

const OPEN_PERFORM: &[u8] = br#"{"pre_phase":1,"skill_phase":2,"enable":true,"sync_reason":1}"#;
const CLOSE_PERFORM: &[u8] = br#"{"pre_phase":2,"skill_phase":1,"enable":false,"sync_reason":1}"#;
const OPEN_REENTRY: &[u8] = br#"{"pre_phase":1,"skill_phase":2,"enable":true,"sync_reason":0}"#;
const CLOSE_REENTRY: &[u8] = br#"{"pre_phase":2,"skill_phase":1,"enable":false,"sync_reason":0}"#;

/// Only the two recovered `skill_two_phase` aircraft controls are active.
pub(crate) fn manages(block_type: u32) -> bool {
    matches!(block_type, 12020 | 3612050)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reject {
    InvalidOwner,
    InvalidBlock,
    InvalidSkill,
    InvalidCooldown,
    Cooldown,
    Stale,
    Frame(fields::FieldError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Phase {
    enabled: bool,
    ready_at: Instant,
}

/// Prepared before generic 3041 admission and committed only after 1047.
pub(crate) struct PreparedAero {
    pub owner_guid: u64,
    pub block_guid: u64,
    pub cooldown_seconds: f32,
    previous: Option<Phase>,
    next: Phase,
    frame: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct RoomAeroToggles {
    phases: BTreeMap<(u64, u64), Phase>,
}

impl RoomAeroToggles {
    /// Validate the live equipped block and its current phase without changing
    /// state. Other block types return `Ok(None)` for the ordinary skill path.
    pub(crate) fn prepare(
        &self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        block_guid: u64,
        now: Instant,
    ) -> Result<Option<PreparedAero>, Reject> {
        let member = room.members.get(&ticket).ok_or(Reject::InvalidOwner)?;
        let Some(block) = member.plan.plan.iter().find(|block| block.id == block_guid) else {
            return Ok(None);
        };
        if !manages(block.block_type) {
            return Ok(None);
        }
        let owner_guid = member.player.id.get() as u64;
        if !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || room.combat_alive.get(&owner_guid) == Some(&false)
            || room
                .infinite
                .as_ref()
                .and_then(|rules| rules.competitor(owner_guid))
                .is_some_and(|entry| !entry.alive)
        {
            return Err(Reject::InvalidOwner);
        }
        if !member.health.values().any(|health| {
            health.block_guid == block_guid
                && health.block_type == block.block_type
                && health.hp > 0
        }) {
            return Err(Reject::InvalidBlock);
        }
        let weapon = catalog
            .weapon(
                crate::blueprints::garage_mode(member.plan.id),
                block,
                EquipmentControl::Player,
            )
            .ok_or(Reject::InvalidSkill)?;
        let expected_skill = match block.block_type {
            12020 => "skill_wing",
            3612050 => "skill_smal_propeller",
            _ => unreachable!(),
        };
        if weapon.weapon_type_id != block.block_type
            || weapon.config.skill_type.as_deref() != Some(expected_skill)
        {
            return Err(Reject::InvalidSkill);
        }
        let cd_on = weapon.config.cd_1.ok_or(Reject::InvalidCooldown)?;
        let cd_off = weapon.config.cd_2.ok_or(Reject::InvalidCooldown)?;
        if !cd_on.is_finite() || cd_on < 0.0 || !cd_off.is_finite() || cd_off < 0.0 {
            return Err(Reject::InvalidCooldown);
        }
        let previous = self.phases.get(&(owner_guid, block_guid)).copied();
        if previous.is_some_and(|phase| now < phase.ready_at)
            || member
                .skills
                .get(&block_guid)
                .is_some_and(|state| state.in_cooldown(now))
        {
            return Err(Reject::Cooldown);
        }
        let enabled = !previous.is_some_and(|phase| phase.enabled);
        let seconds = if enabled { cd_on } else { cd_off };
        let duration = Duration::try_from_secs_f32(seconds).map_err(|_| Reject::InvalidCooldown)?;
        let ready_at = now.checked_add(duration).ok_or(Reject::InvalidCooldown)?;
        let payload = if enabled { OPEN_PERFORM } else { CLOSE_PERFORM };
        let frame =
            arena_messages::weapon_state_sync(block_guid, payload).map_err(Reject::Frame)?;
        Ok(Some(PreparedAero {
            owner_guid,
            block_guid,
            cooldown_seconds: seconds,
            previous,
            next: Phase { enabled, ready_at },
            frame,
        }))
    }

    /// Commit after the normal skill request is accepted. A stale preparation
    /// never flips the block a second time or emits a state frame.
    pub(crate) fn commit(&mut self, prepared: PreparedAero) -> Result<Vec<u8>, Reject> {
        let key = (prepared.owner_guid, prepared.block_guid);
        if self.phases.get(&key).copied() != prepared.previous {
            return Err(Reject::Stale);
        }
        self.phases.insert(key, prepared.next);
        Ok(prepared.frame)
    }

    /// Combine with `SkillState::in_cooldown` in the existing Game379 gate.
    pub(crate) fn in_cooldown(&self, owner_guid: u64, block_guid: u64, now: Instant) -> bool {
        self.phases
            .get(&(owner_guid, block_guid))
            .is_some_and(|phase| now < phase.ready_at)
    }

    /// Game1216 snapshots use the native tank/block-hash cache, so an existing
    /// tank can receive the state before its block models finish loading.
    /// Deliver only to the entrant after the tank entity has been created.
    pub(crate) fn entry_frames(
        &self,
        room: &ArenaRoom,
    ) -> Result<Vec<Vec<u8>>, fields::FieldError> {
        let mut frames = Vec::new();
        for member in room.members.values() {
            let owner_guid = member.player.id.get() as u64;
            if !member.entered
                || member.dismantled
                || member.participation != Participation::Combat
                || room.combat_alive.get(&owner_guid) == Some(&false)
                || room
                    .infinite
                    .as_ref()
                    .and_then(|rules| rules.competitor(owner_guid))
                    .is_some_and(|entry| !entry.alive)
            {
                continue;
            }
            let states: Vec<_> = member
                .health
                .iter()
                .filter_map(|(hash, health)| {
                    if health.hp == 0
                        || !manages(health.block_type)
                        || !member.plan.plan.iter().any(|block| {
                            block.id == health.block_guid && block.block_type == health.block_type
                        })
                    {
                        return None;
                    }
                    self.phases
                        .get(&(owner_guid, health.block_guid))
                        .map(|phase| (u64::from(*hash), phase.enabled))
                })
                .collect();
            if states.is_empty() {
                continue;
            }
            let mut body = wire::encode_message_id(1216).expect("constant message id");
            body.extend(fields::encode_u64(owner_guid));
            body.extend(fields::encode_uleb32(states.len()));
            for (hash, _) in &states {
                body.extend(fields::encode_u64(*hash));
            }
            body.extend(fields::encode_uleb32(states.len()));
            for (_, enabled) in states {
                body.extend(fields::encode_string(if enabled {
                    OPEN_REENTRY
                } else {
                    CLOSE_REENTRY
                })?);
            }
            frames.push(body);
        }
        Ok(frames)
    }

    /// Call on block destruction or replacement before a new block is created.
    pub(crate) fn remove_block(&mut self, owner_guid: u64, block_guid: u64) {
        self.phases.remove(&(owner_guid, block_guid));
    }

    /// Call on leave, vehicle replacement, destruction or respawn.
    pub(crate) fn remove_owner(&mut self, owner_guid: u64) {
        self.phases.retain(|(owner, _), _| *owner != owner_guid);
    }

    pub(crate) fn clear(&mut self) {
        self.phases.clear();
    }
}
