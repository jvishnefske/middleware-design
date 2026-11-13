//! Standard (RFC 4648 §4) base64 encoder over caller buffers.
//!
//! Only encoding is needed: the server encodes the SHA-1 digest for
//! `Sec-WebSocket-Accept`, and the client encodes its random 16-byte nonce
//! for `Sec-WebSocket-Key`. Output is padded with `=`. The encoder walks
//! the input in 3-byte chunks, so it runs in time linear in the input and
//! never allocates.

use crate::cursor::{Cursor, Overflow};

/// Number of base64 characters for `input_len` bytes, padding included,
/// or `None` if it overflows `usize`.
pub(crate) const fn encoded_len(input_len: usize) -> Option<usize> {
    match input_len.checked_add(2) {
        Some(n) => (n / 3).checked_mul(4),
        None => None,
    }
}

/// Encodes `input` into the front of `out` and returns the number of
/// characters written ([`encoded_len`] of the input).
///
/// # Errors
///
/// [`Overflow`] if `out` is shorter than [`encoded_len`]; nothing past
/// `out`'s end is written.
pub(crate) fn encode(input: &[u8], out: &mut [u8]) -> Result<usize, Overflow> {
    let mut cursor = Cursor::new(out);
    for chunk in input.chunks(3) {
        let b0 = chunk.first().copied().unwrap_or(0);
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let quad = [
            symbol(b0 >> 2),
            symbol(((b0 & 0x03) << 4) | (b1 >> 4)),
            symbol(((b1 & 0x0f) << 2) | (b2 >> 6)),
            symbol(b2 & 0x3f),
        ];
        // A 1-byte chunk yields 2 symbols, a 2-byte chunk 3, a full chunk 4.
        let keep = chunk.len().saturating_add(1);
        for (i, sym) in (0usize..).zip(quad) {
            cursor.put_u8(if i < keep { sym } else { b'=' })?;
        }
    }
    Ok(cursor.position())
}

/// Maps a 6-bit value to its base64 symbol. Only the low six bits of
/// `value` are used.
fn symbol(value: u8) -> u8 {
    let v = value & 0x3f;
    match v {
        0..=25 => b'A' + v,
        26..=51 => b'a' + (v - 26),
        52..=61 => b'0' + (v - 52),
        62 => b'+',
        _ => b'/',
    }
}

/// True if `byte` is one of the 64 base64 symbols (padding excluded).
pub(crate) fn is_symbol(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/'
}

// test code: a panic is a test failure, which is the intended reporting mechanism
#[cfg_attr(test, allow(clippy::expect_used))]
#[cfg(test)]
mod tests {
    use super::*;

    fn enc(input: &[u8]) -> ([u8; 64], usize) {
        let mut out = [0u8; 64];
        let n = encode(input, &mut out).expect("fits");
        (out, n)
    }

    /// RFC 4648 §10 test vectors, covering all three padding cases.
    /// Verifies: REQ-LNK-020
    #[test]
    fn rfc4648_vectors() {
        let vectors: [(&[u8], &[u8]); 7] = [
            (b"", b""),
            (b"f", b"Zg=="),
            (b"fo", b"Zm8="),
            (b"foo", b"Zm9v"),
            (b"foob", b"Zm9vYg=="),
            (b"fooba", b"Zm9vYmE="),
            (b"foobar", b"Zm9vYmFy"),
        ];
        for (input, expected) in vectors {
            let (out, n) = enc(input);
            assert_eq!(out.get(..n), Some(expected));
            assert_eq!(encoded_len(input.len()), Some(n));
        }
    }

    /// Every 6-bit value maps to the RFC alphabet, and `is_symbol` accepts
    /// exactly those symbols.
    /// Verifies: REQ-LNK-020
    #[test]
    fn alphabet_is_complete() {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        for (v, expected) in (0u8..).zip(alphabet.iter()) {
            assert_eq!(symbol(v), *expected);
        }
        for b in 0..=u8::MAX {
            assert_eq!(is_symbol(b), alphabet.contains(&b));
        }
    }

    /// A too-small output is an error, not a truncated encoding.
    /// Verifies: REQ-LNK-022
    #[test]
    fn short_output_is_rejected() {
        let mut out = [0u8; 3];
        assert_eq!(encode(b"f", &mut out), Err(Overflow));
        assert_eq!(encoded_len(usize::MAX), None);
    }
}
