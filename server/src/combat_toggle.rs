//! Persistent two-phase combat states driven by native add/remove actions.
//!
//! `skill_light_box` is the first recovered user. Its phase actions are
//! `skill_phase_switch_2 + addbuff_1204001` and
//! `skill_phase_switch_1 + delbuff_1204001`, so the authoritative state is a
//! Game324/Game325 pair plus Game1215 `{"enable":0|1}` state rather than a
//! timed buff. The state is keyed by the owning tank and installed block: two
//! light boxes on one tank toggle independently, while the original
//! `cd_1`/`cd_2` gate each phase.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::combat_status;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ToggleKey {
    owner: u64,
    block_guid: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToggleConfig {
    pub type_id: u32,
    pub skin_type: u32,
    pub cd_on: f32,
    pub cd_off: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleError {
    Cooldown,
    InvalidCooldown,
}

#[derive(Clone, Copy, Debug)]
struct ToggleState {
    owner: u64,
    block_guid: u64,
    type_id: u32,
    skin_type: u32,
    enabled: bool,
    ready_at: Instant,
}

#[derive(Default)]
pub struct ToggleEngine {
    states: BTreeMap<ToggleKey, ToggleState>,
}

impl ToggleEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ready(&self, owner: u64, block_guid: u64, now: Instant) -> bool {
        self.states
            .get(&ToggleKey {
                owner,
                block_guid,
            })
            .is_none_or(|state| now >= state.ready_at)
    }

    /// Flip one block and return the exact Game324/325 body. A rejected phase
    /// leaves the previous state and timer untouched.
    pub fn toggle(
        &mut self,
        owner: u64,
        block_guid: u64,
        config: ToggleConfig,
        now: Instant,
    ) -> Result<Vec<u8>, ToggleError> {
        let key = ToggleKey {
            owner,
            block_guid,
        };
        if let Some(state) = self.states.get(&key)
            && now < state.ready_at
        {
            return Err(ToggleError::Cooldown);
        }
        let cd = if self.states.get(&key).is_some_and(|state| state.enabled) {
            config.cd_off
        } else {
            config.cd_on
        };
        if !cd.is_finite() || cd < 0.0 {
            return Err(ToggleError::InvalidCooldown);
        }
        let enabled = !self
            .states
            .get(&key)
            .is_some_and(|state| state.enabled);
        let state = ToggleState {
            owner,
            block_guid,
            type_id: config.type_id,
            skin_type: config.skin_type,
            enabled,
            ready_at: now + Duration::from_secs_f32(cd),
        };
        self.states.insert(key, state);
        // The original s4 capture targets the light-box block GUID in both
        // 324 and 325, not the tank GUID. The owner stays in the key only for
        // cleanup and block lookup.
        Ok(if enabled {
            combat_status::encode_buff_add(block_guid, config.type_id, config.skin_type)
        } else {
            combat_status::encode_buff_del(block_guid, config.type_id, config.skin_type)
        })
    }

    /// Remove all light-box states created by one installed block.
    pub fn remove_block(&mut self, owner: u64, block_guid: u64) -> Vec<Vec<u8>> {
        let keys: Vec<_> = self
            .states
            .iter()
            .filter(|(_, state)| state.owner == owner && state.block_guid == block_guid)
            .map(|(key, _)| *key)
            .collect();
        keys.into_iter()
            .filter_map(|key| self.states.remove(&key))
            .filter(|state| state.enabled)
            .map(|state| {
                combat_status::encode_buff_del(state.block_guid, state.type_id, state.skin_type)
            })
            .collect()
    }

    /// Remove every light-box state produced by one tank.
    pub fn remove_owner(&mut self, owner: u64) -> Vec<Vec<u8>> {
        let keys: Vec<_> = self
            .states
            .iter()
            .filter(|(_, state)| state.owner == owner)
            .map(|(key, _)| *key)
            .collect();
        keys.into_iter()
            .filter_map(|key| self.states.remove(&key))
            .filter(|state| state.enabled)
            .map(|state| {
                combat_status::encode_buff_del(state.block_guid, state.type_id, state.skin_type)
            })
            .collect()
    }

    pub fn is_enabled(&self, owner: u64, block_guid: u64) -> bool {
        self.states
            .get(&ToggleKey {
                owner,
                block_guid,
            })
            .is_some_and(|state| state.enabled)
    }

    pub fn len(&self) -> usize {
        self.states.len()
    }

    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }
}


