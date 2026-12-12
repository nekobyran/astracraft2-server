//! Encoders for the first trial stage (scene type 110) and the single complete
//! `blueprint_data` model they share.
//!
//! `blueprint_data` is `id:uint32`, `name:string` (ULEB strlen+1, bytes, NUL),
//! then six independently counted arrays in IDL order: `painting_plans`,
//! `plan` (`block_data[]`), `skill_plan` (`skill_button[]`), `skin_plans`
//! (`block_skin[]`), `decal_plans` (`decal_data[]`) and `trumpet_plans`
//! (`block_trumpet_data[]`). `blueprint_data_optional_guid` (Game1000) writes
//! the same `block_data.id` as a `uint64[]` instead of a scalar, which is the
//! only difference between the two block layouts.
//!
//! Wire primitives come from `fields` (big-endian scalars, ULEB element
//! counts, native strings) and the message ID from `wire`.

use crate::fields::{self, FieldError};
use crate::wire;

/// Blueprint id of the static 61030 plan.
pub const FIRST_STAGE_BLUEPRINT_ID: u32 = 61_030;
/// Block type of the single core block in that plan.
pub const FIRST_STAGE_BLOCK_TYPE: u32 = 1_001;

/// Caller-defined name for the `source` value of the first-stage tank update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TankUpdateSource {
    Editor1 = 1,
    Init3 = 3,
    Copy6 = 6,
}

impl TankUpdateSource {
    pub fn as_u16(self) -> u16 {
        self as u16
    }
}

/// `painting_data { type_id:uint32, colors:uint32[] }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaintingData {
    pub type_id: u32,
    pub colors: Vec<u32>,
}

/// `block_data { id:uint64, type:uint32, rot:uint8, pos:int16[] }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlueprintBlock {
    pub id: u64,
    pub block_type: u32,
    pub rotation: u8,
    pub position: Vec<i16>,
}

/// `static_block_data` has no scene entity GUID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticBlueprintBlock {
    pub block_type: u32,
    pub rotation: u8,
    pub position: Vec<i16>,
}

/// `skill_button { index:uint8, block_positions:vector3[], btn_props:float[],
/// key_index:uint8 }`: two independent array counts before `key_index`.
#[derive(Clone, Debug, PartialEq)]
pub struct SkillButton {
    pub index: u8,
    pub block_positions: Vec<[f32; 3]>,
    pub btn_props: Vec<f32>,
    pub key_index: u8,
}

/// `block_skin { block_hash_list:uint32[], skin_type:uint32,
/// skin_color:uint32 }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockSkin {
    pub block_hash_list: Vec<u32>,
    pub skin_type: u32,
    pub skin_color: u32,
}

/// `decal_data`: thirteen scalar fields in IDL order, no nested container.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecalData {
    pub index: u32,
    pub type_id: u32,
    pub scale: f32,
    pub pos_x: f32,
    pub pos_y: f32,
    pub pos_z: f32,
    pub rot_x: f32,
    pub rot_y: f32,
    pub rot_z: f32,
    pub rot_w: f32,
    pub block_x: i32,
    pub block_y: i32,
    pub block_z: i32,
}

/// `block_trumpet_data { block_hash:uint32, trumpet_sound_id:uint32 }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockTrumpetData {
    pub block_hash: u32,
    pub trumpet_sound_id: u32,
}

/// One complete `blueprint_data` value.
#[derive(Clone, Debug, PartialEq)]
pub struct BlueprintData<Block = BlueprintBlock> {
    pub id: u32,
    pub name: Vec<u8>,
    pub painting_plans: Vec<PaintingData>,
    pub plan: Vec<Block>,
    pub skill_plan: Vec<SkillButton>,
    pub skin_plans: Vec<BlockSkin>,
    pub decal_plans: Vec<DecalData>,
    pub trumpet_plans: Vec<BlockTrumpetData>,
}

pub type StaticBlueprintData = BlueprintData<StaticBlueprintBlock>;

impl StaticBlueprintData {
    /// Scene GUIDs expire with the scene; garage records preserve each block's
    /// original type, orientation and grid position, together with every plan.
    pub fn from_blueprint(source: &BlueprintData) -> Self {
        Self {
            id: source.id,
            name: source.name.clone(),
            painting_plans: source.painting_plans.clone(),
            plan: source
                .plan
                .iter()
                .map(|block| StaticBlueprintBlock {
                    block_type: block.block_type,
                    rotation: block.rotation,
                    position: block.position.clone(),
                })
                .collect(),
            skill_plan: source.skill_plan.clone(),
            skin_plans: source.skin_plans.clone(),
            decal_plans: source.decal_plans.clone(),
            trumpet_plans: source.trumpet_plans.clone(),
        }
    }
}

impl BlueprintData {
    /// Static 61030 plan: one core block 1001 at the origin, no rotation.
    pub fn stage_core(name: &[u8], block_guid: u64) -> Self {
        Self {
            id: FIRST_STAGE_BLUEPRINT_ID,
            name: name.to_vec(),
            painting_plans: Vec::new(),
            plan: vec![BlueprintBlock {
                id: block_guid,
                block_type: FIRST_STAGE_BLOCK_TYPE,
                rotation: 0,
                position: vec![0, 0, 0],
            }],
            skill_plan: Vec::new(),
            skin_plans: Vec::new(),
            decal_plans: Vec::new(),
            trumpet_plans: Vec::new(),
        }
    }
}

/// One `item` entry of Game423.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemAmount {
    pub type_id: u32,
    pub amount: u16,
}

fn message_id(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("constant original message ID")
}

fn push_count(out: &mut Vec<u8>, count: usize) {
    out.extend(fields::encode_uleb32(count));
}

fn push_block(out: &mut Vec<u8>, block: &BlueprintBlock, optional_guid: bool) {
    if optional_guid {
        out.extend(fields::encode_uleb32(1));
        out.extend(fields::encode_u64(block.id));
    } else {
        out.extend(fields::encode_u64(block.id));
    }
    out.extend(fields::encode_u32(block.block_type));
    out.push(block.rotation);
    push_count(out, block.position.len());
    for value in &block.position {
        out.extend(fields::encode_i16(*value));
    }
}

/// The six arrays share one layout; only the block element encoder differs
/// between scene scalar/optional GUIDs and static garage records.
fn push_blueprint<Block>(
    out: &mut Vec<u8>,
    plan: &BlueprintData<Block>,
    mut encode_block: impl FnMut(&mut Vec<u8>, &Block),
) -> Result<(), FieldError> {
    out.extend(fields::encode_u32(plan.id));
    out.extend(fields::encode_string(&plan.name)?);
    push_count(out, plan.painting_plans.len());
    for painting in &plan.painting_plans {
        out.extend(fields::encode_u32(painting.type_id));
        push_count(out, painting.colors.len());
        for color in &painting.colors {
            out.extend(fields::encode_u32(*color));
        }
    }
    push_count(out, plan.plan.len());
    for block in &plan.plan {
        encode_block(out, block);
    }
    push_count(out, plan.skill_plan.len());
    for skill in &plan.skill_plan {
        out.push(skill.index);
        push_count(out, skill.block_positions.len());
        for position in &skill.block_positions {
            out.extend(fields::encode_vector3(*position));
        }
        push_count(out, skill.btn_props.len());
        for prop in &skill.btn_props {
            out.extend(fields::encode_f32(*prop));
        }
        out.push(skill.key_index);
    }
    push_count(out, plan.skin_plans.len());
    for skin in &plan.skin_plans {
        push_count(out, skin.block_hash_list.len());
        for hash in &skin.block_hash_list {
            out.extend(fields::encode_u32(*hash));
        }
        out.extend(fields::encode_u32(skin.skin_type));
        out.extend(fields::encode_u32(skin.skin_color));
    }
    push_count(out, plan.decal_plans.len());
    for decal in &plan.decal_plans {
        out.extend(fields::encode_u32(decal.index));
        out.extend(fields::encode_u32(decal.type_id));
        for value in [
            decal.scale,
            decal.pos_x,
            decal.pos_y,
            decal.pos_z,
            decal.rot_x,
            decal.rot_y,
            decal.rot_z,
            decal.rot_w,
        ] {
            out.extend(fields::encode_f32(value));
        }
        for value in [decal.block_x, decal.block_y, decal.block_z] {
            out.extend(fields::encode_i32(value));
        }
    }
    push_count(out, plan.trumpet_plans.len());
    for trumpet in &plan.trumpet_plans {
        out.extend(fields::encode_u32(trumpet.block_hash));
        out.extend(fields::encode_u32(trumpet.trumpet_sound_id));
    }
    Ok(())
}

/// Encode one complete scalar-id `blueprint_data` body (`block_data.id` is a
/// single `uint64`): the Game4636 and Game1015 layout.
pub fn encode_blueprint_data(plan: &BlueprintData) -> Result<Vec<u8>, FieldError> {
    let mut out = Vec::new();
    push_blueprint(&mut out, plan, |out, block| push_block(out, block, false))?;
    Ok(out)
}

pub fn encode_blueprint_static_data(plan: &StaticBlueprintData) -> Result<Vec<u8>, FieldError> {
    let mut out = Vec::new();
    push_blueprint(&mut out, plan, |out, block| {
        out.extend(fields::encode_u32(block.block_type));
        out.push(block.rotation);
        push_count(out, block.position.len());
        for value in &block.position {
            out.extend(fields::encode_i16(*value));
        }
    })?;
    Ok(out)
}

/// Game1000 `c_update_tank`; `blueprint_data_optional_guid` carries
/// `block_data_optional_guid`, whose `id` is a `uint64` array.
pub fn encode_update_tank(
    player_id: u64,
    source: TankUpdateSource,
    plan: &BlueprintData,
    mass: f32,
    mass_center: [f32; 3],
    inertia_tensor: [f32; 3],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1000);
    out.extend(fields::encode_u64(player_id));
    out.extend(fields::encode_u16(source.as_u16()));
    push_blueprint(&mut out, plan, |out, block| push_block(out, block, true))?;
    out.extend(fields::encode_f32(mass));
    out.extend(fields::encode_vector3(mass_center));
    out.extend(fields::encode_vector3(inertia_tensor));
    Ok(out)
}

/// Game1015 `c_init_editor_tank`; `blueprint_data` carries scalar
/// `block_data.id` values.
pub fn encode_init_editor_tank(
    if_safe: u8,
    plan: &BlueprintData,
    invalid_block_ids: &[u64],
    is_end: u8,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1015);
    out.push(if_safe);
    out.extend(encode_blueprint_data(plan)?);
    push_count(&mut out, invalid_block_ids.len());
    for value in invalid_block_ids {
        out.extend(fields::encode_u64(*value));
    }
    out.push(is_end);
    Ok(out)
}

/// Game423 `c_item_sync_bag`.
pub fn encode_item_sync_bag(items: &[ItemAmount]) -> Vec<u8> {
    let mut out = message_id(423);
    out.extend(fields::encode_uleb32(items.len()));
    for item in items {
        out.extend(fields::encode_u32(item.type_id));
        out.extend(fields::encode_u16(item.amount));
    }
    out
}

/// Game1160 `c_task_add`.
pub fn encode_task_add(task_id: u32) -> Vec<u8> {
    let mut out = message_id(1160);
    out.extend(fields::encode_u32(task_id));
    out
}

/// Game1161 `c_task_finish`.
pub fn encode_task_finish(task_id: u32) -> Vec<u8> {
    let mut out = message_id(1161);
    out.extend(fields::encode_u32(task_id));
    out
}

/// Game1162 `c_task_update`.
pub fn encode_task_update(task_id: u32, index: u32, counter: u32) -> Vec<u8> {
    let mut out = message_id(1162);
    out.extend(fields::encode_u32(task_id));
    out.extend(fields::encode_u32(index));
    out.extend(fields::encode_u32(counter));
    out
}

/// Game400 for one active 1010 area circle. State and activation are private
/// presentation choices until a full native entry is observed.
pub fn encode_stage_area_trigger(guid: u64, type_id: u32, pos: [f32; 3]) -> Vec<u8> {
    let mut out = message_id(400);
    out.extend(fields::encode_u64(guid));
    out.extend(fields::encode_u32(type_id));
    out.push(0);
    out.push(1);
    out.extend(fields::encode_vector3(pos));
    out.extend(fields::encode_rotation([0.0, 0.0, 0.0, 1.0]));
    out
}

/// Game1223 `c_stage_state`.
pub fn encode_stage_state(state: u8) -> Vec<u8> {
    let mut out = message_id(1223);
    out.push(state);
    out
}

/// Game1220 `c_stage_finish`.
pub fn encode_stage_finish(result: u8, first_pass: u8, stage: u32) -> Vec<u8> {
    let mut out = message_id(1220);
    out.push(result);
    out.push(first_pass);
    out.extend(fields::encode_u32(stage));
    out
}

/// Game1257 `c_sync_combat_garage_mode`.
pub fn encode_combat_garage_mode(garage_mode: u32) -> Vec<u8> {
    let mut out = message_id(1257);
    out.extend(fields::encode_u32(garage_mode));
    out
}

/// Game529 `c_match_game_sync`.
pub fn encode_match_game_sync(match_type: u16) -> Vec<u8> {
    let mut out = message_id(529);
    out.extend(fields::encode_u16(match_type));
    out
}


