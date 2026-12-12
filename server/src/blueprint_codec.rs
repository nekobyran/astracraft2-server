//! Strict decoders for the two client->game messages that carry a full
//! `blueprint_data` body: Game3000 `s_save_tank` and Game4636
//! `s_stage_record_tank`.
//!
//! Field order and shapes follow
//! `ReferenceData/stage-entry-20261030/native-stage-save-contract.json`:
//! `id:uint32`, `name:string` (ULEB strlen+1, bytes, NUL), then six
//! independently counted arrays `painting_plans`, `plan`, `skill_plan`,
//! `skin_plans`, `decal_plans` and `trumpet_plans`. `blueprint_data` uses a
//! scalar `block_data.id`; the Game1000 `blueprint_data_optional_guid` layout
//! that wraps the same field in a `uint64[]` is a different shape and is not
//! decoded here.
//!
//! Both entry points consume their whole payload: a trailing byte is an error,
//! and every element count is bounded by the bytes that remain, so a body that
//! declares more elements than it can hold is rejected before allocation.

use std::fmt;

use crate::fields;
use crate::trial_messages::{
    BlockSkin, BlockTrumpetData, BlueprintBlock, BlueprintData, DecalData, PaintingData,
    SkillButton, StaticBlueprintBlock, StaticBlueprintData,
};

/// Game3000 `s_save_tank { plan:blueprint_data, close_panel:uint8 }`.
pub const MSG_SAVE_TANK: u16 = 3000;
/// Game3005 `s_close_without_save { plan:blueprint_data }`.
pub const MSG_CLOSE_WITHOUT_SAVE: u16 = 3005;
/// Game4636 `s_stage_record_tank { plan:blueprint_data }`.
pub const MSG_STAGE_RECORD_TANK: u16 = 4636;

/// Game4650 includes one complete blueprint and its fixed 13-byte save tail.
#[derive(Clone, Debug, PartialEq)]
pub struct SaveBlueprintRequest {
    pub blueprint: BlueprintData,
    pub is_save_other: u8,
    pub from_guid: u64,
    pub use_mould_id: u32,
}

/// Decoding failure: the body ended early, declared an impossible element
/// count, or left bytes after the last field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlueprintError {
    Truncated,
    TrailingBytes,
}

impl fmt::Display for BlueprintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Truncated => "blueprint body is truncated or declares an impossible count",
            Self::TrailingBytes => "blueprint body has bytes after the last field",
        })
    }
}

impl std::error::Error for BlueprintError {}

struct Reader<'a> {
    input: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, offset: 0 }
    }

    fn remaining(&self) -> &'a [u8] {
        &self.input[self.offset..]
    }

    fn u8(&mut self) -> Result<u8, BlueprintError> {
        let (value, used) = fields::read_u8(self.remaining()).ok_or(BlueprintError::Truncated)?;
        self.offset += used;
        Ok(value)
    }

    fn u32(&mut self) -> Result<u32, BlueprintError> {
        let (value, used) = fields::read_u32(self.remaining()).ok_or(BlueprintError::Truncated)?;
        self.offset += used;
        Ok(value)
    }

    fn u64(&mut self) -> Result<u64, BlueprintError> {
        let (value, used) = fields::read_u64(self.remaining()).ok_or(BlueprintError::Truncated)?;
        self.offset += used;
        Ok(value)
    }

    fn i16(&mut self) -> Result<i16, BlueprintError> {
        let (value, used) = fields::read_i16(self.remaining()).ok_or(BlueprintError::Truncated)?;
        self.offset += used;
        Ok(value)
    }

    fn i32(&mut self) -> Result<i32, BlueprintError> {
        let (value, used) = fields::read_i32(self.remaining()).ok_or(BlueprintError::Truncated)?;
        self.offset += used;
        Ok(value)
    }

    fn f32(&mut self) -> Result<f32, BlueprintError> {
        let (value, used) = fields::read_f32(self.remaining()).ok_or(BlueprintError::Truncated)?;
        self.offset += used;
        Ok(value)
    }

    fn string(&mut self) -> Result<Vec<u8>, BlueprintError> {
        let (value, used) =
            fields::read_string(self.remaining()).ok_or(BlueprintError::Truncated)?;
        self.offset += used;
        Ok(value)
    }

    /// Native element count. The declared count must fit the bytes that remain
    /// after the count itself, at `min_size` bytes per element, which keeps a
    /// hostile count from reserving anything.
    fn count(&mut self, min_size: usize) -> Result<usize, BlueprintError> {
        let (value, used) =
            fields::decode_uleb32(self.remaining()).ok_or(BlueprintError::Truncated)?;
        self.offset += used;
        if value > self.remaining().len() / min_size {
            return Err(BlueprintError::Truncated);
        }
        Ok(value)
    }

    fn finish(self) -> Result<(), BlueprintError> {
        if self.offset == self.input.len() {
            Ok(())
        } else {
            Err(BlueprintError::TrailingBytes)
        }
    }
}

type ReadElement<T> = fn(&mut Reader<'_>) -> Result<T, BlueprintError>;

fn read_array<T>(
    reader: &mut Reader<'_>,
    min_size: usize,
    element: ReadElement<T>,
) -> Result<Vec<T>, BlueprintError> {
    let count = reader.count(min_size)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(element(reader)?);
    }
    Ok(out)
}

fn read_u32(reader: &mut Reader<'_>) -> Result<u32, BlueprintError> {
    reader.u32()
}

fn read_f32(reader: &mut Reader<'_>) -> Result<f32, BlueprintError> {
    reader.f32()
}

fn read_vector3(reader: &mut Reader<'_>) -> Result<[f32; 3], BlueprintError> {
    Ok([reader.f32()?, reader.f32()?, reader.f32()?])
}

fn read_painting(reader: &mut Reader<'_>) -> Result<PaintingData, BlueprintError> {
    Ok(PaintingData {
        type_id: reader.u32()?,
        colors: read_array(reader, 4, read_u32)?,
    })
}

fn read_block(reader: &mut Reader<'_>) -> Result<BlueprintBlock, BlueprintError> {
    Ok(BlueprintBlock {
        id: reader.u64()?,
        block_type: reader.u32()?,
        rotation: reader.u8()?,
        position: read_array(reader, 2, |r| r.i16())?,
    })
}

fn read_static_block(reader: &mut Reader<'_>) -> Result<StaticBlueprintBlock, BlueprintError> {
    Ok(StaticBlueprintBlock {
        block_type: reader.u32()?,
        rotation: reader.u8()?,
        position: read_array(reader, 2, |r| r.i16())?,
    })
}

fn read_skill(reader: &mut Reader<'_>) -> Result<SkillButton, BlueprintError> {
    Ok(SkillButton {
        index: reader.u8()?,
        block_positions: read_array(reader, 12, read_vector3)?,
        btn_props: read_array(reader, 4, read_f32)?,
        key_index: reader.u8()?,
    })
}

fn read_skin(reader: &mut Reader<'_>) -> Result<BlockSkin, BlueprintError> {
    Ok(BlockSkin {
        block_hash_list: read_array(reader, 4, read_u32)?,
        skin_type: reader.u32()?,
        skin_color: reader.u32()?,
    })
}

fn read_decal(reader: &mut Reader<'_>) -> Result<DecalData, BlueprintError> {
    Ok(DecalData {
        index: reader.u32()?,
        type_id: reader.u32()?,
        scale: reader.f32()?,
        pos_x: reader.f32()?,
        pos_y: reader.f32()?,
        pos_z: reader.f32()?,
        rot_x: reader.f32()?,
        rot_y: reader.f32()?,
        rot_z: reader.f32()?,
        rot_w: reader.f32()?,
        block_x: reader.i32()?,
        block_y: reader.i32()?,
        block_z: reader.i32()?,
    })
}

fn read_trumpet(reader: &mut Reader<'_>) -> Result<BlockTrumpetData, BlueprintError> {
    Ok(BlockTrumpetData {
        block_hash: reader.u32()?,
        trumpet_sound_id: reader.u32()?,
    })
}

fn read_blueprint<Block>(
    reader: &mut Reader<'_>,
    block_min_size: usize,
    block_reader: ReadElement<Block>,
) -> Result<BlueprintData<Block>, BlueprintError> {
    Ok(BlueprintData {
        id: reader.u32()?,
        name: reader.string()?,
        painting_plans: read_array(reader, 5, read_painting)?,
        plan: read_array(reader, block_min_size, block_reader)?,
        skill_plan: read_array(reader, 4, read_skill)?,
        skin_plans: read_array(reader, 9, read_skin)?,
        decal_plans: read_array(reader, 52, read_decal)?,
        trumpet_plans: read_array(reader, 8, read_trumpet)?,
    })
}

/// Game4636 `s_stage_record_tank`: one complete scalar-id `blueprint_data`.
pub fn decode_stage_record(payload: &[u8]) -> Result<BlueprintData, BlueprintError> {
    let mut reader = Reader::new(payload);
    let plan = read_blueprint(&mut reader, 14, read_block)?;
    reader.finish()?;
    Ok(plan)
}

/// Game3000 `s_save_tank`: the same blueprint body followed by `close_panel`.
pub fn decode_save_tank(payload: &[u8]) -> Result<(BlueprintData, u8), BlueprintError> {
    let mut reader = Reader::new(payload);
    let plan = read_blueprint(&mut reader, 14, read_block)?;
    let close_panel = reader.u8()?;
    reader.finish()?;
    Ok((plan, close_panel))
}

/// Game3005 `s_close_without_save`: one complete scalar-id `blueprint_data`
/// with no tail byte. The body is discarded after validation.
pub fn decode_close_without_save(payload: &[u8]) -> Result<BlueprintData, BlueprintError> {
    decode_stage_record(payload)
}

pub fn decode_save_blueprint(payload: &[u8]) -> Result<SaveBlueprintRequest, BlueprintError> {
    let mut reader = Reader::new(payload);
    let request = SaveBlueprintRequest {
        blueprint: read_blueprint(&mut reader, 14, read_block)?,
        is_save_other: reader.u8()?,
        from_guid: reader.u64()?,
        use_mould_id: reader.u32()?,
    };
    reader.finish()?;
    Ok(request)
}

pub fn decode_static_blueprint(payload: &[u8]) -> Result<StaticBlueprintData, BlueprintError> {
    let mut reader = Reader::new(payload);
    let plan = read_blueprint(&mut reader, 6, read_static_block)?;
    reader.finish()?;
    Ok(plan)
}


