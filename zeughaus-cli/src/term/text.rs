//! A kraxn session's screen and history rows as plain text.
//!
//! A restore and a page of rows are VT bytes for a terminal of `Target`'s
//! features; they are drawn into an `alacritty_terminal` grid (the emulator
//! `iced_kraxn` draws them with) and read back cell by cell. The session is
//! joined for `Target::BASIC`, so no image records or OSC state arrive.

use alacritty_terminal::Term;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions as _, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::Config;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::vte::ansi::Processor;
use kraxn::Dimensions;

/// History rows drawn at a time: each page is a grid of its own.
pub const PAGE: u64 = 256;

/// Draws `bytes` into `term`, the parts a synchronized update (mode 2026)
/// would hold back included.
fn draw(term: &mut Term<VoidListener>, bytes: &[u8]) {
    let mut parser: Processor = Processor::default();
    parser.advance(term, bytes);
    if parser.sync_bytes_count() > 0 {
        parser.stop_sync(term);
    }
}

/// A grid line's text, trailing blanks kept, and whether it wraps onto the
/// next line.
fn raw_line(row: &Row<Cell>, cols: usize) -> (String, bool) {
    let mut text = String::with_capacity(cols);
    for col in 0..cols {
        let cell = &row[Column(col)];
        // The second half of a wide character, and the blank a wide
        // character left at the end of a line it did not fit on.
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        text.push(cell.c);
        if let Some(extra) = cell.zerowidth() {
            text.extend(extra);
        }
    }
    let wraps = cols > 0 && row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
    (text, wraps)
}

/// The screen a restore draws, one line per screen row with trailing blanks
/// trimmed, and without the blank rows below the last one written.
pub fn screen(bytes: &[u8], dims: Dimensions) -> Vec<String> {
    let cols = usize::from(dims.cols.max(1));
    let size = TermSize::new(cols, usize::from(dims.rows.max(1)));
    let config = Config {
        scrolling_history: 0,
        ..Config::default()
    };
    let mut term = Term::new(config, &size, VoidListener);
    draw(&mut term, bytes);
    let grid = term.grid();
    let mut lines: Vec<String> = (0..grid.screen_lines())
        .map(|line| {
            raw_line(&grid[Line(line as i32)], cols)
                .0
                .trim_end()
                .to_owned()
        })
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// The rows a page of history draws, one line per row: a row the screen
/// soft-wrapped is joined with its continuation, and trailing blanks are
/// trimmed.
///
/// The page is drawn as wide as a screen can be, so a row of a screen wider
/// than the current one stays one line.
pub fn rows(bytes: &[u8]) -> Vec<String> {
    let cols = usize::from(Dimensions::MAX.cols);
    let size = TermSize::new(cols, PAGE as usize + 2);
    let config = Config {
        scrolling_history: 4 * PAGE as usize,
        ..Config::default()
    };
    let mut term = Term::new(config, &size, VoidListener);
    draw(&mut term, bytes);
    let grid = term.grid();
    let cursor = &grid.cursor;
    // After the last row's CRLF the cursor is on the line below; a row
    // without one leaves it on its own line.
    let open = cursor.point.column.0 > 0 || cursor.input_needs_wrap;
    let first = -(grid.history_size() as i32);
    let end = cursor.point.line.0 + i32::from(open);
    let mut lines = Vec::new();
    let mut current = String::new();
    for line in first..end {
        let (text, wraps) = raw_line(&grid[Line(line)], cols);
        current.push_str(&text);
        if !wraps {
            lines.push(current.trim_end().to_owned());
            current.clear();
        }
    }
    if !current.is_empty() {
        lines.push(current.trim_end().to_owned());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_is_its_rows_without_trailing_blanks() {
        let dims = Dimensions { cols: 20, rows: 6 };
        let lines = screen(b"\x1b[2J\x1b[Hhello   \r\n\r\n  world\x1b[3;1H", dims);
        assert_eq!(lines, vec!["hello", "", "  world"]);
        assert!(screen(b"", dims).is_empty());
    }

    #[test]
    fn a_wide_character_is_one_character() {
        let dims = Dimensions { cols: 10, rows: 2 };
        assert_eq!(screen("a\u{4e2d}b".as_bytes(), dims), vec!["a\u{4e2d}b"]);
    }

    #[test]
    fn history_rows_are_lines_and_a_wrapped_row_stays_one() {
        let wide = "x".repeat(usize::from(Dimensions::MAX.cols) + 6);
        let bytes = format!("one\r\n{wide}\r\nthree  \r\n");
        assert_eq!(rows(bytes.as_bytes()), vec!["one", wide.as_str(), "three"]);
        // A last row without its CRLF still counts.
        assert_eq!(rows(b"a\r\nb"), vec!["a", "b"]);
        assert!(rows(b"").is_empty());
    }
}
