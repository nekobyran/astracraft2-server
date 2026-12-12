//! Reviewed original-client **UDP datagram outer codec** (client -> server).
//!
//! Scope is deliberately narrower than "UDP support". This module only models the
//! 8-byte outer header that the original ARM64 client builds before `sendmsg` in
//! `0x9417fc`, plus the two pure helpers around it:
//!
//! | off | size | field    | evidence |
//! |-----|------|----------|----------|
                                                                                                                                                                                                                                                                                                                                                                                                                                                                       //!
//! Checksum is CRC-16/CCITT (poly `0x1021`, MSB-first, no reflection, no final xor,
//! i.e. the XMODEM variant) over the payload only, seeded from `conn+0x27b0`.
//! `0x93f5f8` proves the seed for that field is `crc16(id_word, init 0)` over the
//! little-endian bytes of the `+0` word, so [`derive_seed`] exposes exactly that.
//!
//! **What this module does NOT prove (kept explicit, never faked):**
//! * It is not a general `UdpPacket`. The original *receive* path parses a
//!   different 4-byte header (flags at +0, crc16 at +2, payload at +4) inside
//!   `0x941dac` / `0x941bf4`, behind a reassembly queue (`0x941100` -> `0x926700`
//!   -> `0x95c750`). [`decode`] is only the inverse of the client-send contract.
//! * `conn+0x12d0` is now traced: Game57 `c_udp_init(mediator_id, enable_fec, mtu)`
//!   in `net/game_server_call_func.nxs` hands the id to `get_game_net().init_udp()`,
//!   `net_connect.nxs` calls `network.init_udp(handle, mediator_id)`, and native
//!   `0x91a0b0` -> `0x931060` -> `0x93f3d0` stores it at `+0x12d0` before seeding
//!   `+0x27b0` (see `ReferenceData/native-udp-receive-20261029/README.md`).
//!   The server-send counterpart is [`crate::udp_downlink`].
//! * No ARQ / retransmit / fragment layer was observed here; that is absence of
//!   evidence, not proof that none exists. Do not claim a usable UDP session.
//!
//! Goldens are embedded in this file's tests. Regenerate/verify them with
//! `python tools/native_udp_fixture.py --output <tmp.json>` and
//! `python -m unittest tests.test_native_udp_fixture`. That tool executes only the
//! reviewed `0x9417fc` branch and `0x93f5f8` leaf in Unicorn with
//! `memcpy`/`sendmsg`/`errno` hooked; no socket, engine, or account is touched.

use std::fmt;

/// Bytes in the client-send outer header.
pub const HEADER_LEN: usize = 8;
/// Fixed `0x2710` send buffer at `conn+0x27c8` minus the 8-byte header.
pub const MAX_PAYLOAD: usize = 0x2710 - HEADER_LEN;

/// Flag bits the client sets from its `w3`/`w4` arguments (`0x941828`/`0x94183c`).
pub const FLAG_BIT3: u8 = 0x08;
pub const FLAG_BIT4: u8 = 0x10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramError {
    /// Datagram shorter than the 8-byte header.
    TruncatedHeader,
    /// Payload exceeds the native 10000-byte send buffer.
    PayloadTooLarge,
    /// Stored checksum does not match the payload under the given seed.
    ChecksumMismatch,
}

impl fmt::Display for DatagramError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::TruncatedHeader => "UDP datagram shorter than the 8-byte client header",
            Self::PayloadTooLarge => "UDP payload exceeds the native 9992-byte limit",
            Self::ChecksumMismatch => "UDP payload checksum does not match the header",
        })
    }
}

impl std::error::Error for DatagramError {}

/// The 8-byte outer header of one client-send datagram.
///
/// Fields are explicit inputs on purpose: the `+0` id word and the `+6` seed are
/// supplied by the caller instead of assumed from a handshake constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatagramHeader {
    pub id_word: u32,
    pub flags: u8,
    /// Always 0 for the reviewed `0x9417fc` path; not a global invariant.
    pub reserved: u8,
    pub checksum: u16,
}

/// Decoded client-send datagram: header plus payload bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Datagram {
    pub header: DatagramHeader,
    pub payload: Vec<u8>,
}

const fn crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut index = 0usize;
    while index < 256 {
        let mut value = (index as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 0x8000 != 0 {
                (value << 1) ^ 0x1021
            } else {
                value << 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

static CRC16_TABLE: [u16; 256] = crc16_table();

/// CRC-16/CCITT (XMODEM): poly `0x1021`, MSB-first, no reflection, no final xor.
///
/// Mirrors the loop at `0x941884`: `crc = (crc << 8) ^ table[((crc >> 8) ^ b) & 0xFF]`,
/// seeded with the current checksum value (`conn+0x27b0`).
pub fn crc16_ccitt(data: &[u8], seed: u16) -> u16 {
    let mut crc = seed;
    for &byte in data {
        let index = ((crc >> 8) ^ u16::from(byte)) & 0xFF;
        crc = (crc << 8) ^ CRC16_TABLE[index as usize];
    }
    crc
}

/// Seed stored at `conn+0x27b0`: `crc16(id_word little-endian, init 0)`.
///
/// This is exactly the computation in `0x93f5f8` over the four bytes of
/// `conn+0x12d0`. It is *not* a claim about how the id word itself is chosen.
pub fn derive_seed(id_word: u32) -> u16 {
    crc16_ccitt(&id_word.to_le_bytes(), 0)
}

/// Encodes one client-send datagram: `header || payload`.
pub fn encode(
    id_word: u32,
    flags: u8,
    seed: u16,
    payload: &[u8],
) -> Result<Vec<u8>, DatagramError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(DatagramError::PayloadTooLarge);
    }
    let checksum = crc16_ccitt(payload, seed);
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&id_word.to_le_bytes());
    out.push(flags);
    out.push(0); // reserved byte, 0x941868
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Encodes with the header's own checksum seed derived from `id_word`.
///
/// Convenience for the evidenced pairing where the sender seeds the checksum with
/// `derive_seed(id_word)`.
pub fn encode_with_derived_seed(
    id_word: u32,
    flags: u8,
    payload: &[u8],
) -> Result<Vec<u8>, DatagramError> {
    encode(id_word, flags, derive_seed(id_word), payload)
}

/// Splits a datagram into header and payload without verifying the checksum.
pub fn split_header(datagram: &[u8]) -> Result<Datagram, DatagramError> {
    if datagram.len() < HEADER_LEN {
        return Err(DatagramError::TruncatedHeader);
    }
    let header = DatagramHeader {
        id_word: u32::from_le_bytes([datagram[0], datagram[1], datagram[2], datagram[3]]),
        flags: datagram[4],
        reserved: datagram[5],
        checksum: u16::from_le_bytes([datagram[6], datagram[7]]),
    };
    Ok(Datagram {
        header,
        payload: datagram[HEADER_LEN..].to_vec(),
    })
}

/// Inverse of [`encode`] for the client-send contract, verifying the checksum.
///
/// This is intentionally *not* presented as the original client's receive entry
/// point; that path consumes a different 4-byte header (see the module docs).
pub fn decode(datagram: &[u8], seed: u16) -> Result<Datagram, DatagramError> {
    let parsed = split_header(datagram)?;
    let actual = crc16_ccitt(&parsed.payload, seed);
    if actual != parsed.header.checksum {
        return Err(DatagramError::ChecksumMismatch);
    }
    Ok(parsed)
}


