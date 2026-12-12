//! Encrypted original-protocol TCP transport.
//!
//! Ties the recovered body stream cipher (`crypto`), the native field codec
//! (`fields`) and the clear frame encoder (`wire`) into one per-connection
//! contract:
//!
//! * The first frame is a *clear* `c_encrypt_start(seed)` spawn: auth/login use
//!   message id 200, game uses 12; body carries a native `string`
//!   (`fields::encode_string`: ULEB length + seed octets + terminating NUL,
//!   i.e. `strlen + 1`) and the frame sequence is 0.
//! * After that every frame keeps a clear header but encrypts the whole body,
//!   including the message id, with a persistent RC4 stream.
//! * Send and receive hold independent RC4 states derived from the same seed.
//!   The game channel appends the `d0ef` seed suffix; auth/login do not.
//!
//! All frame validation (sequence range, body length) happens **before** any
//! RC4 byte is consumed, so a rejected frame never desynchronizes the stream.
//! Errors never carry the seed or payload bytes.

use std::fmt;

use crate::crypto::{CryptoError, Rc4State};
use crate::fields::{self, FieldError};
use crate::session::Channel;
use crate::wire::{self, ClearFrame, WireError};

/// Bytes drawn from the OS for a per-connection seed (24 bytes -> 48 hex chars).
const SEED_BYTES: usize = 24;

/// Errors raised while building or driving an encrypted transport.
///
/// No variant stores the seed or any frame body, so propagating these errors can
/// never leak session material into logs.
#[derive(Debug)]
pub enum TransportError {
    /// The seed could not be expanded into an RC4 key.
    Seed(CryptoError),
    /// A native field (the `string` seed) could not be encoded.
    Field(FieldError),
    /// A frame header/body violated the native wire limits.
    Wire(WireError),
    /// The OS random source failed.
    Entropy(getrandom::Error),
}

impl fmt::Display for TransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Seed(error) => write!(formatter, "seed expansion failed: {error}"),
            Self::Field(error) => write!(formatter, "seed field encode failed: {error}"),
            Self::Wire(error) => write!(formatter, "frame encode failed: {error}"),
            Self::Entropy(error) => write!(formatter, "OS randomness unavailable: {error}"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<CryptoError> for TransportError {
    fn from(error: CryptoError) -> Self {
        Self::Seed(error)
    }
}

impl From<FieldError> for TransportError {
    fn from(error: FieldError) -> Self {
        Self::Field(error)
    }
}

impl From<WireError> for TransportError {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

/// Per-connection channel parameters: the `c_encrypt_start` message id and the
/// seed suffix flag (game appends `d0ef`; auth/login do not).
fn channel_params(channel: Channel) -> (u16, bool) {
    match channel {
        Channel::Auth | Channel::Login => (200, false),
        Channel::Game => (12, true),
    }
}

/// Independent send/receive RC4 states for one TCP connection.
///
/// Deliberately does not implement `Debug`: it holds the seed and two live
/// cipher states that must never be printed.
pub struct Transport {
    channel: Channel,
    seed: String,
    send: SendTransport,
    recv: ReceiveTransport,
}

impl Transport {
    /// Builds a transport with fresh, independent send/receive cipher states.
    pub fn new(channel: Channel, seed: &str) -> Result<Self, TransportError> {
        let (_, append_suffix) = channel_params(channel);
        let send = Rc4State::from_seed(seed, append_suffix)?;
        let recv = Rc4State::from_seed(seed, append_suffix)?;
        Ok(Self {
            channel,
            seed: seed.to_owned(),
            send: SendTransport { state: send },
            recv: ReceiveTransport { state: recv },
        })
    }

    /// Builds the first, still-clear `c_encrypt_start` frame.
    ///
    /// Sequence is 0 and the body is the channel's message id followed by the
    /// seed as a native `string` (`fields::encode_string`, i.e. `strlen + 1`
    /// with the terminating NUL). This does not consume any cipher state.
    pub fn seed_frame(&self) -> Result<ClearFrame, TransportError> {
        let (message_id, _) = channel_params(self.channel);
        let mut body = wire::encode_message_id(message_id)?;
        body.extend(fields::encode_string(self.seed.as_bytes())?);
        Ok(ClearFrame { sequence: 0, body })
    }

    /// Move the existing cipher states to independent reader and writer owners.
    pub fn split(self) -> (SendTransport, ReceiveTransport) {
        (self.send, self.recv)
    }
}

pub struct SendTransport {
    state: Rc4State,
}

pub struct ReceiveTransport {
    state: Rc4State,
}

impl SendTransport {
    pub fn encrypt_frame(&mut self, sequence: u32, body: &[u8]) -> Result<Vec<u8>, TransportError> {
        let mut encoded = Vec::with_capacity(body.len() + 6);
        self.append_encrypted(&mut encoded, sequence, body)?;
        Ok(encoded)
    }

    pub(crate) fn append_encrypted(
        &mut self, encoded: &mut Vec<u8>, sequence: u32, body: &[u8],
    ) -> Result<(), TransportError> {
        wire::append_frame(encoded, sequence, body)?;
        let start = encoded.len() - body.len();
        self.state.apply(&mut encoded[start..]);
        Ok(())
    }
}

impl ReceiveTransport {
    /// Advance only the incoming cipher stream.
    pub fn decrypt_frame(&mut self, frame: &mut ClearFrame) {
        self.state.apply(&mut frame.body);
    }
}

/// Draws a fresh per-connection seed from the OS and returns it as lowercase
/// hex. Never derived from time or any fixed constant.
pub fn generate_seed() -> Result<String, TransportError> {
    let mut bytes = [0u8; SEED_BYTES];
    getrandom::fill(&mut bytes).map_err(TransportError::Entropy)?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut seed = String::with_capacity(SEED_BYTES * 2);
    for byte in bytes {
        seed.push(HEX[usize::from(byte >> 4)] as char);
        seed.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    Ok(seed)
}


