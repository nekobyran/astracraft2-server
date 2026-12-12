//! In-memory party records for the original party editor lifecycle.
//!
//! This module owns only the data model. Persistence stays in `players.rs`
//! (the party table is added by a later change), and wire layouts live in
//! `party_messages.rs`. IDs are allocated deterministically from one so the
//! same create sequence produces the same records in tests and fresh servers.

use std::collections::BTreeMap;
use std::fmt;

use crate::fields;

/// The client limits the editable party name to fourteen characters
/// (`MAX_DESC_LEN = 14` in `party_detail_panel.nxs`).
pub const MAX_PARTY_NAME_CHARS: usize = 14;
/// `party_data.desc` mirrors the editable party name on the native client.
pub const MAX_PARTY_DESC_CHARS: usize = 14;
/// The client limits the editable introduction to eighteen characters
/// (`MAX_INTRODUCTION_LEN = 18` in `party_detail_panel.nxs`).
pub const MAX_PARTY_INTRODUCTION_CHARS: usize = 18;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartyError {
    NotFound,
    NameTooLong,
    DescTooLong,
    IntroductionTooLong,
    InvalidItemType,
    NonFiniteItemTransform,
    InvalidBlockType,
    InvalidBlockCells,
    DuplicateGuid,
}

impl fmt::Display for PartyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "party id does not exist",
            Self::NameTooLong => "party name exceeds the native fourteen-character limit",
            Self::DescTooLong => "party desc exceeds the native fourteen-character limit",
            Self::IntroductionTooLong => {
                "party introduction exceeds the native eighteen-character limit"
            }
            Self::InvalidItemType => "party item type_id must not be zero",
            Self::NonFiniteItemTransform => "party item transform contains a non-finite value",
            Self::InvalidBlockType => "circuit block type_id must not be zero",
            Self::InvalidBlockCells => "circuit block cells must be non-empty and equally sized",
            Self::DuplicateGuid => "circuit guid already exists",
        })
    }
}

impl std::error::Error for PartyError {}

/// One `circuit_item_data` entry stored with a party. `guid` is the server
/// identifier carried by Game1702/Game1703; Game2164 projects the same item
/// without the helper field.
#[derive(Clone, Debug, PartialEq)]
pub struct PartyItem {
    pub guid: u64,
    pub type_id: u32,
    pub rot: [f32; 4],
    pub pos: [f32; 3],
    pub custom_data: String,
}

impl PartyItem {
    pub fn validate(&self) -> Result<(), PartyError> {
        if self.type_id == 0 {
            return Err(PartyError::InvalidItemType);
        }
        if !self
            .rot
            .iter()
            .chain(self.pos.iter())
            .all(|value| value.is_finite())
        {
            return Err(PartyError::NonFiniteItemTransform);
        }
        Ok(())
    }
}

/// One `circuit_block_data` entry. The three cell arrays are zipped by the
/// native `circuit_utils.create_circuit_block` helper, so they must stay the
/// same length.
#[derive(Clone, Debug, PartialEq)]
pub struct CircuitBlock {
    pub guid: u64,
    pub type_id: u32,
    pub rot: u8,
    pub local_pos: [f32; 3],
    pub cells_x: Vec<i16>,
    pub cells_y: Vec<i16>,
    pub cells_z: Vec<i16>,
}

impl CircuitBlock {
    pub fn validate(&self) -> Result<(), PartyError> {
        if self.type_id == 0 {
            return Err(PartyError::InvalidBlockType);
        }
        if self.cells_x.is_empty()
            || self.cells_x.len() != self.cells_y.len()
            || self.cells_x.len() != self.cells_z.len()
        {
            return Err(PartyError::InvalidBlockCells);
        }
        if !self.local_pos.iter().all(|value| value.is_finite()) {
            return Err(PartyError::NonFiniteItemTransform);
        }
        Ok(())
    }

    /// Bounds used by the compressed `circuit_block_group` form: one AABB per
    /// block placed from the editor preview.
    pub fn cell_bounds(&self) -> Option<([i16; 3], [i16; 3])> {
        let min_x = *self.cells_x.iter().min()?;
        let max_x = *self.cells_x.iter().max()?;
        let min_y = *self.cells_y.iter().min()?;
        let max_y = *self.cells_y.iter().max()?;
        let min_z = *self.cells_z.iter().min()?;
        let max_z = *self.cells_z.iter().max()?;
        Some(([min_x, min_y, min_z], [max_x, max_y, max_z]))
    }
}

/// One editor party. `name` and `desc` carry the same client-visible name:
/// `c_sync_party_setting.party_name` and `party_data.desc` respectively.
#[derive(Clone, Debug, PartialEq)]
pub struct PartyRecord {
    pub party_id: u64,
    pub owner: u64,
    pub name: String,
    pub desc: String,
    pub introduction: String,
    pub common_config: String,
    pub game_type_config: String,
    pub editor_match_type: u32,
    pub scene_type: u32,
    pub blocks: Vec<CircuitBlock>,
    pub items: Vec<PartyItem>,
    pub updated_at: u64,
}

/// Editor content kept together with one party record.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PartyCircuit {
    pub blocks: Vec<CircuitBlock>,
    pub items: Vec<PartyItem>,
}

impl PartyCircuit {
    pub fn from_record(record: &PartyRecord) -> Self {
        Self {
            blocks: record.blocks.clone(),
            items: record.items.clone(),
        }
    }

    pub fn apply_to(&self, record: &mut PartyRecord) {
        record.blocks = self.blocks.clone();
        record.items = self.items.clone();
    }

    pub fn next_guid(&self) -> u64 {
        self.blocks
            .iter()
            .map(|block| block.guid)
            .chain(self.items.iter().map(|item| item.guid))
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    pub fn add_block(&mut self, block: CircuitBlock) -> Result<(), PartyError> {
        block.validate()?;
        if self
            .blocks
            .iter()
            .any(|existing| existing.guid == block.guid)
        {
            return Err(PartyError::DuplicateGuid);
        }
        self.blocks.push(block);
        Ok(())
    }

    pub fn remove_block(&mut self, guid: u64) -> Option<CircuitBlock> {
        let index = self.blocks.iter().position(|block| block.guid == guid)?;
        Some(self.blocks.remove(index))
    }

    pub fn add_item(&mut self, item: PartyItem) -> Result<(), PartyError> {
        item.validate()?;
        if self.items.iter().any(|existing| existing.guid == item.guid) {
            return Err(PartyError::DuplicateGuid);
        }
        self.items.push(item);
        Ok(())
    }

    pub fn remove_item(&mut self, guid: u64) -> Option<PartyItem> {
        let index = self.items.iter().position(|item| item.guid == guid)?;
        Some(self.items.remove(index))
    }

    pub fn encode_blocks(blocks: &[CircuitBlock]) -> Vec<u8> {
        let mut out = fields::encode_uleb32(blocks.len());
        for block in blocks {
            out.extend(fields::encode_u64(block.guid));
            out.extend(fields::encode_u32(block.type_id));
            out.push(block.rot);
            out.extend(fields::encode_vector3(block.local_pos));
            out.extend(fields::encode_uleb32(block.cells_x.len()));
            for value in &block.cells_x {
                out.extend(fields::encode_i16(*value));
            }
            out.extend(fields::encode_uleb32(block.cells_y.len()));
            for value in &block.cells_y {
                out.extend(fields::encode_i16(*value));
            }
            out.extend(fields::encode_uleb32(block.cells_z.len()));
            for value in &block.cells_z {
                out.extend(fields::encode_i16(*value));
            }
        }
        out
    }

    pub fn decode_blocks(input: &[u8]) -> Option<Vec<CircuitBlock>> {
        let mut cursor = Cursor::new(input);
        let count = cursor.count()?;
        let mut blocks = Vec::new();
        for _ in 0..count {
            let guid = cursor.u64()?;
            let type_id = cursor.u32()?;
            let rot = cursor.u8()?;
            let local_pos = cursor.vector3()?;
            let cells_x = cursor.i16s()?;
            let cells_y = cursor.i16s()?;
            let cells_z = cursor.i16s()?;
            let block = CircuitBlock {
                guid,
                type_id,
                rot,
                local_pos,
                cells_x,
                cells_y,
                cells_z,
            };
            block.validate().ok()?;
            blocks.push(block);
        }
        cursor.finish()?;
        Some(blocks)
    }

    pub fn encode_items(items: &[PartyItem]) -> Vec<u8> {
        let mut out = fields::encode_uleb32(items.len());
        for item in items {
            out.extend(fields::encode_u64(item.guid));
            out.extend(fields::encode_u32(item.type_id));
            out.extend(fields::encode_rotation(item.rot));
            out.extend(fields::encode_vector3(item.pos));
            out.extend(
                fields::encode_string(item.custom_data.as_bytes())
                    .expect("party item custom_data is a valid native string"),
            );
        }
        out
    }

    pub fn decode_items(input: &[u8]) -> Option<Vec<PartyItem>> {
        let mut cursor = Cursor::new(input);
        let count = cursor.count()?;
        let mut items = Vec::new();
        for _ in 0..count {
            let guid = cursor.u64()?;
            let type_id = cursor.u32()?;
            let rot = cursor.rotation()?;
            let pos = cursor.vector3()?;
            let custom_data = cursor.string()?;
            let item = PartyItem {
                guid,
                type_id,
                rot,
                pos,
                custom_data,
            };
            item.validate().ok()?;
            items.push(item);
        }
        cursor.finish()?;
        Some(items)
    }
}

struct Cursor<'a> {
    input: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input }
    }

    fn take(&mut self, size: usize) -> Option<&'a [u8]> {
        if size > self.input.len() {
            return None;
        }
        let (head, tail) = self.input.split_at(size);
        self.input = tail;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        let (value, used) = fields::read_u32(self.input)?;
        self.input = &self.input[used..];
        Some(value)
    }

    fn u64(&mut self) -> Option<u64> {
        let (value, used) = fields::read_u64(self.input)?;
        self.input = &self.input[used..];
        Some(value)
    }

    fn i16(&mut self) -> Option<i16> {
        let (value, used) = fields::read_i16(self.input)?;
        self.input = &self.input[used..];
        Some(value)
    }

    fn f32(&mut self) -> Option<f32> {
        let (value, used) = fields::read_f32(self.input)?;
        self.input = &self.input[used..];
        Some(value)
    }

    fn count(&mut self) -> Option<usize> {
        let (value, used) = fields::decode_uleb32(self.input)?;
        self.input = &self.input[used..];
        Some(value)
    }

    fn vector3(&mut self) -> Option<[f32; 3]> {
        Some([self.f32()?, self.f32()?, self.f32()?])
    }

    fn rotation(&mut self) -> Option<[f32; 4]> {
        Some([self.f32()?, self.f32()?, self.f32()?, self.f32()?])
    }

    fn i16s(&mut self) -> Option<Vec<i16>> {
        let count = self.count()?;
        (0..count).map(|_| self.i16()).collect()
    }

    fn string(&mut self) -> Option<String> {
        let (bytes, used) = fields::read_string(self.input)?;
        self.input = &self.input[used..];
        String::from_utf8(bytes).ok()
    }

    fn finish(self) -> Option<()> {
        self.input.is_empty().then_some(())
    }
}

fn char_limit(value: &str) -> usize {
    value.chars().count()
}

fn validate_name(name: &str) -> Result<(), PartyError> {
    if char_limit(name) > MAX_PARTY_NAME_CHARS {
        return Err(PartyError::NameTooLong);
    }
    Ok(())
}

fn validate_desc(desc: &str) -> Result<(), PartyError> {
    if char_limit(desc) > MAX_PARTY_DESC_CHARS {
        return Err(PartyError::DescTooLong);
    }
    Ok(())
}

fn validate_introduction(introduction: &str) -> Result<(), PartyError> {
    if char_limit(introduction) > MAX_PARTY_INTRODUCTION_CHARS {
        return Err(PartyError::IntroductionTooLong);
    }
    Ok(())
}

/// Deterministic in-memory party table.
#[derive(Debug)]
pub struct PartyStore {
    records: BTreeMap<u64, PartyRecord>,
    next_id: u64,
}

impl Default for PartyStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PartyStore {
    pub fn new() -> Self {
        Self {
            records: BTreeMap::new(),
            next_id: 1,
        }
    }

    /// Creates an empty party whose response is immediately encodable as
    /// Game2163 and Game2164. The client replaces the placeholder name through
    /// Game3224 after the first editor save.
    pub fn create(&mut self, owner: u64, editor_match_type: u32, scene_type: u32) -> PartyRecord {
        let party_id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let name = format!("Party {party_id}");
        let record = PartyRecord {
            party_id,
            owner,
            name: name.clone(),
            desc: name,
            introduction: String::new(),
            common_config: "{}".to_owned(),
            game_type_config: "{}".to_owned(),
            editor_match_type,
            scene_type,
            blocks: Vec::new(),
            items: Vec::new(),
            updated_at: 0,
        };
        self.records.insert(party_id, record.clone());
        record
    }

    pub fn get(&self, party_id: u64) -> Option<&PartyRecord> {
        self.records.get(&party_id)
    }

    pub fn get_mut(&mut self, party_id: u64) -> Option<&mut PartyRecord> {
        self.records.get_mut(&party_id)
    }

    pub fn list_by_owner(&self, owner: u64) -> Vec<&PartyRecord> {
        self.records
            .values()
            .filter(|record| record.owner == owner)
            .collect()
    }

    pub fn remove(&mut self, party_id: u64) -> Option<PartyRecord> {
        self.records.remove(&party_id)
    }

    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    /// Insert a record loaded from storage. The next allocated id never reuses
    /// a persisted party id.
    pub fn insert(&mut self, record: PartyRecord) -> Option<PartyRecord> {
        self.next_id = self.next_id.max(record.party_id.saturating_add(1));
        self.records.insert(record.party_id, record)
    }

    pub fn set_name(&mut self, party_id: u64, name: &str) -> Result<(), PartyError> {
        validate_name(name)?;
        validate_desc(name)?;
        let record = self.get_mut(party_id).ok_or(PartyError::NotFound)?;
        record.name = name.to_owned();
        record.desc = name.to_owned();
        Ok(())
    }

    pub fn set_introduction(
        &mut self,
        party_id: u64,
        introduction: &str,
    ) -> Result<(), PartyError> {
        validate_introduction(introduction)?;
        let record = self.get_mut(party_id).ok_or(PartyError::NotFound)?;
        record.introduction = introduction.to_owned();
        Ok(())
    }

    pub fn set_items(&mut self, party_id: u64, items: Vec<PartyItem>) -> Result<(), PartyError> {
        for item in &items {
            item.validate()?;
        }
        let record = self.get_mut(party_id).ok_or(PartyError::NotFound)?;
        record.items = items;
        Ok(())
    }

    /// Applies Game3224 save fields and records the server timestamp.
    pub fn apply_save(
        &mut self,
        party_id: u64,
        name: &str,
        introduction: &str,
        common_config: &str,
        game_type_config: &str,
        now: u64,
    ) -> Result<(), PartyError> {
        validate_name(name)?;
        validate_desc(name)?;
        validate_introduction(introduction)?;
        let record = self.get_mut(party_id).ok_or(PartyError::NotFound)?;
        record.name = name.to_owned();
        record.desc = name.to_owned();
        record.introduction = introduction.to_owned();
        record.common_config = common_config.to_owned();
        record.game_type_config = game_type_config.to_owned();
        record.updated_at = now;
        Ok(())
    }

    pub fn touch(&mut self, party_id: u64, now: u64) -> Result<(), PartyError> {
        let record = self.get_mut(party_id).ok_or(PartyError::NotFound)?;
        record.updated_at = now;
        Ok(())
    }
}


