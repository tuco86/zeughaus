//! Masks a terminal's secret values in its output before the recorder sees
//! it: every occurrence becomes as many `*` bytes, so the log, every viewer
//! and every copy of the log only ever hold the masked bytes.
//!
//! A value can be cut between two reads of the PTY, so a tail that could
//! still grow into a value is held back until enough output follows; a tail
//! that begins no value is shown at once. Nothing releases a held tail on a
//! timer: a program that stops in the middle of a value shows that tail once
//! it writes more, or once it exits. What begins no value, a terminal query
//! such as the cursor position ConPTY asks for at every start, reaches the
//! recorder that answers it.

/// Values shorter than this are not masked: they would hide ordinary
/// words, and a secret that short protects nothing.
pub const MIN_MASK_BYTES: usize = 4;

pub struct Masker {
    /// Longest first, so a value inside a longer one is masked by both.
    masks: Vec<Vec<u8>>,
    /// Bytes held back: a tail that begins a value, so at most the longest
    /// value's length minus one.
    held: Vec<u8>,
}

impl Masker {
    pub fn new(secrets: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Masker {
        let mut masks: Vec<Vec<u8>> = secrets
            .into_iter()
            .map(|s| s.as_ref().to_vec())
            .filter(|s| s.len() >= MIN_MASK_BYTES)
            .collect();
        masks.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        masks.dedup();
        Masker {
            masks,
            held: Vec::new(),
        }
    }

    /// The masked output that is safe to show, continuing where the last
    /// call ended.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.masks.is_empty() {
            return bytes.to_vec();
        }
        let mut buf = std::mem::take(&mut self.held);
        buf.extend_from_slice(bytes);
        self.mask(&mut buf);
        let start = self.value_start(&buf);
        self.held = buf.split_off(start);
        buf
    }

    /// What is held back: the program ended, so nothing follows. A tail that
    /// begins a value is masked too, so not even a value's start is shown.
    pub fn flush(&mut self) -> Vec<u8> {
        let mut tail = std::mem::take(&mut self.held);
        let start = self.value_start(&tail);
        tail[start..].fill(b'*');
        tail
    }

    /// Where the earliest tail of `buf` that a value begins with starts, or
    /// its end: no occurrence still to be completed starts before it.
    fn value_start(&self, buf: &[u8]) -> usize {
        let longest = self.masks.first().map_or(0, Vec::len);
        (buf.len().saturating_sub(longest.saturating_sub(1))..buf.len())
            .find(|&at| {
                let rest = &buf[at..];
                self.masks.iter().any(|mask| mask.starts_with(rest))
            })
            .unwrap_or(buf.len())
    }

    /// Replaces every occurrence of a value in `buf`.
    fn mask(&self, buf: &mut [u8]) {
        let mut hit = vec![false; buf.len()];
        let mut any = false;
        for mask in &self.masks {
            for at in 0..=buf.len().saturating_sub(mask.len()) {
                if buf[at..].starts_with(mask) {
                    hit[at..at + mask.len()].fill(true);
                    any = true;
                }
            }
        }
        if any {
            for (byte, hit) in buf.iter_mut().zip(hit) {
                if hit {
                    *byte = b'*';
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pushes `input` in pieces of `step` bytes, then flushes.
    fn run(masks: &[&str], input: &[u8], step: usize) -> Vec<u8> {
        let mut masker = Masker::new(masks);
        let mut out = Vec::new();
        for piece in input.chunks(step) {
            out.extend(masker.push(piece));
            assert!(masker.held.len() < masks.iter().map(|m| m.len()).max().unwrap_or(1));
        }
        out.extend(masker.flush());
        out
    }

    #[test]
    fn a_value_split_across_three_pushes_is_masked() {
        let mut masker = Masker::new(["abc12345"]);
        let mut out = masker.push(b"token: ab");
        out.extend(masker.push(b"c12"));
        out.extend(masker.push(b"345 done\r\n"));
        out.extend(masker.flush());
        assert_eq!(out, b"token: ******** done\r\n");
    }

    #[test]
    fn every_split_of_the_stream_masks_the_same() {
        let input = b"xabc12345y other-secret-value z";
        for step in 1..=input.len() {
            let out = run(&["abc12345", "other-secret-value"], input, step);
            assert_eq!(out, b"x********y ****************** z", "step {step}");
        }
    }

    #[test]
    fn the_bytes_held_back_never_exceed_the_longest_value_less_one() {
        let mut masker = Masker::new(["abcd", "abcdefgh"]);
        for chunk in [&b"0123456789"[..], b"a", b"ab", b"xyz"] {
            masker.push(chunk);
            assert!(masker.held.len() <= 7, "{}", masker.held.len());
        }
    }

    #[test]
    fn only_a_tail_that_begins_a_value_waits_for_more() {
        let mut masker = Masker::new(["abcd"]);
        assert_eq!(masker.push(b"done: x"), b"done: x");
        assert!(masker.flush().is_empty());
        let mut masker = Masker::new(["abcd"]);
        assert_eq!(masker.push(b"done: ab"), b"done: ");
        assert_eq!(masker.flush(), b"**");
    }

    /// ConPTY asks for the cursor position at every start and waits for
    /// the answer before the program runs.
    #[test]
    fn a_query_at_the_end_of_the_output_is_not_held_back() {
        let mut masker = Masker::new(["s3cr3t-value"]);
        assert_eq!(masker.push(b"\x1b[6n"), b"\x1b[6n");
        assert_eq!(masker.push(b"x s3cr3t"), b"x ");
        assert_eq!(masker.push(b"-value y"), b"************ y");
    }

    #[test]
    fn short_values_and_no_values_pass_everything_through() {
        let mut masker = Masker::new(["abc"]);
        assert_eq!(masker.push(b"abc abc"), b"abc abc");
        assert!(masker.flush().is_empty());
    }
}
