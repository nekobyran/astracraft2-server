//! Party/creative free-build map sessions.
//!
//! The native client sends Game5000 `s_create_build_block` and expects the
//! server to echo Game1620 `c_create_build_block` to every scene member. The
//! recovered client scripts do not contain a delete request, so this module
//! exposes removal by GUID/coordinate for the server-side session and tests;
//! Game1622 remains the broadcast body when a removal is settled.

use std::collections::BTreeMap;

/// Match rows whose scene is the party/creative builder: 300 and 301 are the
/// multiplayer creative rows. 3015 keeps its own builder state machine and is
/// intentionally not folded into this free-build session.
pub const CREATIVE_MATCH_TYPES: [u16; 2] = [300, 301];

/// One scene cannot hold more blocks than the native builder accepts.
pub const MAX_BLOCKS: usize = 4096;

const FORMAT_VERSION: u8 = 1;
const BLOCK_BYTES: usize = 8 + 12 + 16 + 1 + 8;

pub fn is_creative_match(match_type: u16) -> bool {
    CREATIVE_MATCH_TYPES.contains(&match_type)
}

/// A placed builder block exactly as Game1620 carries it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BuildBlock {
    pub guid: u64,
    pub coord: [f32; 3],
    pub rotation: [f32; 4],
    pub block_type: u8,
    pub owner: u64,
}

impl BuildBlock {
    /// The native client derives `block_hash` with `IntVector.hash_code()`.
    /// Builder coords are integer grid cells; reuse the recovered grid packing
    /// when the cell fits its ten-bit lanes, otherwise fall back to zero. The
    /// entity removal still keys on `guid`, so a hash miss only leaves the
    /// client-side collider registry stale.
    pub fn block_hash(&self) -> u32 {
        let Some(cell) = cell_key(self.coord) else {
            return 0;
        };
        if cell.iter().any(|value| !(-512..=511).contains(value)) {
            return 0;
        }
        crate::arena::combat::grid_position_key([cell[0] as i16, cell[1] as i16, cell[2] as i16])
    }
}

fn cell_key(coord: [f32; 3]) -> Option<[i32; 3]> {
    if !coord.iter().all(|value| value.is_finite()) {
        return None;
    }
    let mut key = [0i32; 3];
    for (slot, value) in key.iter_mut().zip(coord) {
        *slot = value.round() as i32;
    }
    Some(key)
}

fn valid_block(block: &BuildBlock) -> bool {
    block.block_type <= 2
        && cell_key(block.coord).is_some()
        && block.rotation.iter().all(|value| value.is_finite())
}

/// The partial map held by one live arena room.
pub struct BuildSession {
    scene_id: u64,
    map_name: Option<String>,
    blocks: BTreeMap<u64, BuildBlock>,
    cells: BTreeMap<[i32; 3], u64>,
    next_guid: u64,
}

impl BuildSession {
    pub fn empty(scene_id: u64) -> Self {
        Self {
            scene_id,
            map_name: None,
            blocks: BTreeMap::new(),
            cells: BTreeMap::new(),
            next_guid: 1,
        }
    }

    pub fn restore(scene_id: u64, map_name: Option<String>, blocks: Vec<BuildBlock>) -> Self {
        let mut session = Self::empty(scene_id);
        session.map_name = map_name;
        for mut block in blocks {
            if !valid_block(&block) {
                continue;
            }
            let Some(cell) = cell_key(block.coord) else {
                continue;
            };
            if session.blocks.contains_key(&block.guid) || session.cells.contains_key(&cell) {
                continue;
            }
            if block.guid == 0 {
                block.guid = session.next_guid;
            }
            session.next_guid = session.next_guid.max(block.guid + 1);
            session.cells.insert(cell, block.guid);
            session.blocks.insert(block.guid, block);
        }
        session
    }

    pub fn scene_id(&self) -> u64 {
        self.scene_id
    }

    pub fn map_name(&self) -> Option<&str> {
        self.map_name.as_deref()
    }

    pub fn set_map_name(&mut self, name: Option<String>) {
        self.map_name = name;
    }

    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Blocks in GUID order: deterministic for persistence and for the full
    /// Game1620 replay a newcomer receives.
    pub fn blocks(&self) -> Vec<BuildBlock> {
        self.blocks.values().copied().collect()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &BuildBlock> {
        self.blocks.values()
    }

    /// Returns the newly placed block, or `None` when the cell is occupied or
    /// the request is invalid. Callers broadcast only on `Some`, so one cell
    /// can never produce two Game1620 bodies.
    pub fn place(
        &mut self,
        coord: [f32; 3],
        rotation: [f32; 4],
        block_type: u8,
        owner: u64,
    ) -> Option<BuildBlock> {
        if block_type > 2 || self.blocks.len() >= MAX_BLOCKS {
            return None;
        }
        let cell = cell_key(coord)?;
        if self.cells.contains_key(&cell) {
            return None;
        }
        let block = BuildBlock {
            guid: self.next_guid,
            coord,
            rotation,
            block_type,
            owner,
        };
        if !valid_block(&block) {
            return None;
        }
        self.next_guid = self.next_guid.wrapping_add(1).max(1);
        self.cells.insert(cell, block.guid);
        self.blocks.insert(block.guid, block);
        Some(block)
    }

    pub fn remove_guid(&mut self, guid: u64) -> Option<BuildBlock> {
        let block = self.blocks.remove(&guid)?;
        if let Some(cell) = cell_key(block.coord) {
            self.cells.remove(&cell);
        }
        Some(block)
    }

    pub fn remove_coord(&mut self, coord: [f32; 3]) -> Option<BuildBlock> {
        let cell = cell_key(coord)?;
        let guid = *self.cells.get(&cell)?;
        self.remove_guid(guid)
    }

    /// `version:u8`, `count:u32`, then fixed-size block records in GUID order.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + self.blocks.len() * BLOCK_BYTES);
        out.push(FORMAT_VERSION);
        out.extend((self.blocks.len() as u32).to_le_bytes());
        for block in self.blocks.values() {
            out.extend(block.guid.to_le_bytes());
            for value in block.coord {
                out.extend(value.to_le_bytes());
            }
            for value in block.rotation {
                out.extend(value.to_le_bytes());
            }
            out.push(block.block_type);
            out.extend(block.owner.to_le_bytes());
        }
        out
    }
}

/// Decode a map BLOB. A malformed or oversized blob is rejected instead of
/// being silently turned into a different map.
pub fn decode_blocks(blob: &[u8]) -> Result<Vec<BuildBlock>, ()> {
    if blob.len() < 5 || blob[0] != FORMAT_VERSION {
        return Err(());
    }
    let count = u32::from_le_bytes(blob[1..5].try_into().map_err(|_| ())?) as usize;
    if count > MAX_BLOCKS || blob.len() != 5 + count * BLOCK_BYTES {
        return Err(());
    }
    let mut blocks = Vec::with_capacity(count);
    let mut offset = 5;
    for _ in 0..count {
        let guid = u64::from_le_bytes(blob[offset..offset + 8].try_into().map_err(|_| ())?);
        offset += 8;
        let mut coord = [0f32; 3];
        for value in &mut coord {
            *value = f32::from_le_bytes(blob[offset..offset + 4].try_into().map_err(|_| ())?);
            offset += 4;
        }
        let mut rotation = [0f32; 4];
        for value in &mut rotation {
            *value = f32::from_le_bytes(blob[offset..offset + 4].try_into().map_err(|_| ())?);
            offset += 4;
        }
        let block_type = blob[offset];
        offset += 1;
        let owner = u64::from_le_bytes(blob[offset..offset + 8].try_into().map_err(|_| ())?);
        offset += 8;
        let block = BuildBlock {
            guid,
            coord,
            rotation,
            block_type,
            owner,
        };
        if block.guid == 0 || !valid_block(&block) {
            return Err(());
        }
        blocks.push(block);
    }
    Ok(blocks)
}

/// Party names are owner-scoped keys. Empty, oversized and control-character
/// names are rejected instead of being written as an unmatchable row.
pub fn normalize_map_name(raw: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(raw).ok()?.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return None;
    }
    Some(name.to_owned())
}


