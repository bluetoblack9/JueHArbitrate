//! Fixed-capacity circular output buffer with monotonic absolute byte offsets.

use super::DEFAULT_RING_CAP;

#[derive(Debug)]
pub(crate) struct RingBuffer {
    buf: Vec<u8>,
    cap: usize,
    total: u64,
}

impl RingBuffer {
    pub(crate) fn new(cap: usize) -> Self {
        let cap = if cap == 0 { DEFAULT_RING_CAP } else { cap };
        Self {
            buf: Vec::with_capacity(cap.min(64 * 1024)),
            cap,
            total: 0,
        }
    }

    pub(crate) fn write(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.total = self.total.saturating_add(data.len() as u64);
        if data.len() >= self.cap {
            self.buf.clear();
            self.buf.extend_from_slice(&data[data.len() - self.cap..]);
            return;
        }
        let overflow = (self.buf.len() + data.len()).saturating_sub(self.cap);
        if overflow > 0 {
            self.buf.drain(..overflow);
        }
        self.buf.extend_from_slice(data);
    }

    /// Reads bytes written since absolute cursor `cur`.
    /// Returns `(window, new_cur, dropped_bytes)`.
    pub(crate) fn read_from(&self, cur: u64) -> (Vec<u8>, u64, u64) {
        let oldest = self.total.saturating_sub(self.buf.len() as u64);
        if cur >= self.total {
            return (Vec::new(), self.total, 0);
        }
        if cur < oldest {
            let dropped = oldest - cur;
            return (self.buf.clone(), self.total, dropped);
        }
        let start = (cur - oldest) as usize;
        (self.buf[start..].to_vec(), self.total, 0)
    }

    /// Returns a copy of the entire retained tail window.
    pub(crate) fn snapshot(&self) -> Vec<u8> {
        self.buf.clone()
    }

    pub(crate) fn total(&self) -> u64 {
        self.total
    }
}
