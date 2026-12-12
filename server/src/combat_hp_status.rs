//! Server-authoritative Game302 `c_combat_sync_hp_status` state and body.
//!
                                                                         //! `tank_guid:uint64, block_hash:uint32, status:uint8`. The native handler
//! (`net/game_server_call_func.c_combat_sync_hp_status`) stores `status` into
//! `block_inst.combat.hp_status`; no other field is carried.
//!
//! Recovered values (`share/share_const`, raw marshal constants):
//! `HP_STATUS_FULL=0`, `HP_STATUS_NOT_FULL=1`, `HP_STATUS_DYING=2`.
//! The `BlockCombat.hp` setter derives them as
//! `hp == max_hp` -> FULL, `hp <= max_hp * info_config.DYING_HP_RATIO` ->
//! DYING, otherwise NOT_FULL (`info_config.DYING_HP_RATIO=0.5`).
//!
//! The client consumes the state through `events.hp_status_change`; for
//! example `xgame/system/sfx_play_hp` selects hurt/heal visuals by comparing
//! the received value with `HP_STATUS_DYING` and `HP_STATUS_FULL`. A zero-HP
//! block is still DYING on this channel; destruction has no fourth status.
//!
//! This module owns the recovered values and body encoder. Runtime callers use
//! `HpStatus::from_hp` (or `HpStatusChange::from_hp`) and send the resulting
//! Game302 frame; the old 6/7/8 constant indices are rejected by `from_wire`.

use crate::arena_messages;

/// `share/share_const.HP_STATUS_FULL`.
pub const HP_STATUS_FULL: u8 = 0;
/// `share/share_const.HP_STATUS_NOT_FULL`.
pub const HP_STATUS_NOT_FULL: u8 = 1;
/// `share/share_const.HP_STATUS_DYING`.
pub const HP_STATUS_DYING: u8 = 2;
/// `info_config.DYING_HP_RATIO`.
pub const DYING_HP_RATIO: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HpStatus {
    Full,
    NotFull,
    Dying,
}

impl HpStatus {
    pub const fn wire(self) -> u8 {
        match self {
            Self::Full => HP_STATUS_FULL,
            Self::NotFull => HP_STATUS_NOT_FULL,
            Self::Dying => HP_STATUS_DYING,
        }
    }

    /// Only the three recovered values are representable; every other byte is
    /// rejected instead of being mapped to a guessed state.
    pub const fn from_wire(value: u8) -> Option<Self> {
        match value {
            HP_STATUS_FULL => Some(Self::Full),
            HP_STATUS_NOT_FULL => Some(Self::NotFull),
            HP_STATUS_DYING => Some(Self::Dying),
            _ => None,
        }
    }

    /// Recovered `BlockCombat.hp` setter. A zero or unknown `max_hp` yields no
    /// state because the client's threshold cannot be evaluated.
    pub fn from_hp(hp: u16, max_hp: u16) -> Option<Self> {
        if max_hp == 0 {
            return None;
        }
        if hp == max_hp {
            Some(Self::Full)
        } else if f32::from(hp) <= f32::from(max_hp) * DYING_HP_RATIO {
            Some(Self::Dying)
        } else {
            Some(Self::NotFull)
        }
    }
}

/// One authoritative HP-state transition for a single tank block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HpStatusChange {
    pub tank: u64,
    pub block: u32,
    pub before: HpStatus,
    pub after: HpStatus,
}

impl HpStatusChange {
    pub const fn from_status(tank: u64, block: u32, before: HpStatus, after: HpStatus) -> Self {
        Self {
            tank,
            block,
            before,
            after,
        }
    }

    /// Derives both endpoints from server-authoritative HP snapshots.
    pub fn from_hp(
        tank: u64,
        block: u32,
        before_hp: u16,
        after_hp: u16,
        max_hp: u16,
    ) -> Option<Self> {
        Some(Self {
            tank,
            block,
            before: HpStatus::from_hp(before_hp, max_hp)?,
            after: HpStatus::from_hp(after_hp, max_hp)?,
        })
    }

    pub const fn changed(self) -> bool {
        self.before.wire() != self.after.wire()
    }

    pub fn body(self) -> Vec<u8> {
        arena_messages::combat_hp_status(self.tank, self.block, self.after.wire())
    }

    /// Game302 mirrors the client setter's change guard: the state event is
    /// emitted only when the derived status actually changes.
    pub fn frame_if_changed(self) -> Option<Vec<u8>> {
        self.changed().then(|| self.body())
    }
}


