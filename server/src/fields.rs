//! Original NeoX primitive field codec, established from reviewed ARM64 helpers.
//!
                                                                                                                                                                 //! (executed from libclient.so leaves).
//!
//! Wire contract:
//!   * fixed-width scalars: big-endian, no tag byte, no length prefix
//!   * bytes: ULEB128 byte-count prefix + raw payload, declared length < 0x100000
//!   * string: ULEB128 (strlen + 1) prefix + bytes + terminating NUL; the
//!     decoder truncates at the first NUL and has no 1 MiB cap
//!
//! The native length reader is a 32-bit ULEB accumulator, not a strict canon
//! LEB128: it shifts with the ARM `lsl wN, wN, wM` (count taken mod 32) and ORs
//! with u32 wraparound, then rejects once bit 31 is set. Non-minimal and long
//! prefixes therefore decode to surprising small values; see the fixtures
//! "wrapshift-len8/16/256". We match that exactly.

use std::fmt;

/// Native `bytes` reader rejects a declared length of 0x100000 or more.
pub const MAX_FIELD_BYTES: usize = 0x10_0000;

/// Native `string` declared length (strlen + 1) must stay below the signed
/// 31-bit ceiling the ULEB reader enforces; there is no 1 MiB cap for strings.
pub const MAX_FIELD_STRING: usize = 0x7FFF_FFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldError {
    ArrayTooLong,
    LengthTooLarge,
    StringTooLong,
}

impl fmt::Display for FieldError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ArrayTooLong => "array element count exceeds the native signed 31-bit limit",
            Self::LengthTooLarge => "field byte length is not below the native 1 MiB limit",
            Self::StringTooLong => {
                "field string length is not below the native signed 31-bit limit"
            }
        })
    }
}

impl std::error::Error for FieldError {}

pub fn read_i32(input: &[u8]) -> Option<(i32, usize)> {
    let raw = input.get(..4)?;
    Some((i32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]), 4))
}

pub fn encode_i32(value: i32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

pub fn read_u32(input: &[u8]) -> Option<(u32, usize)> {
    let raw = input.get(..4)?;
    Some((u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]), 4))
}

pub fn encode_u32(value: u32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

pub fn read_i8(input: &[u8]) -> Option<(i8, usize)> {
    let byte = *input.first()?;
    Some((byte as i8, 1))
}

pub fn encode_i8(value: i8) -> Vec<u8> {
    vec![value as u8]
}

pub fn read_u8(input: &[u8]) -> Option<(u8, usize)> {
    Some((*input.first()?, 1))
}

pub fn encode_u8(value: u8) -> Vec<u8> {
    vec![value]
}

pub fn read_i16(input: &[u8]) -> Option<(i16, usize)> {
    let raw = input.get(..2)?;
    Some((i16::from_be_bytes([raw[0], raw[1]]), 2))
}

pub fn encode_i16(value: i16) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

pub fn read_u16(input: &[u8]) -> Option<(u16, usize)> {
    let raw = input.get(..2)?;
    Some((u16::from_be_bytes([raw[0], raw[1]]), 2))
}

pub fn encode_u16(value: u16) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

pub fn read_i64(input: &[u8]) -> Option<(i64, usize)> {
    let raw = input.get(..8)?;
    Some((
        i64::from_be_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]),
        8,
    ))
}

pub fn encode_i64(value: i64) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

pub fn read_u64(input: &[u8]) -> Option<(u64, usize)> {
    let raw = input.get(..8)?;
    Some((
        u64::from_be_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]),
        8,
    ))
}

pub fn encode_u64(value: u64) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

pub fn read_f32(input: &[u8]) -> Option<(f32, usize)> {
    let raw = input.get(..4)?;
    Some((f32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]), 4))
}

pub fn encode_f32(value: f32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

/// ARM64 CVector3Field: three consecutive big-endian float32 words.
pub fn encode_vector3(value: [f32; 3]) -> Vec<u8> {
    value.into_iter().flat_map(f32::to_be_bytes).collect()
}

/// ARM64 CRotationField: four quaternion words, not three Euler angles.
pub fn encode_rotation(value: [f32; 4]) -> Vec<u8> {
    value.into_iter().flat_map(f32::to_be_bytes).collect()
}

pub fn read_f64(input: &[u8]) -> Option<(f64, usize)> {
    let raw = input.get(..8)?;
    Some((
        f64::from_be_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]),
        8,
    ))
}

pub fn encode_f64(value: f64) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

/// Reads the native `bytes` field: ULEB128 byte count (native 32-bit wrap
/// semantics, non-minimal accepted, declared length must be `< 0x100000`)
/// followed by that many raw bytes. `None` means short prefix, short payload,
/// or a rejected length; this function does not distinguish them.
pub fn read_bytes(input: &[u8]) -> Option<(Vec<u8>, usize)> {
    let (length, prefix) = decode_uleb32(input)?;
    if length >= MAX_FIELD_BYTES {
        return None;
    }
    let payload = input.get(prefix..prefix + length)?;
    Some((payload.to_vec(), prefix + length))
}

/// Encodes a native `bytes` field. Fails when the payload reaches the native
/// 1 MiB declared-length limit.
pub fn encode_bytes(payload: &[u8]) -> Result<Vec<u8>, FieldError> {
    if payload.len() >= MAX_FIELD_BYTES {
        return Err(FieldError::LengthTooLarge);
    }
    let mut out = encode_uleb32(payload.len());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Reads the native `string` field. The leaf reader 0x95b920 yields only the
/// payload pointer (no length); the caller then builds a PyString via `strlen`
/// (0x1295288), which truncates at the first NUL. The cursor still consumes the
/// declared length, so `used = prefix + declared`.
///
/// Unlike `bytes` there is no 1 MiB cap: only the ULEB bit-31 reject applies.
/// We require a NUL inside the declared payload (the native code would scan out
/// of bounds past it, which we do not reproduce) and reject a declared length of
/// zero.
pub fn read_string(input: &[u8]) -> Option<(Vec<u8>, usize)> {
    let (declared, prefix) = decode_uleb32(input)?;
    if declared == 0 {
        return None;
    }
    let payload = input.get(prefix..prefix + declared)?;
    let nul = payload.iter().position(|&byte| byte == 0)?;
    Some((payload[..nul].to_vec(), prefix + declared))
}

/// Encodes the native `string` field. The client encoder (0x928ff0 ->
/// 0x95c27c) derives the length from `strlen` and writes `strlen + 1`, so the
/// wire is `<uleb32 len+1><bytes><0x00>` with an INCLUDED terminating NUL. An
/// embedded NUL truncates the value at the first NUL; bytes are otherwise
/// copied verbatim with no UTF-8 requirement. The declared length must stay
/// below the native signed 31-bit limit (strings are not bounded by the 1 MiB
/// `bytes` cap).
pub fn encode_string(value: &[u8]) -> Result<Vec<u8>, FieldError> {
    let end = value
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(value.len());
    let declared = end + 1;
    if declared > MAX_FIELD_STRING {
        return Err(FieldError::StringTooLong);
    }
    let mut out = encode_uleb32(declared);
    out.extend_from_slice(&value[..end]);
    out.push(0x00);
    Ok(out)
}

/// Mirrors the native 32-bit ULEB accumulator at 0x95bbd0/0x95b920:
/// `value |= (byte & 0x7f) << shift` where shift is taken modulo 32, ORed into
/// a u32, terminating when bit 7 clears, and rejected once bit 31 is set.
pub(crate) fn decode_uleb32(input: &[u8]) -> Option<(usize, usize)> {
    let mut value: u32 = 0;
    for (index, &byte) in input.iter().enumerate() {
        let shift = (index as u32).wrapping_mul(7);
        value |= u32::from(byte & 0x7F).wrapping_shl(shift);
        if byte & 0x80 == 0 {
            if value & 0x8000_0000 != 0 {
                return None;
            }
            return Some((value as usize, index + 1));
        }
    }
    None
}

pub(crate) fn encode_uleb32(mut value: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}


