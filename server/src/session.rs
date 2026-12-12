//! Minimal heartbeat session logic (transport cryptography lives in `transport`):
//! no-argument heartbeat exchanges only.
//!
                                                                         //!   Auth  203 s_heartbeat        -> 201 c_heartbeat      (no args)
//!   Login 205 s_login_heartbeat  -> 206 c_heartbeat      (no args)
//!   Game   16 s_heartbeat        ->  56 c_heartbeat      (no args)
//!
//! Every reply here is a heartbeat control frame, so every outgoing frame uses
//! sequence 0. Game control frames were measured as 0; login was observed at 0
//! for the whole window and auth is inferred to match. Ordinary Game sequencing
//! and the authenticated scene lifecycle are owned by `identity`.
//! This helper covers heartbeat-only transport probes.

use std::fmt;

use crate::wire::{self, ClearFrame, WireError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Auth,
    Login,
    Game,
}

impl Channel {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auth" => Some(Self::Auth),
            "login" => Some(Self::Login),
            "game" => Some(Self::Game),
            _ => None,
        }
    }

    fn heartbeat(self) -> (u16, u16) {
        match self {
            Self::Auth => (203, 201),
            Self::Login => (205, 206),
            Self::Game => (16, 56),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionError {
    EmptyBody,
    UnknownMessage(u16),
    UnexpectedPayload { message_id: u16, extra: usize },
    Decode(WireError),
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyBody => formatter.write_str("frame body carries no message id"),
            Self::UnknownMessage(id) => write!(formatter, "unsupported message id {id}"),
            Self::UnexpectedPayload { message_id, extra } => write!(
                formatter,
                "message id {message_id} takes no arguments but {extra} extra byte(s) followed"
            ),
            Self::Decode(error) => write!(formatter, "wire decode error: {error}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<WireError> for SessionError {
    fn from(error: WireError) -> Self {
        Self::Decode(error)
    }
}

#[derive(Clone, Debug)]
pub struct Session {
    channel: Channel,
}

impl Session {
    pub fn new(channel: Channel) -> Self {
        Self { channel }
    }

    pub fn channel(&self) -> Channel {
        self.channel
    }

    /// Validate one inbound frame and return the frames to send back.
    pub fn handle_frame(&mut self, frame: &ClearFrame) -> Result<Vec<ClearFrame>, SessionError> {
        let Some((message_id, id_len)) = wire::decode_message_id(&frame.body) else {
            return Err(SessionError::EmptyBody);
        };
        let (expected_in, reply_id) = self.channel.heartbeat();
        if message_id != expected_in {
            return Err(SessionError::UnknownMessage(message_id));
        }
        let extra = frame.body.len() - id_len;
        if extra != 0 {
            return Err(SessionError::UnexpectedPayload { message_id, extra });
        }
        let body = wire::encode_message_id(reply_id)?;
        Ok(vec![ClearFrame { sequence: 0, body }])
    }
}

#[derive(Debug, Default)]
pub struct StreamDecoder {
    buffer: Vec<u8>,
}

impl StreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// Yield the next complete frame, or `None` when more bytes are needed.
    pub fn next_frame(&mut self) -> Result<Option<ClearFrame>, WireError> {
        let Some((frame, consumed)) = wire::decode_clear_frame(&self.buffer)? else {
            return Ok(None);
        };
        self.buffer.drain(..consumed);
        Ok(Some(frame))
    }

    /// Reject a stream that ends in the middle of a frame.
    pub fn finish(&self) -> Result<(), WireError> {
        if self.buffer.is_empty() {
            Ok(())
        } else {
            Err(WireError::TruncatedFrame)
        }
    }
}


