//! The terminal panes' catalog.
//!
//! What a theme hands a terminal is a *fallback* palette: a program's own
//! colours (`OSC 4`/`10`/`11`/`12`) stay what it asked for, and only the
//! slots it left alone are the theme's. The same colours go to the session
//! as the viewer's [`TerminalInfo`], which is what the recorder answers a
//! program's colour queries with. The selection is the one colour no
//! terminal protocol names, and it belongs to the viewer because the
//! selection does.

use iced::Color;
use iced_kraxn::{Catalog, Palette, Style, StyleFn};
use kraxn::TerminalInfo;

use crate::Theme;

impl Theme {
    /// This theme's scheme as the palette a terminal states colours in.
    pub fn terminal_palette(&self) -> Palette {
        let scheme = self.scheme();
        let mut ansi = [[0u8; 3]; 16];
        for (slot, color) in ansi.iter_mut().zip(scheme.ansi) {
            *slot = rgb(color);
        }
        Palette {
            ansi,
            foreground: rgb(scheme.foreground),
            background: rgb(scheme.background),
            cursor: rgb(scheme.cursor),
        }
    }

    /// What a session is told about a terminal of this theme whose cell is
    /// `cell_width` x `cell_height` device pixels: the scheme's colours, and
    /// the cell no smaller than the one pixel a session accepts.
    pub fn terminal_info(&self, cell_width: u16, cell_height: u16) -> TerminalInfo {
        let palette = self.terminal_palette();
        // `TerminalInfo` grows fields in minor versions, so it is built from
        // its default rather than spelled out.
        let mut info = TerminalInfo::default();
        info.cell_width = cell_width.max(1);
        info.cell_height = cell_height.max(1);
        info.foreground = palette.foreground;
        info.background = palette.background;
        info.cursor = palette.cursor;
        info.palette = palette.ansi;
        info
    }
}

fn rgb(color: Color) -> [u8; 3] {
    let [red, green, blue, _alpha] = color.into_rgba8();
    [red, green, blue]
}

impl Catalog for Theme {
    type Class<'a> = StyleFn<'a, Self>;

    fn default<'a>() -> Self::Class<'a> {
        Box::new(|theme: &Self| Style {
            palette: Some(theme.terminal_palette()),
            selection: theme.scheme().selection,
        })
    }

    fn style(&self, class: &Self::Class<'_>) -> Style {
        class(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_palette_and_the_info_are_the_scheme() {
        let theme = &Theme::pack()[2];
        let palette = theme.terminal_palette();

        assert_eq!(palette.ansi[0], rgb(theme.scheme().ansi[0]));
        assert_eq!(palette.ansi[15], rgb(theme.scheme().ansi[15]));
        assert_eq!(palette.foreground, rgb(theme.scheme().foreground));
        assert_eq!(palette.background, rgb(theme.scheme().background));
        assert_eq!(palette.cursor, rgb(theme.scheme().cursor));

        // Dracula's background is #282a36: the round trip through `Color` must
        // not drift, or a themed terminal would not match the chrome around
        // it.
        assert_eq!(palette.background, [0x28, 0x2a, 0x36]);

        // A session answers colour queries from the info, so it must say
        // what the pane draws; a cell of zero pixels is one a session
        // refuses.
        let info = theme.terminal_info(0, 21);
        assert_eq!(info.palette, palette.ansi);
        assert_eq!(info.background, palette.background);
        assert_eq!((info.cell_width, info.cell_height), (1, 21));
    }
}
