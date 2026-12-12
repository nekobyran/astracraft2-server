//! Original Game760 initialization and persistent per-player guide flags.
//!
//! Client contract recovered from `xgame/module/newbie_guide.nxs`:
//! `update_from_server(activated_bitsets, bitsets)` assigns the first wire
//! array to `activated_guide_bitsets` and the second to `guide_bitsets`
//! (the `set_guided`/`s_set_guide_end` set). `_set_bitset` computes
//! `index = guide_id / 64` and `1 << (guide_id % 64)` with no `-1`, and
//! `_check_bitset` uses the same index and returns 0 past the array end, so an
//! empty array is a valid "nothing recorded yet" answer for a new player.

use crate::fields::{self, FieldError};
use crate::wire;

// Two u64 arrays must fit in one original 128 KiB frame, including prefixes.
const MAX_WORDS: usize = (wire::MAX_BODY_SIZE - 13) / 16;

#[derive(Clone, Copy)]
pub enum GuideEvent {
    Started,
    Activated,
    Completed,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct GuideProgress {
    pub activated: Vec<u64>,
    pub completed: Vec<u64>,
}

pub fn supports_guide(id: u32) -> bool {
    (id / 64) < MAX_WORDS as u32
}

fn set_bit(words: &mut Vec<u64>, id: u32) -> Result<(), FieldError> {
    if !supports_guide(id) {
        return Err(FieldError::ArrayTooLong);
    }
    let index = (id / 64) as usize;
    words.resize(words.len().max(index + 1), 0);
    words[index] |= 1u64 << (id % 64);
    Ok(())
}

impl GuideProgress {
    pub fn activate(&mut self, id: u32) -> Result<(), FieldError> {
        set_bit(&mut self.activated, id)
    }

    pub fn complete(&mut self, id: u32) -> Result<(), FieldError> {
        set_bit(&mut self.completed, id)
    }

    pub fn encode_sync(&self) -> Result<Vec<u8>, FieldError> {
        let mut body = wire::encode_message_id(760).expect("constant original message ID");
        for words in [&self.activated, &self.completed] {
            body.extend(fields::encode_uleb32(words.len()));
            for value in words {
                body.extend(fields::encode_u64(*value));
            }
        }
        Ok(body)
    }
}


