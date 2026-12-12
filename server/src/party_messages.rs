//! Original party-editor message layouts.
//!
                                                                     //! Game2163 `c_sync_my_partys`, Game2164 `c_party_detail`,
//! Game2173 `c_sync_party_setting` and Game2182
//! `c_sync_party_setting_blueprint`. Uplink decoders cover the editor
//! lifecycle: Game3210 `s_create_party`, Game3200 `s_enter_party_editor`,
//! Game3202 `s_req_party_detail`, Game3212 `s_save_party_blueprint`,
//! Game3222 `s_party_test_drive` and Game3224 `s_save_party`.
//!
//! All scalars are big-endian, arrays use a ULEB32 element count, and strings
//! are the native ULEB (strlen + 1) payload with a trailing NUL. Nested
//! `party_data` and `circuit_item_data` keep the schema field order.

use crate::fields::{self, FieldError};
use crate::party::{CircuitBlock, PartyItem, PartyRecord};
use crate::wire;

/// `party_data`, including its nested `circuit_item_data[]`.
#[derive(Clone, Debug, PartialEq)]
pub struct PartyData {
    pub party_id: u64,
    pub removed: u8,
    pub player_id: u64,
    pub desc: String,
    pub introduction: String,
    pub share_id: u64,
    pub if_uploaded: u8,
    pub related_uploaded: u64,
    pub common_config: String,
    pub game_type_config: String,
    pub items: Vec<PartyItem>,
    pub cover_picture_path: String,
}

impl PartyData {
    /// Projects a stored party into the Game2164 body. `desc` is the native
    /// client-visible party name, so a record keeps both fields synchronized.
    pub fn from_record(record: &PartyRecord) -> Self {
        Self {
            party_id: record.party_id,
            removed: 0,
            player_id: record.owner,
            desc: record.desc.clone(),
            introduction: record.introduction.clone(),
            share_id: 0,
            if_uploaded: 0,
            related_uploaded: 0,
            common_config: record.common_config.clone(),
            game_type_config: record.game_type_config.clone(),
            items: record.items.clone(),
            cover_picture_path: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateParty {
    pub editor_match_type: u32,
    pub scene_type: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnterPartyEditor {
    pub party_id: u64,
    pub editor_match_type: u32,
    pub scene_type: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateEditorBlock {
    pub block_info: CircuitBlock,
    pub axial: [f32; 3],
    pub num: u16,
    pub custom_data: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateEditorItem {
    pub item_info: PartyItem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveParty {
    pub name: String,
    pub introduction: String,
    pub common_config: String,
    pub game_type_config: String,
    pub auto: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavePartyBlueprint {
    pub team_id: u32,
    pub select_blueprint_list: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartyTestDrive {
    pub party_id: u64,
    pub match_type: u32,
    pub scene_type: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartyMessageError {
    Truncated { field: &'static str },
    TrailingBytes,
    InvalidUtf8 { field: &'static str },
    CountTooLarge { field: &'static str },
}

impl std::fmt::Display for PartyMessageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated { field } => write!(formatter, "payload ended while reading {field}"),
            Self::TrailingBytes => formatter.write_str("payload has trailing bytes"),
            Self::InvalidUtf8 { field } => write!(formatter, "{field} is not valid UTF-8"),
            Self::CountTooLarge { field } => {
                write!(
                    formatter,
                    "{field} declares more elements than the payload holds"
                )
            }
        }
    }
}

impl std::error::Error for PartyMessageError {}

fn message_id(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("party message ids are non-zero")
}

fn encode_u64_array(out: &mut Vec<u8>, values: &[u64]) {
    out.extend(fields::encode_uleb32(values.len()));
    for value in values {
        out.extend(fields::encode_u64(*value));
    }
}

fn encode_item(out: &mut Vec<u8>, item: &PartyItem) -> Result<(), FieldError> {
    out.extend(fields::encode_u32(item.type_id));
    out.extend(fields::encode_rotation(item.rot));
    out.extend(fields::encode_vector3(item.pos));
    out.extend(fields::encode_string(item.custom_data.as_bytes())?);
    Ok(())
}

/// Game2163 `c_sync_my_partys { local_partys:uint64[], uploaded_partys:uint64[] }`.
pub fn encode_sync_my_partys(local_partys: &[u64], uploaded_partys: &[u64]) -> Vec<u8> {
    let mut out = message_id(2163);
    encode_u64_array(&mut out, local_partys);
    encode_u64_array(&mut out, uploaded_partys);
    out
}

/// Game2164 `c_party_detail { data:party_data }`.
pub fn encode_party_detail(data: &PartyData) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(2164);
    out.extend(fields::encode_u64(data.party_id));
    out.push(data.removed);
    out.extend(fields::encode_u64(data.player_id));
    out.extend(fields::encode_string(data.desc.as_bytes())?);
    out.extend(fields::encode_string(data.introduction.as_bytes())?);
    out.extend(fields::encode_u64(data.share_id));
    out.push(data.if_uploaded);
    out.extend(fields::encode_u64(data.related_uploaded));
    out.extend(fields::encode_string(data.common_config.as_bytes())?);
    out.extend(fields::encode_string(data.game_type_config.as_bytes())?);
    out.extend(fields::encode_uleb32(data.items.len()));
    for item in &data.items {
        encode_item(&mut out, item)?;
    }
    out.extend(fields::encode_string(data.cover_picture_path.as_bytes())?);
    Ok(out)
}

/// Game2173 `c_sync_party_setting`.
pub fn encode_sync_party_setting(
    party_name: &str,
    party_introduction: &str,
    party_id: u64,
    party_game_mode: u8,
    common_config: &str,
    game_type_config: &str,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(2173);
    out.extend(fields::encode_string(party_name.as_bytes())?);
    out.extend(fields::encode_string(party_introduction.as_bytes())?);
    out.extend(fields::encode_u64(party_id));
    out.push(party_game_mode);
    out.extend(fields::encode_string(common_config.as_bytes())?);
    out.extend(fields::encode_string(game_type_config.as_bytes())?);
    Ok(out)
}

/// Game2182 `c_sync_party_setting_blueprint { select_blueprint:string }`.
pub fn encode_sync_party_setting_blueprint(select_blueprint: &str) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(2182);
    out.extend(fields::encode_string(select_blueprint.as_bytes())?);
    Ok(out)
}

fn encode_block_info(out: &mut Vec<u8>, block: &CircuitBlock) {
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

/// Game1690 `c_create_circuit_block { block_guid, block_info }`.
pub fn encode_create_circuit_block(block: &CircuitBlock) -> Vec<u8> {
    let mut out = message_id(1690);
    out.extend(fields::encode_u64(block.guid));
    encode_block_info(&mut out, block);
    out
}

/// Game1691 `c_sync_circuit_blocks { block_infos[], block_infos_compressed[] }`.
///
/// The native handler uses the uncompressed array when expansion of the
/// compressed array is empty (`skill_circuit_builder.sync_circuit_blocks`).
/// Keeping that array avoids losing irregular or multi-layer cell shapes.
pub fn encode_sync_circuit_blocks(blocks: &[CircuitBlock]) -> Vec<u8> {
    let mut out = message_id(1691);
    out.extend(fields::encode_uleb32(blocks.len()));
    for block in blocks {
        encode_block_info(&mut out, block);
    }
    out.extend(fields::encode_uleb32(0));
    out
}

/// Game1695 `c_circuit_detail { data:circuit_data }` for a party editor.
pub fn encode_circuit_detail(record: &PartyRecord) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1695);
    out.extend(fields::encode_u64(record.party_id));
    out.push(0);
    out.extend(fields::encode_u64(record.owner));
    out.extend(fields::encode_string(record.desc.as_bytes())?);
    out.extend(fields::encode_u64(0));
    out.push(0);
    out.extend(fields::encode_u64(0));
    out.extend(fields::encode_u64(0));
    out.extend(fields::encode_u64(record.updated_at));
    out.push(0);
    out.push(0);
    out.extend(fields::encode_uleb32(record.blocks.len()));
    for block in &record.blocks {
        encode_block_info(&mut out, block);
    }
    out.extend(fields::encode_uleb32(0));
    out.extend(fields::encode_uleb32(record.items.len()));
    for item in &record.items {
        encode_item(&mut out, item)?;
    }
    Ok(out)
}

/// Game1702 `c_create_circuit_item { guid, item_info }`.
pub fn encode_create_circuit_item(item: &PartyItem) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1702);
    out.extend(fields::encode_u64(item.guid));
    encode_item(&mut out, item)?;
    Ok(out)
}

/// Game1703 `c_sync_editor_items { guids[], item_infos[] }`.
pub fn encode_sync_editor_items(items: &[PartyItem]) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1703);
    out.extend(fields::encode_uleb32(items.len()));
    for item in items {
        out.extend(fields::encode_u64(item.guid));
    }
    out.extend(fields::encode_uleb32(items.len()));
    for item in items {
        encode_item(&mut out, item)?;
    }
    Ok(out)
}

struct Reader<'a> {
    input: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input }
    }

    fn u8(&mut self, field: &'static str) -> Result<u8, PartyMessageError> {
        let (value, used) =
            fields::read_u8(self.input).ok_or(PartyMessageError::Truncated { field })?;
        self.input = &self.input[used..];
        Ok(value)
    }

    fn f32(&mut self, field: &'static str) -> Result<f32, PartyMessageError> {
        let (value, used) =
            fields::read_f32(self.input).ok_or(PartyMessageError::Truncated { field })?;
        self.input = &self.input[used..];
        Ok(value)
    }

    fn u16(&mut self, field: &'static str) -> Result<u16, PartyMessageError> {
        let (value, used) =
            fields::read_u16(self.input).ok_or(PartyMessageError::Truncated { field })?;
        self.input = &self.input[used..];
        Ok(value)
    }

    fn u32(&mut self, field: &'static str) -> Result<u32, PartyMessageError> {
        let (value, used) =
            fields::read_u32(self.input).ok_or(PartyMessageError::Truncated { field })?;
        self.input = &self.input[used..];
        Ok(value)
    }

    fn u64(&mut self, field: &'static str) -> Result<u64, PartyMessageError> {
        let (value, used) =
            fields::read_u64(self.input).ok_or(PartyMessageError::Truncated { field })?;
        self.input = &self.input[used..];
        Ok(value)
    }

    fn i16(&mut self, field: &'static str) -> Result<i16, PartyMessageError> {
        let (value, used) =
            fields::read_i16(self.input).ok_or(PartyMessageError::Truncated { field })?;
        self.input = &self.input[used..];
        Ok(value)
    }

    fn vector3(&mut self, field: &'static str) -> Result<[f32; 3], PartyMessageError> {
        Ok([self.f32(field)?, self.f32(field)?, self.f32(field)?])
    }

    fn rotation(&mut self, field: &'static str) -> Result<[f32; 4], PartyMessageError> {
        Ok([
            self.f32(field)?,
            self.f32(field)?,
            self.f32(field)?,
            self.f32(field)?,
        ])
    }

    fn i16s(&mut self, field: &'static str) -> Result<Vec<i16>, PartyMessageError> {
        let count = self.count(field, 2)?;
        (0..count).map(|_| self.i16(field)).collect()
    }

    fn string(&mut self, field: &'static str) -> Result<String, PartyMessageError> {
        let (value, used) =
            fields::read_string(self.input).ok_or(PartyMessageError::Truncated { field })?;
        self.input = &self.input[used..];
        String::from_utf8(value).map_err(|_| PartyMessageError::InvalidUtf8 { field })
    }

    fn count(
        &mut self,
        field: &'static str,
        minimum_size: usize,
    ) -> Result<usize, PartyMessageError> {
        let (count, used) =
            fields::decode_uleb32(self.input).ok_or(PartyMessageError::Truncated { field })?;
        self.input = &self.input[used..];
        if count > self.input.len() / minimum_size {
            return Err(PartyMessageError::CountTooLarge { field });
        }
        Ok(count)
    }

    fn finish(self) -> Result<(), PartyMessageError> {
        if self.input.is_empty() {
            Ok(())
        } else {
            Err(PartyMessageError::TrailingBytes)
        }
    }
}

fn decode_u32_array(
    reader: &mut Reader<'_>,
    field: &'static str,
) -> Result<Vec<u32>, PartyMessageError> {
    let count = reader.count(field, 4)?;
    (0..count).map(|_| reader.u32(field)).collect()
}

/// Game3210 `s_create_party { editor_match_type:uint32, scene_type:uint32 }`.
pub fn decode_create_party(payload: &[u8]) -> Result<CreateParty, PartyMessageError> {
    let mut reader = Reader::new(payload);
    let request = CreateParty {
        editor_match_type: reader.u32("editor_match_type")?,
        scene_type: reader.u32("scene_type")?,
    };
    reader.finish()?;
    Ok(request)
}

/// Game3200 `s_enter_party_editor`.
pub fn decode_enter_party_editor(payload: &[u8]) -> Result<EnterPartyEditor, PartyMessageError> {
    let mut reader = Reader::new(payload);
    let request = EnterPartyEditor {
        party_id: reader.u64("party_id")?,
        editor_match_type: reader.u32("editor_match_type")?,
        scene_type: reader.u32("scene_type")?,
    };
    reader.finish()?;
    Ok(request)
}

/// Game3202 `s_req_party_detail { party_id:uint64 }`.
pub fn decode_req_party_detail(payload: &[u8]) -> Result<u64, PartyMessageError> {
    let mut reader = Reader::new(payload);
    let party_id = reader.u64("party_id")?;
    reader.finish()?;
    Ok(party_id)
}

/// Game3212 `s_save_party_blueprint { team_id:uint32, select_blueprint_list:uint32[] }`.
pub fn decode_save_party_blueprint(
    payload: &[u8],
) -> Result<SavePartyBlueprint, PartyMessageError> {
    let mut reader = Reader::new(payload);
    let request = SavePartyBlueprint {
        team_id: reader.u32("team_id")?,
        select_blueprint_list: decode_u32_array(&mut reader, "select_blueprint_list")?,
    };
    reader.finish()?;
    Ok(request)
}

/// Game3222 `s_party_test_drive { party_id:uint64, match_type:uint32, scene_type:uint32 }`.
pub fn decode_party_test_drive(payload: &[u8]) -> Result<PartyTestDrive, PartyMessageError> {
    let mut reader = Reader::new(payload);
    let request = PartyTestDrive {
        party_id: reader.u64("party_id")?,
        match_type: reader.u32("match_type")?,
        scene_type: reader.u32("scene_type")?,
    };
    reader.finish()?;
    Ok(request)
}

/// Game3224 `s_save_party`.
pub fn decode_save_party(payload: &[u8]) -> Result<SaveParty, PartyMessageError> {
    let mut reader = Reader::new(payload);
    let request = SaveParty {
        name: reader.string("party_name")?,
        introduction: reader.string("party_introduction")?,
        common_config: reader.string("common_config")?,
        game_type_config: reader.string("game_type_config")?,
        auto: reader.u8("auto")?,
    };
    reader.finish()?;
    Ok(request)
}

/// Game3100 `s_create_editor_block`.
pub fn decode_create_editor_block(payload: &[u8]) -> Result<CreateEditorBlock, PartyMessageError> {
    let mut reader = Reader::new(payload);
    let block_info = CircuitBlock {
        guid: 0,
        type_id: reader.u32("type_id")?,
        rot: reader.u8("rot")?,
        local_pos: reader.vector3("local_pos")?,
        cells_x: reader.i16s("cells_x")?,
        cells_y: reader.i16s("cells_y")?,
        cells_z: reader.i16s("cells_z")?,
    };
    let axial = reader.vector3("axial")?;
    let num = reader.u16("num")?;
    let custom_data = reader.string("custom_data")?;
    reader.finish()?;
    Ok(CreateEditorBlock {
        block_info,
        axial,
        num,
        custom_data,
    })
}

/// Game3114 `s_create_editor_item`.
pub fn decode_create_editor_item(payload: &[u8]) -> Result<CreateEditorItem, PartyMessageError> {
    let mut reader = Reader::new(payload);
    let item_info = PartyItem {
        guid: 0,
        type_id: reader.u32("type_id")?,
        rot: reader.rotation("rot")?,
        pos: reader.vector3("pos")?,
        custom_data: reader.string("custom_data")?,
    };
    reader.finish()?;
    Ok(CreateEditorItem { item_info })
}


