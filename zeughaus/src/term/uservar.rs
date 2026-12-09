//! A terminal user variable as a program sets it in its output: iTerm2's
//! `ESC ] 1337 ; SetUserVar=<name>=<base64>` ended by BEL or `ESC \`.
//!
//! Live output arrives in chunks of whatever size a read had, so a sequence
//! may be cut anywhere; the scanner carries an unfinished one into the next
//! chunk. It carries at most [`CARRY`] bytes: a longer sequence is no value
//! this editor reads, and dropping it keeps a program that never ends one
//! from growing the carry.

use base64::Engine;

/// The longest unfinished sequence carried into the next chunk, in bytes.
pub const CARRY: usize = 4 << 10;

/// Finds the values one user variable is set to.
#[derive(Debug)]
pub struct Scanner {
    /// `ESC ] 1337;SetUserVar=<name>=`, what a sequence of the variable
    /// starts with.
    marker: Vec<u8>,
    /// The unfinished sequence the last chunk ended in.
    carry: Vec<u8>,
}

impl Scanner {
    pub fn new(name: &str) -> Scanner {
        let mut marker = b"\x1b]1337;SetUserVar=".to_vec();
        marker.extend_from_slice(name.as_bytes());
        marker.push(b'=');
        Scanner {
            marker,
            carry: Vec::new(),
        }
    }

    /// The values `bytes` sets the variable to, decoded, in order; a value
    /// that is not base64 of UTF-8 is skipped.
    pub fn scan(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut found = Vec::new();
        if self.carry.is_empty() {
            let pending = scan(&self.marker, bytes, &mut found);
            self.keep(bytes, pending);
        } else {
            // Only after a chunk that ended inside a sequence: the next one
            // is joined to it.
            let mut joined = std::mem::take(&mut self.carry);
            joined.extend_from_slice(bytes);
            let pending = scan(&self.marker, &joined, &mut found);
            self.keep(&joined, pending);
        }
        found
    }

    /// Carries what `buf` holds from `pending` on, when it is short enough.
    fn keep(&mut self, buf: &[u8], pending: Option<usize>) {
        self.carry.clear();
        if let Some(start) = pending
            && buf.len() - start <= CARRY
        {
            self.carry.extend_from_slice(&buf[start..]);
        }
    }
}

/// How a sequence's value ends.
enum End {
    /// At this offset, with a terminator this long.
    At(usize, usize),
    /// An `ESC` that starts no `ESC \` at this offset aborts the sequence.
    Aborted(usize),
    /// Not within what arrived.
    Missing,
}

fn end_of(value: &[u8]) -> End {
    for (at, byte) in value.iter().enumerate() {
        match byte {
            0x07 => return End::At(at, 1),
            0x1b => {
                return match value.get(at + 1) {
                    Some(b'\\') => End::At(at, 2),
                    Some(_) => End::Aborted(at),
                    None => End::Missing,
                };
            }
            _ => {}
        }
    }
    End::Missing
}

/// Collects the values the sequences in `buf` set into `found`; the offset
/// of a sequence `buf` ends inside of, if any.
fn scan(marker: &[u8], buf: &[u8], found: &mut Vec<String>) -> Option<usize> {
    let mut at = 0;
    while let Some(offset) = buf[at..].iter().position(|&b| b == 0x1b) {
        let start = at + offset;
        let tail = &buf[start..];
        let shared = tail.len().min(marker.len());
        if tail[..shared] != marker[..shared] {
            at = start + 1;
            continue;
        }
        if tail.len() < marker.len() {
            return Some(start);
        }
        let value = &tail[marker.len()..];
        match end_of(value) {
            End::At(end, terminator) => {
                if let Some(text) = decode(&value[..end]) {
                    found.push(text);
                }
                at = start + marker.len() + end + terminator;
            }
            End::Aborted(end) => at = start + marker.len() + end,
            End::Missing => return Some(start),
        }
    }
    None
}

fn decode(value: &[u8]) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(name: &str, value: &str, terminator: &str) -> Vec<u8> {
        let encoded = base64::engine::general_purpose::STANDARD.encode(value);
        format!("\x1b]1337;SetUserVar={name}={encoded}{terminator}").into_bytes()
    }

    /// A read may end anywhere in a sequence, in its marker or in its value:
    /// the value is found once, in the chunk that completes it.
    #[test]
    fn a_sequence_cut_across_three_chunks_is_found_once() {
        let mut bytes = b"before ".to_vec();
        bytes.extend(set("zeughaus_show", "{\"v\":1}", "\x07"));
        bytes.extend(b" after");
        let mut scanner = Scanner::new("zeughaus_show");
        assert!(scanner.scan(&bytes[..12]).is_empty());
        assert!(scanner.scan(&bytes[12..30]).is_empty());
        assert_eq!(scanner.scan(&bytes[30..]), ["{\"v\":1}"]);
        assert!(scanner.scan(b"more output").is_empty());
    }

    /// Both terminators end a value, and another variable's sequence, an
    /// aborted one and a value that is no base64 set nothing.
    #[test]
    fn only_the_variable_and_whole_values_count() {
        let mut bytes = set("zeughaus_agent", "{}", "\x07");
        bytes.extend(b"\x1b]1337;SetUserVar=zeughaus_show=e30\x1bc");
        bytes.extend(b"\x1b]1337;SetUserVar=zeughaus_show=!!\x07");
        bytes.extend(set("zeughaus_show", "a", "\x1b\\"));
        bytes.extend(set("zeughaus_show", "b", "\x07"));
        let mut scanner = Scanner::new("zeughaus_show");
        assert_eq!(scanner.scan(&bytes), ["a", "b"]);
    }

    /// A sequence that never ends within the carry is dropped, and the
    /// scanner keeps finding the next one.
    #[test]
    fn an_endless_sequence_is_not_carried() {
        let mut scanner = Scanner::new("zeughaus_show");
        let mut endless = b"\x1b]1337;SetUserVar=zeughaus_show=".to_vec();
        endless.extend(std::iter::repeat_n(b'A', CARRY));
        assert!(scanner.scan(&endless).is_empty());
        assert!(scanner.carry.is_empty());
        assert_eq!(scanner.scan(&set("zeughaus_show", "c", "\x07")), ["c"]);
    }
}
