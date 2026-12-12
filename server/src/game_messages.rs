//! Native gameplay message bodies, established from the current IDL and ARM64 fields.

use crate::fields::{self, FieldError};

pub struct EnterScene {
    pub scene_id: u64,
    pub match_type: u32,
    pub init_time: u64,
    pub x: f32,
    pub z: f32,
    pub dir: f32,
    pub is_login: u8,
    pub start_real_timestamp: u64,
    pub start_game_hour: u8,
    pub random_weather: Vec<u8>,
    pub scene_party_config: Vec<u8>,
    pub season_id: u32,
}

pub struct TankHeroAttr {
    pub guid: u64,
    pub name: Vec<u8>,
    pub pos: [f32; 3],
    pub dir: [f32; 4],
    pub run_side: u8,
    pub col_id: u32,
    pub enable_master: u8,
    pub enable_team: u8,
}

pub fn encode_enter_scene(message: &EnterScene) -> Result<Vec<u8>, FieldError> {
    let mut out = vec![45];
    out.extend(fields::encode_u64(message.scene_id));
    out.extend(fields::encode_u32(message.match_type));
    out.extend(fields::encode_u64(message.init_time));
    out.extend(fields::encode_f32(message.x));
    out.extend(fields::encode_f32(message.z));
    out.extend(fields::encode_f32(message.dir));
    out.push(message.is_login);
    out.extend(fields::encode_u64(message.start_real_timestamp));
    out.push(message.start_game_hour);
    out.extend(fields::encode_string(&message.random_weather)?);
    out.extend(fields::encode_string(&message.scene_party_config)?);
    out.extend(fields::encode_u32(message.season_id));
    Ok(out)
}

pub fn encode_create_tank_hero(message: &TankHeroAttr) -> Result<Vec<u8>, FieldError> {
    let mut out = vec![207];
    out.extend(fields::encode_u64(message.guid));
    out.extend(fields::encode_string(&message.name)?);
    out.extend(fields::encode_vector3(message.pos));
    out.extend(fields::encode_rotation(message.dir));
    out.push(message.run_side);
    out.extend(fields::encode_u32(message.col_id));
    out.push(message.enable_master);
    out.push(message.enable_team);
    Ok(out)
}


