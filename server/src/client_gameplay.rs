//! Narrow strict decoders for observed client->server gameplay physics/input
                                                                            //! array flag 0 => ULEB element count, `vector3` = 3x f32, `rotation` = 4x f32).
//!
//! Message IDs are only meaningful inside the game group:
//!   1024 s_state_sync(idx:u8[], value_vec:vector3[], value_uint64:u64[])
//!   1025 s_input_sync(target_guid:u64, frame_cnt:u32, drive/turn/follow_camera:f32,
//!        use_all_leg:u8, jump_block_ids:u64[], forces/local_forces/local_torque:pos_force[])
//!   1028 s_sync_client_physics(frame_cnt:u32, pos:vector3, rotation:rotation,
//!        velocity:vector3, angular_velocity:vector3, grounded:u8, in_contact:u8)
//!   1029 s_toggle_client_simulate_reply(sent_frame_cnt:u32, frame_cnt:u32, enable:u8,
//!        pos:vector3, rotation:rotation, velocity:vector3, angular_velocity:vector3,
//!        wheel_data:wheel_data[])
//!
//! These are decode-only models of observed wire layouts. They do not interpret
//! the numbers (e.g. 1024 `idx`), do not treat input as executed physics, and do
//! not compute damage/reward. Every decoder must consume the payload exactly.

use std::fmt;

use crate::fields;

pub const MSG_STATE_SYNC: u16 = 1024;
pub const MSG_INPUT_SYNC: u16 = 1025;
pub const MSG_SYNC_CLIENT_PHYSICS: u16 = 1028;
pub const MSG_TOGGLE_CLIENT_SIMULATE_REPLY: u16 = 1029;

/// Decode failure for a gameplay message. Carries only a field name or a
/// leftover count; never field contents.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DecodeError {
    /// Message id is not one of the four modelled messages.
    UnsupportedMessage(u16),
    /// Payload ended while reading `field`.
    Truncated { field: &'static str },
    /// Bytes remained after the last declared field.
    TrailingBytes { extra: usize },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedMessage(id) => write!(f, "unsupported gameplay message {id}"),
            Self::Truncated { field } => write!(f, "payload ended while reading {field}"),
            Self::TrailingBytes { extra } => write!(f, "{extra} trailing byte(s) after last field"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// One `pos_force` entry: value,pos are `vector3`, mode is `uint8`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PosForce {
    pub value: [f32; 3],
    pub pos: [f32; 3],
    pub mode: u8,
}

/// One `wheel_data` entry (field order per schema).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct WheelData {
    pub block_hash: u32,
    pub wheel_index: u32,
    pub turn_ctrl: f32,
    pub drive_power: f32,
    pub brake_power: f32,
    pub angular_velocity: f32,
    pub cached_steering: f32,
    pub cached_stering_rotation: [f32; 4],
    pub reset_ground_ray_time: f32,
    pub cached_hit_normal: [f32; 3],
    pub road_force: [f32; 3],
    pub tire_rotation: f32,
    pub compression: f32,
}

/// 1024 `s_state_sync` body.
#[derive(Clone, PartialEq, Debug)]
pub struct StateSync {
    pub idx: Vec<u8>,
    pub value_vec: Vec<[f32; 3]>,
    pub value_uint64: Vec<u64>,
}

/// 1025 `s_input_sync` body.
#[derive(Clone, PartialEq, Debug)]
pub struct InputSync {
    pub target_guid: u64,
    pub frame_cnt: u32,
    pub drive: f32,
    pub turn: f32,
    pub follow_camera: f32,
    pub use_all_leg: u8,
    pub jump_block_ids: Vec<u64>,
    pub forces: Vec<PosForce>,
    pub local_forces: Vec<PosForce>,
    pub local_torque: Vec<PosForce>,
}

/// Pose stream shared by 1028 and the 1029 reply prefix.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ClientSnapshot {
    pub frame_cnt: u32,
    pub pos: [f32; 3],
    pub rotation: [f32; 4],
    pub velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
    pub grounded: u8,
    pub in_contact: u8,
}

/// Keep the body's current horizontal heading while removing pitch and roll.
pub fn upright_snapshot(snapshot: &mut ClientSnapshot) {
    let [x, y, z, w] = snapshot.rotation;
    let yaw = (2.0 * (x * z + w * y)).atan2(1.0 - 2.0 * (x * x + y * y));
    let (sine, cosine) = (yaw * 0.5).sin_cos();
    snapshot.rotation = [0.0, sine, 0.0, cosine];
    snapshot.angular_velocity = [0.0; 3];
}

/// 1029 `s_toggle_client_simulate_reply` body.
#[derive(Clone, PartialEq, Debug)]
pub struct ToggleClientSimulateReply {
    pub sent_frame_cnt: u32,
    pub frame_cnt: u32,
    pub enable: u8,
    pub pos: [f32; 3],
    pub rotation: [f32; 4],
    pub velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
    pub wheel_data: Vec<WheelData>,
}

/// Decoded gameplay message.
#[derive(Clone, PartialEq, Debug)]
pub enum Action {
    StateSync(StateSync),
    InputSync(InputSync),
    ClientPhysics(ClientSnapshot),
    ToggleClientSimulate(ToggleClientSimulateReply),
}

/// Decode one gameplay body by message id. Must consume the whole payload.
pub fn decode(message_id: u16, payload: &[u8]) -> Result<Action, DecodeError> {
    let mut reader = Reader::new(payload);
    let action = match message_id {
        MSG_STATE_SYNC => Action::StateSync(read_state_sync(&mut reader)?),
        MSG_INPUT_SYNC => Action::InputSync(read_input_sync(&mut reader)?),
        MSG_SYNC_CLIENT_PHYSICS => Action::ClientPhysics(read_client_physics(&mut reader)?),
        MSG_TOGGLE_CLIENT_SIMULATE_REPLY => {
            Action::ToggleClientSimulate(read_toggle_client_simulate(&mut reader)?)
        }
        other => return Err(DecodeError::UnsupportedMessage(other)),
    };
    reader.finish()?;
    Ok(action)
}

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

    fn trunc(field: &'static str) -> DecodeError {
        DecodeError::Truncated { field }
    }

    fn u8(&mut self, field: &'static str) -> Result<u8, DecodeError> {
        let (value, used) = fields::read_u8(self.remaining()).ok_or(Self::trunc(field))?;
        self.offset += used;
        Ok(value)
    }

    fn u32(&mut self, field: &'static str) -> Result<u32, DecodeError> {
        let (value, used) = fields::read_u32(self.remaining()).ok_or(Self::trunc(field))?;
        self.offset += used;
        Ok(value)
    }

    fn u64(&mut self, field: &'static str) -> Result<u64, DecodeError> {
        let (value, used) = fields::read_u64(self.remaining()).ok_or(Self::trunc(field))?;
        self.offset += used;
        Ok(value)
    }

    fn f32(&mut self, field: &'static str) -> Result<f32, DecodeError> {
        let (value, used) = fields::read_f32(self.remaining()).ok_or(Self::trunc(field))?;
        self.offset += used;
        Ok(value)
    }

    fn vector3(&mut self, field: &'static str) -> Result<[f32; 3], DecodeError> {
        Ok([self.f32(field)?, self.f32(field)?, self.f32(field)?])
    }

    fn rotation(&mut self, field: &'static str) -> Result<[f32; 4], DecodeError> {
        Ok([
            self.f32(field)?,
            self.f32(field)?,
            self.f32(field)?,
            self.f32(field)?,
        ])
    }

    /// Reads a native array element count (ULEB32, flag 0 semantics) and
    /// validates byte feasibility before the caller reserves: the payload that
    /// remains after the prefix must hold at least `min_size` bytes per element.
    /// This is a byte-existence check, not an arbitrary count cap, so a tiny
    /// body declaring a huge count is rejected without allocating.
    fn count(&mut self, field: &'static str, min_size: usize) -> Result<usize, DecodeError> {
        let (value, used) = fields::decode_uleb32(self.remaining()).ok_or(Self::trunc(field))?;
        self.offset += used;
        if value > self.remaining().len() / min_size {
            return Err(Self::trunc(field));
        }
        Ok(value)
    }

    fn finish(self) -> Result<(), DecodeError> {
        let extra = self.input.len() - self.offset;
        if extra == 0 {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes { extra })
        }
    }
}

fn read_pos_force(reader: &mut Reader<'_>) -> Result<PosForce, DecodeError> {
    Ok(PosForce {
        value: reader.vector3("pos_force.value")?,
        pos: reader.vector3("pos_force.pos")?,
        mode: reader.u8("pos_force.mode")?,
    })
}

fn read_wheel_data(reader: &mut Reader<'_>) -> Result<WheelData, DecodeError> {
    Ok(WheelData {
        block_hash: reader.u32("wheel_data.block_hash")?,
        wheel_index: reader.u32("wheel_data.wheel_index")?,
        turn_ctrl: reader.f32("wheel_data.turn_ctrl")?,
        drive_power: reader.f32("wheel_data.drive_power")?,
        brake_power: reader.f32("wheel_data.brake_power")?,
        angular_velocity: reader.f32("wheel_data.angular_velocity")?,
        cached_steering: reader.f32("wheel_data.cached_steering")?,
        cached_stering_rotation: reader.rotation("wheel_data.cached_stering_rotation")?,
        reset_ground_ray_time: reader.f32("wheel_data.reset_ground_ray_time")?,
        cached_hit_normal: reader.vector3("wheel_data.cached_hit_normal")?,
        road_force: reader.vector3("wheel_data.road_force")?,
        tire_rotation: reader.f32("wheel_data.tire_rotation")?,
        compression: reader.f32("wheel_data.compression")?,
    })
}

fn read_state_sync(reader: &mut Reader<'_>) -> Result<StateSync, DecodeError> {
    let idx_len = reader.count("s_state_sync.idx", 1)?;
    let mut idx = Vec::with_capacity(idx_len);
    for _ in 0..idx_len {
        idx.push(reader.u8("s_state_sync.idx[]")?);
    }
    let vec_len = reader.count("s_state_sync.value_vec", 12)?;
    let mut value_vec = Vec::with_capacity(vec_len);
    for _ in 0..vec_len {
        value_vec.push(reader.vector3("s_state_sync.value_vec[]")?);
    }
    let u64_len = reader.count("s_state_sync.value_uint64", 8)?;
    let mut value_uint64 = Vec::with_capacity(u64_len);
    for _ in 0..u64_len {
        value_uint64.push(reader.u64("s_state_sync.value_uint64[]")?);
    }
    Ok(StateSync {
        idx,
        value_vec,
        value_uint64,
    })
}

fn read_input_sync(reader: &mut Reader<'_>) -> Result<InputSync, DecodeError> {
    let target_guid = reader.u64("s_input_sync.target_guid")?;
    let frame_cnt = reader.u32("s_input_sync.frame_cnt")?;
    let drive = reader.f32("s_input_sync.drive")?;
    let turn = reader.f32("s_input_sync.turn")?;
    let follow_camera = reader.f32("s_input_sync.follow_camera")?;
    let use_all_leg = reader.u8("s_input_sync.use_all_leg")?;
    let jump_len = reader.count("s_input_sync.jump_block_ids", 8)?;
    let mut jump_block_ids = Vec::with_capacity(jump_len);
    for _ in 0..jump_len {
        jump_block_ids.push(reader.u64("s_input_sync.jump_block_ids[]")?);
    }
    let forces = read_pos_force_list(reader, "s_input_sync.forces")?;
    let local_forces = read_pos_force_list(reader, "s_input_sync.local_forces")?;
    let local_torque = read_pos_force_list(reader, "s_input_sync.local_torque")?;
    Ok(InputSync {
        target_guid,
        frame_cnt,
        drive,
        turn,
        follow_camera,
        use_all_leg,
        jump_block_ids,
        forces,
        local_forces,
        local_torque,
    })
}

fn read_pos_force_list(
    reader: &mut Reader<'_>,
    field: &'static str,
) -> Result<Vec<PosForce>, DecodeError> {
    let len = reader.count(field, 25)?;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        out.push(read_pos_force(reader)?);
    }
    Ok(out)
}

fn read_client_physics(reader: &mut Reader<'_>) -> Result<ClientSnapshot, DecodeError> {
    Ok(ClientSnapshot {
        frame_cnt: reader.u32("s_sync_client_physics.frame_cnt")?,
        pos: reader.vector3("s_sync_client_physics.pos")?,
        rotation: reader.rotation("s_sync_client_physics.rotation")?,
        velocity: reader.vector3("s_sync_client_physics.velocity")?,
        angular_velocity: reader.vector3("s_sync_client_physics.angular_velocity")?,
        grounded: reader.u8("s_sync_client_physics.grounded")?,
        in_contact: reader.u8("s_sync_client_physics.in_contact")?,
    })
}

fn read_toggle_client_simulate(
    reader: &mut Reader<'_>,
) -> Result<ToggleClientSimulateReply, DecodeError> {
    let sent_frame_cnt = reader.u32("s_toggle_client_simulate_reply.sent_frame_cnt")?;
    let frame_cnt = reader.u32("s_toggle_client_simulate_reply.frame_cnt")?;
    let enable = reader.u8("s_toggle_client_simulate_reply.enable")?;
    let pos = reader.vector3("s_toggle_client_simulate_reply.pos")?;
    let rotation = reader.rotation("s_toggle_client_simulate_reply.rotation")?;
    let velocity = reader.vector3("s_toggle_client_simulate_reply.velocity")?;
    let angular_velocity = reader.vector3("s_toggle_client_simulate_reply.angular_velocity")?;
    let wheel_len = reader.count("s_toggle_client_simulate_reply.wheel_data", 80)?;
    let mut wheel_data = Vec::with_capacity(wheel_len);
    for _ in 0..wheel_len {
        wheel_data.push(read_wheel_data(reader)?);
    }
    Ok(ToggleClientSimulateReply {
        sent_frame_cnt,
        frame_cnt,
        enable,
        pos,
        rotation,
        velocity,
        angular_velocity,
        wheel_data,
    })
}


