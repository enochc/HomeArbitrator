//! The last few kilobytes of log lines, kept in RAM so `GET /log` can show
//! them over Wi-Fi without a USB cable.
//!
//! Plain `core` only, tested on the host in `beacon-tests/`.

/// A byte ring that drops the oldest bytes when full.
pub struct Ring<const N: usize> {
    buf: [u8; N],
    start: usize,
    len: usize,
}

impl<const N: usize> Ring<N> {
    pub const fn new() -> Self {
        Ring { buf: [0; N], start: 0, len: 0 }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        // Only the last N bytes of an oversized write can be kept.
        let bytes = &bytes[bytes.len().saturating_sub(N)..];
        for &b in bytes {
            let end = (self.start + self.len) % N;
            self.buf[end] = b;
            if self.len == N {
                self.start = (self.start + 1) % N;
            } else {
                self.len += 1;
            }
        }
    }

    /// Copy the contents, oldest first, starting at a line boundary when the
    /// oldest bytes were cut off. Returns how many bytes were written.
    pub fn copy_to(&self, out: &mut [u8]) -> usize {
        let mut skip = 0;
        if self.len == N {
            // The first line is probably partial; start after its newline.
            while skip < self.len && self.buf[(self.start + skip) % N] != b'\n' {
                skip += 1;
            }
            skip = (skip + 1).min(self.len);
        }
        let n = (self.len - skip).min(out.len());
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = self.buf[(self.start + skip + i) % N];
        }
        n
    }
}

impl<const N: usize> Default for Ring<N> {
    fn default() -> Self {
        Self::new()
    }
}
