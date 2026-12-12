//! Original NeoX clear TCP encoding, established from reviewed ARM64 routines.
//! Body encryption is owned by `transport`; UDP and game state are separate contracts.

use std::fmt;

pub const MAX_HEADER_VALUE: u32 = 0x1f_ffff;
pub const MAX_BODY_SIZE: usize = 0x2_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    ZeroMessageId,
    HeaderOverflow,
    FrameTooLarge,
    TruncatedFrame,
}

impl fmt::Display for WireError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ZeroMessageId => "message ID zero is not encodable by the native sender",
            Self::HeaderOverflow => "frame header exceeds the native three-byte capacity",
            Self::FrameTooLarge => "frame body exceeds the native 128 KiB limit",
            Self::TruncatedFrame => "stream ended in the middle of a frame",
        })
    }
}

impl std::error::Error for WireError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearFrame {
    pub sequence: u32,
    pub body: Vec<u8>,
}

pub fn encode_message_id(id: u16) -> Result<Vec<u8>, WireError> {
    match id {
        0 => Err(WireError::ZeroMessageId),
        1..=255 => Ok(vec![id as u8]),
        _ => {
            let bytes = id.to_be_bytes();
            Ok(vec![0, bytes[0], bytes[1]])
        }
    }
}

pub fn decode_message_id(input: &[u8]) -> Option<(u16, usize)> {
    match *input.first()? {
        0 => Some((u16::from_be_bytes([*input.get(1)?, *input.get(2)?]), 3)),
        value => Some((value.into(), 1)),
    }
}

pub fn encode_varuint21(value: u32) -> Result<Vec<u8>, WireError> {
    let mut output = Vec::with_capacity(3);
    append_varuint21(&mut output, value)?;
    Ok(output)
}

fn append_varuint21(output: &mut Vec<u8>, mut value: u32) -> Result<(), WireError> {
    if value > MAX_HEADER_VALUE {
        return Err(WireError::HeaderOverflow);
    }
    while value >= 128 {
        output.push(value as u8 | 128);
        value >>= 7;
    }
    output.push(value as u8);
    Ok(())
}

pub fn decode_varuint21(input: &[u8]) -> Result<Option<(u32, usize)>, WireError> {
    let mut value = 0;
    for (index, byte) in input.iter().take(3).enumerate() {
        value |= u32::from(byte & 127) << (index * 7);
        if byte & 128 == 0 {
            return Ok(Some((value, index + 1)));
        }
    }
    if input.len() >= 3 {
        Err(WireError::HeaderOverflow)
    } else {
        Ok(None)
    }
}

pub fn encode_clear_frame(frame: &ClearFrame) -> Result<Vec<u8>, WireError> {
    let mut encoded = Vec::with_capacity(frame.body.len() + 6);
    append_frame(&mut encoded, frame.sequence, &frame.body)?;
    Ok(encoded)
}

pub(crate) fn append_frame(encoded: &mut Vec<u8>, sequence: u32, body: &[u8]) -> Result<(), WireError> {
    if body.len() > MAX_BODY_SIZE {
        return Err(WireError::FrameTooLarge);
    }
    append_varuint21(encoded, sequence)?;
    append_varuint21(encoded, body.len() as u32)?;
    encoded.extend_from_slice(body);
    Ok(())
}

pub fn decode_clear_frame(input: &[u8]) -> Result<Option<(ClearFrame, usize)>, WireError> {
    let Some((sequence, sequence_size)) = decode_varuint21(input)? else {
        return Ok(None);
    };
    let Some((body_size, size_size)) = decode_varuint21(&input[sequence_size..])? else {
        return Ok(None);
    };
    if body_size as usize > MAX_BODY_SIZE {
        return Err(WireError::FrameTooLarge);
    }
    let header_size = sequence_size + size_size;
    let frame_size = header_size + body_size as usize;
    let Some(body) = input.get(header_size..frame_size) else {
        return Ok(None);
    };
    Ok(Some((
        ClearFrame {
            sequence,
            body: body.to_vec(),
        },
        frame_size,
    )))
}
