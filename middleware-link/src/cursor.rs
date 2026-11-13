//! Bounds-checked sequential writer over a caller-provided byte slice.
//!
//! Every encoder in this crate writes through [`Cursor`], so a buffer that
//! is too small surfaces as [`Overflow`] instead of an out-of-bounds panic
//! or a silently truncated output. The cursor never writes past the end of
//! its slice; on overflow the bytes already written are left in place and
//! the caller discards them by propagating the error.

/// The output slice ran out of space before the value was complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Overflow;

/// Sequential writer that tracks how many bytes of `buf` are filled.
pub(crate) struct Cursor<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    /// Starts writing at the beginning of `buf`.
    pub(crate) fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Number of bytes written so far.
    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    /// Appends `bytes`, or fails without writing if they do not fit.
    pub(crate) fn put(&mut self, bytes: &[u8]) -> Result<(), Overflow> {
        let dest = self.reserve(bytes.len())?;
        dest.copy_from_slice(bytes);
        Ok(())
    }

    /// Appends one byte.
    pub(crate) fn put_u8(&mut self, byte: u8) -> Result<(), Overflow> {
        self.put(&[byte])
    }

    /// Claims the next `len` bytes and returns them for the caller to fill.
    pub(crate) fn reserve(&mut self, len: usize) -> Result<&mut [u8], Overflow> {
        let end = self.pos.checked_add(len).ok_or(Overflow)?;
        let dest = self.buf.get_mut(self.pos..end).ok_or(Overflow)?;
        self.pos = end;
        Ok(dest)
    }
}

// test code: a panic is a test failure, which is the intended reporting mechanism
#[cfg_attr(test, allow(clippy::expect_used))]
#[cfg(test)]
mod tests {
    use super::*;

    /// Writes stop at the end of the slice with an error; nothing past the
    /// end is touched and the position does not advance on failure.
    /// Verifies: REQ-LNK-022
    #[test]
    fn overflow_is_reported_not_truncated() {
        let mut buf = [0u8; 4];
        let mut c = Cursor::new(&mut buf);
        c.put(&[1, 2, 3]).expect("fits");
        assert_eq!(c.put(&[4, 5]), Err(Overflow));
        assert_eq!(c.position(), 3);
        c.put_u8(9).expect("last byte fits");
        assert_eq!(c.put_u8(0), Err(Overflow));
        assert_eq!(buf, [1, 2, 3, 9]);
    }
}
