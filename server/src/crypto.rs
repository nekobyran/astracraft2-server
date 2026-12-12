//! Original-protocol TCP body stream cipher.
//!
//! Recovered from the reviewed original ARM64 client (see
                                                                                 //! the key initializes a persistent RC4 state, and only the frame body is
//! encrypted while the header stays clear. Send and receive each hold their own
//! state derived from the same seed.
//!
//! RC4 KSA/PRGA is a standard, documented algorithm. The implementation here is
//! written from the algorithm description; its structure was cross-checked
//! against the RustCrypto `rc4` crate (dual MIT/Apache-2.0):
//! <https://github.com/RustCrypto/stream-ciphers/tree/master/rc4>.

/// Errors returned while expanding a seed or initializing the cipher state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    /// The server-generated seed must not be empty.
    EmptySeed,
    /// The seed must be transmittable as a C string, so it cannot contain NUL.
    NulInSeed,
    /// A derived key must contain at least one byte.
    EmptyKey,
}

impl core::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::EmptySeed => f.write_str("seed must not be empty"),
            Self::NulInSeed => f.write_str("seed must not contain a NUL byte"),
            Self::EmptyKey => f.write_str("key must not be empty"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// Persistent RC4 stream state.
pub struct Rc4State {
    s: [u8; 256],
    i: u8,
    j: u8,
}

/// Expands a seed into the RC4 key used by the original client.
///
/// When `append_suffix` is set the four bytes `d0ef` are appended first. The
/// bytes are then read in reverse order; element `i` is rotated right by
/// `i % 5` bits and XORed with `0x7e`.
pub fn derive_key(seed: &str, append_suffix: bool) -> Result<Vec<u8>, CryptoError> {
    if seed.is_empty() {
        return Err(CryptoError::EmptySeed);
    }
    if seed.as_bytes().contains(&0) {
        return Err(CryptoError::NulInSeed);
    }

    let mut source = Vec::with_capacity(seed.len() + if append_suffix { 4 } else { 0 });
    source.extend_from_slice(seed.as_bytes());
    if append_suffix {
        source.extend_from_slice(b"d0ef");
    }

    let key = source
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &value)| value.rotate_right((i % 5) as u32) ^ 0x7e)
        .collect();
    Ok(key)
}

impl Rc4State {
    /// Builds a state from an explicit key using the standard RC4 key schedule.
    pub fn from_key(key: &[u8]) -> Result<Self, CryptoError> {
        if key.is_empty() {
            return Err(CryptoError::EmptyKey);
        }

        let mut s = [0u8; 256];
        for (i, slot) in s.iter_mut().enumerate() {
            *slot = i as u8;
        }

        let mut j = 0u8;
        for i in 0..256usize {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
            s.swap(i, usize::from(j));
        }

        Ok(Self { s, i: 0, j: 0 })
    }

    /// Builds a state from the original protocol seed.
    pub fn from_seed(seed: &str, append_suffix: bool) -> Result<Self, CryptoError> {
        let key = derive_key(seed, append_suffix)?;
        Self::from_key(&key)
    }

    /// XORs `buf` with the keystream, preserving state across calls.
    pub fn apply(&mut self, buf: &mut [u8]) {
        for byte in buf.iter_mut() {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[usize::from(self.i)]);
            self.s.swap(usize::from(self.i), usize::from(self.j));
            let index = self.s[usize::from(self.i)].wrapping_add(self.s[usize::from(self.j)]);
            *byte ^= self.s[usize::from(index)];
        }
    }
}


