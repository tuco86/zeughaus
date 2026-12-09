//! Output in batches: a program that writes line by line hands the PTY a
//! few bytes per read, and every recorded output call is a frame to every
//! viewer and a message in every editor. Output that follows a batch within
//! [`BATCH`] waits for the next one; output after a quiet spell, such as the
//! echo of a key, goes out at once.

use std::time::{Duration, Instant};

/// The shortest time between two batches.
pub const BATCH: Duration = Duration::from_millis(8);

/// The most bytes one batch holds before it goes out early.
pub const MAX_BATCH: usize = 1 << 20;

/// Output not recorded yet, and when the last batch went out.
pub struct Batcher {
    pending: Vec<u8>,
    last: Option<Instant>,
}

impl Batcher {
    pub fn new() -> Batcher {
        Batcher {
            pending: Vec::new(),
            last: None,
        }
    }

    /// Takes `bytes` read at `now`; answers the batch to record now, if any.
    pub fn push(&mut self, bytes: &[u8], now: Instant) -> Option<Vec<u8>> {
        self.pending.extend_from_slice(bytes);
        let quiet = self.last.is_none_or(|last| now >= last + BATCH);
        (quiet || self.pending.len() >= MAX_BATCH).then(|| self.take(now))
    }

    /// When the waiting output is due, if any waits.
    pub fn due(&self) -> Option<Instant> {
        if self.pending.is_empty() {
            return None;
        }
        self.last.map(|last| last + BATCH)
    }

    /// The waiting output, as the batch that goes out at `now`.
    pub fn take(&mut self, now: Instant) -> Vec<u8> {
        self.last = Some(now);
        std::mem::take(&mut self.pending)
    }

    /// Whether output waits.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_after_a_quiet_spell_goes_out_at_once() {
        let start = Instant::now();
        let mut batcher = Batcher::new();
        assert_eq!(batcher.push(b"a", start), Some(b"a".to_vec()));
        let later = start + BATCH * 3;
        assert_eq!(batcher.push(b"b", later), Some(b"b".to_vec()));
        assert_eq!(batcher.due(), None);
    }

    #[test]
    fn a_burst_waits_for_the_next_batch_in_one_piece() {
        let start = Instant::now();
        let mut batcher = Batcher::new();
        assert_eq!(batcher.push(b"1\r\n", start), Some(b"1\r\n".to_vec()));
        let soon = start + BATCH / 4;
        assert_eq!(batcher.push(b"2\r\n", soon), None);
        assert_eq!(batcher.push(b"3\r\n", soon), None);
        assert_eq!(batcher.due(), Some(start + BATCH));
        assert_eq!(batcher.take(start + BATCH), b"2\r\n3\r\n".to_vec());
        assert!(batcher.is_empty());
        assert_eq!(batcher.due(), None);
    }

    #[test]
    fn a_full_batch_goes_out_early() {
        let start = Instant::now();
        let mut batcher = Batcher::new();
        batcher.push(b"x", start);
        let big = vec![b'y'; MAX_BATCH];
        let out = batcher.push(&big, start + BATCH / 2).expect("a full batch");
        assert_eq!(out.len(), MAX_BATCH);
    }
}
