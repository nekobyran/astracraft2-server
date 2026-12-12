//! Login-channel message codecs for the original NeoX login group.
//!
//! Scope (message IDs are only meaningful inside one network group, so these
                                                                 //!
//! Requests (client2login): 200 s_verify_version {protocol_md5:string,
//! engine_version:u32, client_version:u32, extra_info:string, raw_ip:string,
//! platform:string}, 222 s_verify_ticket {ticket:bytes, package:string},
//! 204 s_login_char {}, 205 s_login_heartbeat {}.
//! Replies (login2client): 201 c_verify_login_version_result, 210 c_login_succ,
//! 203 c_shake_hand_succ and 227 c_ntp_reply_init.
//!
//! Field wire shapes come from `crate::fields` (big-endian fixed-width scalars,
//! ULEB32 length prefix for string/bytes). `string` fields are carried as raw
//! octets (`Vec<u8>`) and follow the corrected native contract
                                                                 //!   * encode: `<uleb32(strlen + 1)><content><NUL>` — the trailing NUL is
//!     included by the native writer (`0x95c2a0` adds one to `strlen`), so
//!     empty -> `01 00` and "abc" -> `04 61 62 63 00`.
//!   * decode: `fields::read_string` consumes the whole declared field and
//!     returns the value before the first NUL (embedded NUL hides the tail but
//!     the field is still fully consumed). No UTF-8 validation.
//!
//! Every decoder consumes the whole payload: short input -> `Truncated{field}`,
//! leftovers -> `TrailingBytes{extra}`. Errors never carry field contents.
//! Pure encode/decode only: no version/ticket/identity validation, no state.

use std::fmt;

use crate::fields::{self, FieldError};
use crate::wire::{self, WireError};

/// Decode failure for a login message. Carries only the offending field name or
/// a byte count; never field contents, so tickets and identifiers stay out of
/// logs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoginMessageError {
    /// Ran out of bytes while reading `field`.
    Truncated {
        field: &'static str,
    },
    /// Bytes remained after the last declared field.
    TrailingBytes {
        extra: usize,
    },
    /// A message ID could not be framed.
    Wire(WireError),
    Field(FieldError),
}

impl fmt::Display for LoginMessageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { field } => write!(formatter, "payload ended while reading {field}"),
            Self::TrailingBytes { extra } => {
                write!(formatter, "{extra} trailing byte(s) after the last field")
            }
            Self::Wire(error) => write!(formatter, "wire encode error: {error}"),
            Self::Field(error) => write!(formatter, "field encode error: {error}"),
        }
    }
}

impl std::error::Error for LoginMessageError {}

impl From<WireError> for LoginMessageError {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

impl From<FieldError> for LoginMessageError {
    fn from(error: FieldError) -> Self {
        Self::Field(error)
    }
}

/// s_verify_version(200) request. All string fields are raw octets.
pub struct VerifyVersion {
    pub protocol_md5: Vec<u8>,
    pub engine_version: u32,
    pub client_version: u32,
    pub extra_info: Vec<u8>,
    pub raw_ip: Vec<u8>,
    pub platform: Vec<u8>,
}

/// s_verify_ticket(222) request.
pub struct VerifyTicket {
    pub ticket: Vec<u8>,
    pub package: Vec<u8>,
}

/// s_login_char(204) request (no arguments).
pub struct LoginChar;

/// s_login_heartbeat(205) request (no arguments).
pub struct LoginHeartbeat;

/// Bounded cursor over a payload body.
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

    fn advance(&mut self, used: usize) {
        self.offset += used;
    }

    fn truncated(field: &'static str) -> LoginMessageError {
        LoginMessageError::Truncated { field }
    }

    fn u32(&mut self, field: &'static str) -> Result<u32, LoginMessageError> {
        let (value, used) = fields::read_u32(self.remaining()).ok_or(Self::truncated(field))?;
        self.advance(used);
        Ok(value)
    }

    /// Native `string`: `fields::read_string` already consumes the whole
    /// declared field and returns the value before the first NUL, so just
    /// forward it.
    fn string(&mut self, field: &'static str) -> Result<Vec<u8>, LoginMessageError> {
        let (value, used) = fields::read_string(self.remaining()).ok_or(Self::truncated(field))?;
        self.advance(used);
        Ok(value)
    }

    /// Native `bytes`: raw octets of the declared length, no NUL handling.
    fn bytes(&mut self, field: &'static str) -> Result<Vec<u8>, LoginMessageError> {
        let (value, used) = fields::read_bytes(self.remaining()).ok_or(Self::truncated(field))?;
        self.advance(used);
        Ok(value)
    }

    fn finish(self) -> Result<(), LoginMessageError> {
        let extra = self.input.len() - self.offset;
        if extra == 0 {
            Ok(())
        } else {
            Err(LoginMessageError::TrailingBytes { extra })
        }
    }
}

/// Decode s_verify_version(200).
pub fn decode_verify_version(input: &[u8]) -> Result<VerifyVersion, LoginMessageError> {
    let mut reader = Reader::new(input);
    let message = VerifyVersion {
        protocol_md5: reader.string("protocol_md5")?,
        engine_version: reader.u32("engine_version")?,
        client_version: reader.u32("client_version")?,
        extra_info: reader.string("extra_info")?,
        raw_ip: reader.string("raw_ip")?,
        platform: reader.string("platform")?,
    };
    reader.finish()?;
    Ok(message)
}

/// Decode s_verify_ticket(222).
pub fn decode_verify_ticket(input: &[u8]) -> Result<VerifyTicket, LoginMessageError> {
    let mut reader = Reader::new(input);
    let message = VerifyTicket {
        ticket: reader.bytes("ticket")?,
        package: reader.string("package")?,
    };
    reader.finish()?;
    Ok(message)
}

/// Decode s_login_char(204): no arguments, so the payload must be empty.
pub fn decode_login_char(input: &[u8]) -> Result<LoginChar, LoginMessageError> {
    Reader::new(input).finish()?;
    Ok(LoginChar)
}

/// Decode s_login_heartbeat(205): no arguments, so the payload must be empty.
pub fn decode_login_heartbeat(input: &[u8]) -> Result<LoginHeartbeat, LoginMessageError> {
    Reader::new(input).finish()?;
    Ok(LoginHeartbeat)
}

/// Encode c_verify_login_version_result(201): message ID + `result:int8`.
pub fn encode_version_result(result: i8) -> Result<Vec<u8>, LoginMessageError> {
    let mut body = wire::encode_message_id(201)?;
    body.extend(fields::encode_i8(result));
    Ok(body)
}

/// Encode c_login_succ(210): message ID + `guid:uint64`.
pub fn encode_login_succ(guid: u64) -> Result<Vec<u8>, LoginMessageError> {
    let mut body = wire::encode_message_id(210)?;
    body.extend(fields::encode_u64(guid));
    Ok(body)
}

/// Login203 response. Contains a bearer ticket; deliberately has no Debug.
pub struct ShakeHandSucc {
    pub ticket: Vec<u8>,
    pub login_id: u64,
    pub guid: u64,
    pub game_index: u32,
    pub gateway_ip: Vec<u8>,
    pub gateway_port: i32,
    pub server_time: i32,
}

pub fn encode_shake_hand_succ(value: &ShakeHandSucc) -> Result<Vec<u8>, LoginMessageError> {
    let mut body = wire::encode_message_id(203)?;
    body.extend(fields::encode_bytes(&value.ticket)?);
    body.extend(fields::encode_u64(value.login_id));
    body.extend(fields::encode_u64(value.guid));
    body.extend(fields::encode_u32(value.game_index));
    body.extend(fields::encode_string(&value.gateway_ip)?);
    body.extend(fields::encode_i32(value.gateway_port));
    body.extend(fields::encode_i32(value.server_time));
    Ok(body)
}

pub struct NtpReplyInit {
    pub orig_timestamp: u64,
    pub recv_timestamp: u64,
    pub offset: i32,
}

pub fn encode_ntp_reply_init(value: &NtpReplyInit) -> Result<Vec<u8>, LoginMessageError> {
    let mut body = wire::encode_message_id(227)?;
    body.extend(fields::encode_u64(value.orig_timestamp));
    body.extend(fields::encode_u64(value.recv_timestamp));
    body.extend(fields::encode_i32(value.offset));
    Ok(body)
}


