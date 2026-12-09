//! What a job said: its archived log as the lines a reader sees, the
//! excerpt of a failed job's log that travels with the result, and the one
//! line of it that names the cause.
//!
//! A run's log is the kraxn log in `log/` of its transcript directory
//! ([`crate::archive`]). Its history rows are the lines a terminal showed,
//! colours, cursor movement and progress bars already applied; the lines
//! still on the screen join them when the log ends. A line is a run of rows
//! joined while a row is wrapped: its text is theirs without trailing
//! blanks, its time the time its first row's text appeared. The excerpt is
//! the last of the lines, led by the first panic when that is further up.

use std::path::Path;

use kraxn::{Reader, RowRecord};
use kraxn_fs::DirStore;

/// Lines an excerpt keeps from the end of the log; a panic further up comes
/// before them.
pub const EXCERPT_LINES: usize = 40;
/// Lines a panic above the last [`EXCERPT_LINES`] brings along, its own
/// line included: the message follows it, up to a blank line.
const PANIC_LINES: usize = 6;
/// Rows read from the end of a log for an excerpt: a test run reports its
/// panic long before it ends.
const EXCERPT_ROWS: u64 = 5_000;
/// Rows read from the start of a log for the time its first line appeared.
const ORIGIN_ROWS: u64 = 64;
/// What a cause line looks like, in order of preference: a panic or a
/// compiler error says more than the `error: test failed` or
/// `test result: FAILED` cargo prints after it. nextest's status lines name
/// the test and come before `error:`, because its closing
/// `error: test run failed` says nothing.
const CAUSES: [&str; 8] = [
    "panicked at",
    "error[",
    "FAIL [",
    "TIMEOUT [",
    "SIGSEGV [",
    "SIGABRT [",
    "error:",
    "FAILED",
];

/// The lines of `rows`, consecutive rows of a log: each with the time its
/// text appeared (microseconds since the UNIX epoch) and its text without
/// trailing blanks. Blank lines at the end are left out: a log that ended
/// froze its screen down to the cursor's line.
pub fn lines(rows: &[RowRecord]) -> Vec<(u64, String)> {
    let mut lines: Vec<(u64, String)> = Vec::new();
    // The last row was wrapped: the next one continues its line.
    let mut continued = false;
    for record in rows {
        let text = record.row.text();
        match lines.last_mut() {
            Some((_, line)) if continued => line.push_str(&text),
            _ => lines.push((record.first_at_micros, text)),
        }
        continued = record.row.wrapped;
    }
    for (_, line) in &mut lines {
        line.truncate(line.trim_end().len());
    }
    while lines.last().is_some_and(|(_, line)| line.is_empty()) {
        lines.pop();
    }
    lines
}

/// The [`lines`] of `rows` that have text: what `ci_log` numbers.
pub fn timed_lines(rows: &[RowRecord]) -> Vec<(u64, String)> {
    let mut lines = lines(rows);
    lines.retain(|(_, line)| !line.is_empty());
    lines
}

fn reader(dir: &Path) -> Result<Reader<DirStore>, String> {
    Reader::open(DirStore::new(dir.join("log")))
        .map_err(|e| format!("cannot read the output of {}: {e}", dir.display()))
}

/// The last at most `max` rows of the log of the transcript in `dir`, from
/// the first one that starts a line, and whether rows before them were not
/// read. Blocks on the store.
pub fn tail_rows(dir: &Path, max: u64) -> Result<(Vec<RowRecord>, bool), String> {
    let reader = reader(dir)?;
    let unreadable = |e: kraxn::Error| format!("cannot read the output of {}: {e}", dir.display());
    let start = reader.history_start().map_err(unreadable)?;
    let end = reader.row_count().map_err(unreadable)?;
    let from = end.saturating_sub(max).max(start);
    if from == start {
        return Ok((reader.row_records(start..end).map_err(unreadable)?, false));
    }
    // The row before the window says whether the first rows in it continue
    // a line that began before it: those are left out.
    let mut rows = reader.row_records(from - 1..end).map_err(unreadable)?;
    let mut skip = 1;
    while skip < rows.len() && rows[skip - 1].row.wrapped {
        skip += 1;
    }
    rows.drain(..skip.min(rows.len()));
    Ok((rows, true))
}

/// When the first line with text of the log of the transcript in `dir`
/// appeared, among its first rows; `None` when none of them has text.
pub fn first_line_at(dir: &Path) -> Result<Option<u64>, String> {
    let reader = reader(dir)?;
    let unreadable = |e: kraxn::Error| format!("cannot read the output of {}: {e}", dir.display());
    let start = reader.history_start().map_err(unreadable)?;
    let rows = reader
        .row_records(start..start.saturating_add(ORIGIN_ROWS))
        .map_err(unreadable)?;
    Ok(timed_lines(&rows).first().map(|&(at, _)| at))
}

/// The text of `lines`, one per line.
fn text(lines: &[(u64, String)]) -> String {
    let mut text = String::new();
    for (_, line) in lines {
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// The last [`EXCERPT_LINES`] lines of `text`, trailing blank lines dropped.
/// When none of them is a panic but an earlier line is, the first panic and
/// its message (up to a blank line, [`PANIC_LINES`] in all) come first,
/// then a line `...`: a test run reports its panic long before it ends.
pub fn excerpt(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut body = lines.as_slice();
    while let Some((last, rest)) = body.split_last()
        && last.trim().is_empty()
    {
        body = rest;
    }
    let start = body.len().saturating_sub(EXCERPT_LINES);
    let tail = &body[start..];
    let panic = |line: &&str| line.contains("panicked at");
    if !tail.iter().any(panic)
        && let Some(first) = body[..start].iter().position(panic)
    {
        let block: Vec<&str> = body[first..start]
            .iter()
            .take(PANIC_LINES)
            .take_while(|line| !line.trim().is_empty())
            .copied()
            .collect();
        return [block.as_slice(), &["..."], tail].concat().join("\n");
    }
    tail.join("\n")
}

/// The first line of `excerpt` that looks like a cause, by the order of
/// [`CAUSES`]. A line ending in `:` (Rust's `panicked at <file>:<line>:`)
/// takes the next line along, which holds the message.
pub fn cause(excerpt: &str) -> Option<String> {
    let lines: Vec<&str> = excerpt.lines().map(str::trim).collect();
    CAUSES.iter().find_map(|pattern| {
        let i = lines.iter().position(|l| l.contains(pattern))?;
        let mut text = lines[i].to_owned();
        if text.ends_with(':')
            && let Some(next) = lines.get(i + 1).filter(|n| !n.is_empty())
        {
            text.push(' ');
            text.push_str(next);
        }
        Some(text)
    })
}

/// The excerpt of the failed run whose transcript is in `dir`, also written
/// to `<dir>/excerpt`. A run is finished once the archive holds the end of
/// its log, so the excerpt is the end of the log. `None` when the log cannot
/// be read.
pub fn extract(dir: &Path) -> Option<String> {
    let (rows, _) = tail_rows(dir, EXCERPT_ROWS).ok()?;
    let excerpt = excerpt(&text(&lines(&rows)));
    if let Err(e) = crate::files::write_atomic(&dir.join("excerpt"), excerpt.as_bytes()) {
        eprintln!("[ci] {}: {e}", dir.display());
    }
    Some(excerpt)
}

/// A whole run's output as plain text, for `zeughaus-ci log`.
pub fn read_log(dir: &Path) -> Result<String, String> {
    let (rows, _) = tail_rows(dir, u64::MAX)?;
    Ok(text(&lines(&rows)))
}

#[cfg(test)]
mod tests {
    use kraxn::{Dimensions, LogId, MemStore, Options, Output, Recorder};

    use super::*;

    /// The rows a log holds after `chunks` were written to a terminal of
    /// `cols` columns, each at its time in seconds, and the log ended.
    fn rows_of(cols: u16, chunks: &[(u64, &[u8])]) -> Vec<RowRecord> {
        let store = MemStore::default();
        let dims = Dimensions { cols, rows: 4 };
        let mut recorder =
            Recorder::create(store.clone(), LogId([7; 16]), dims, 0, Options::default()).unwrap();
        let mut out = Output::default();
        let mut last = 0;
        for &(secs, bytes) in chunks {
            last = secs * 1_000_000;
            recorder.output(last, bytes, &mut out).unwrap();
        }
        recorder.finish(last).unwrap();
        let reader = Reader::open(store).unwrap();
        let rows = reader.history_start().unwrap()..reader.row_count().unwrap();
        reader.row_records(rows).unwrap()
    }

    #[test]
    fn wrapped_rows_are_one_line_without_trailing_blanks() {
        let rows = rows_of(
            10,
            &[(
                1,
                b"0123456789abc\r\n\x1b[41mred  \x1b[0m   \r\n\r\nlast\r\n",
            )],
        );
        assert_eq!(
            lines(&rows),
            [
                (1_000_000, "0123456789abc".to_owned()),
                (1_000_000, "red".to_owned()),
                // A blank line between two lines stays; the cursor's blank
                // line at the end does not.
                (1_000_000, String::new()),
                (1_000_000, "last".to_owned()),
            ]
        );
        assert_eq!(
            timed_lines(&rows),
            [
                (1_000_000, "0123456789abc".to_owned()),
                (1_000_000, "red".to_owned()),
                (1_000_000, "last".to_owned()),
            ]
        );
    }

    /// A step that prints its name and finishes later is one line at the
    /// moment it began, however late the rest of it comes.
    #[test]
    fn a_line_has_the_time_its_text_appeared() {
        let rows = rows_of(
            80,
            &[(1, b"a\r\nb"), (5, b"c\r\n 10%\r100%\r\n"), (9, b"tail")],
        );
        assert_eq!(
            timed_lines(&rows),
            [
                (1_000_000, "a".to_owned()),
                (1_000_000, "bc".to_owned()),
                (5_000_000, "100%".to_owned()),
                (9_000_000, "tail".to_owned()),
            ]
        );
        assert!(lines(&[]).is_empty());
    }

    #[test]
    fn excerpt_keeps_the_last_forty_lines_and_drops_trailing_blank_ones() {
        let mut text: String = (0..60).map(|i| format!("line {i}\n")).collect();
        text.push_str("\n\n");
        let excerpt = excerpt(&text);
        let lines: Vec<&str> = excerpt.lines().collect();
        assert_eq!(lines.len(), EXCERPT_LINES);
        assert_eq!(lines.first(), Some(&"line 20"));
        assert_eq!(lines.last(), Some(&"line 59"));
    }

    /// A line the launcher printed itself (a failed checkout) is the end of
    /// the log like any other.
    #[test]
    fn a_launcher_line_at_the_end_stays_in_the_excerpt() {
        let excerpt = excerpt("one\n[zeughaus-ci] checkout failed\n\n");
        assert_eq!(excerpt, "one\n[zeughaus-ci] checkout failed");
    }

    #[test]
    fn cause_prefers_the_panic_and_joins_its_message() {
        let excerpt = "test experiments::eight_in_time ... FAILED\n\
            thread 'eight_in_time' panicked at crates/infer/tests/experiments.rs:208:5:\n\
            assertion `left == right` failed\n\
            error: test failed, to rerun pass `-p griasdi-infer --test experiments`";
        assert_eq!(
            cause(excerpt).as_deref(),
            Some(
                "thread 'eight_in_time' panicked at crates/infer/tests/experiments.rs:208:5: \
                 assertion `left == right` failed"
            )
        );
    }

    #[test]
    fn cause_prefers_the_compiler_error_over_the_summary() {
        let excerpt = "error[E0425]: cannot find value `x` in this scope\n\
            error: could not compile `zeughaus` (lib) due to 1 previous error";
        assert_eq!(
            cause(excerpt).as_deref(),
            Some("error[E0425]: cannot find value `x` in this scope")
        );
        assert_eq!(cause("all good\nexit 3"), None);
    }

    #[test]
    fn a_panic_above_the_tail_leads_the_excerpt_and_is_the_cause() {
        let mut text =
            "thread 'it::boom' panicked at src/lib.rs:1:2:\nassertion failed: boom\n\n".to_owned();
        for i in 1..=60 {
            text.push_str(&format!(
                "        PASS [   0.001s] ({i}/61) smoke it::ok_{i}\n"
            ));
        }
        text.push_str("        FAIL [   0.002s] (61/61) smoke it::boom\nerror: test run failed\n");
        let excerpt = excerpt(&text);
        let lines: Vec<&str> = excerpt.lines().collect();
        assert_eq!(
            lines[..3],
            [
                "thread 'it::boom' panicked at src/lib.rs:1:2:",
                "assertion failed: boom",
                "..."
            ]
        );
        assert_eq!(lines.len(), 3 + EXCERPT_LINES);
        assert_eq!(lines.last(), Some(&"error: test run failed"));
        assert_eq!(
            cause(&excerpt).as_deref(),
            Some("thread 'it::boom' panicked at src/lib.rs:1:2: assertion failed: boom")
        );
    }

    #[test]
    fn a_failed_test_line_is_the_cause_over_the_summary() {
        let excerpt = "PASS ...\n        FAIL [   0.769s] (1958/2554) griasdi-screen::it \
                       capture::a_new_resolution\nerror: test run failed";
        assert_eq!(
            cause(excerpt).as_deref(),
            Some("FAIL [   0.769s] (1958/2554) griasdi-screen::it capture::a_new_resolution")
        );
    }

    /// Tests that touch the filesystem: the integration tier.
    mod io {
        use super::*;

        fn scratch(name: &str) -> std::path::PathBuf {
            let dir =
                std::env::temp_dir().join(format!("zci-excerpt-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            dir
        }

        /// A window that opens inside a wrapped line starts at the next
        /// line, and the excerpt of the log is its end.
        #[test]
        fn the_tail_of_a_stored_log_starts_at_a_line() {
            let dir = scratch("tail");
            let store = DirStore::new(dir.join("log"));
            let dims = Dimensions { cols: 4, rows: 2 };
            let mut recorder =
                Recorder::create(store, LogId([3; 16]), dims, 0, Options::default()).unwrap();
            let mut out = Output::default();
            recorder
                .output(1, b"one\r\nabcdefgh\r\nboom\r\n", &mut out)
                .unwrap();
            recorder.finish(2).unwrap();
            drop(recorder);

            // Rows: one, abcd (wrapped), efgh, boom, and the cursor's blank
            // line the end froze.
            let (rows, truncated) = tail_rows(&dir, 2).unwrap();
            assert!(truncated);
            assert_eq!(timed_lines(&rows), [(1, "boom".to_owned())]);
            // `efgh` continues a line that began before the window.
            let (rows, _) = tail_rows(&dir, 3).unwrap();
            assert_eq!(lines(&rows), [(1, "boom".to_owned())]);
            let (rows, truncated) = tail_rows(&dir, 4).unwrap();
            assert!(truncated);
            assert_eq!(
                lines(&rows),
                [(1, "abcdefgh".to_owned()), (1, "boom".to_owned())]
            );
            assert_eq!(read_log(&dir).unwrap(), "one\nabcdefgh\nboom\n");
            assert_eq!(first_line_at(&dir).unwrap(), Some(1));
            assert_eq!(extract(&dir).as_deref(), Some("one\nabcdefgh\nboom"));
            assert_eq!(
                std::fs::read_to_string(dir.join("excerpt")).unwrap(),
                "one\nabcdefgh\nboom"
            );
            assert!(read_log(&dir.join("missing")).is_err());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
