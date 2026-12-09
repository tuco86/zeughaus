//! The editor's bundled faces: ComicShannsMono Nerd Font (Nerd Fonts v3.5.1,
//! licenses in `assets/fonts/`), the user's face, bundled so every machine,
//! the browser and a headless capture draw the same letters.
//!
//! The Propo variant is the text face of the chrome and its icon set at once:
//! it keeps the Nerd Font icons (codicons and the rest) at their own width,
//! about seven eighths of the font size. The Mono variant is the terminals':
//! a grid needs every glyph at one advance width, which whatever the host
//! has installed does not promise, and it squeezes the icons into one cell.

use iced::Font;

/// The bytes of the chrome's face, for `iced::application(..).font(..)`.
pub const UI_BYTES: &[u8] =
    include_bytes!("../assets/fonts/ComicShannsMonoNerdFontPropo-Regular.otf");

/// The face of every label, title and icon of the chrome.
pub const UI: Font = Font::with_name("ComicShannsMono Nerd Font Propo");

/// The bytes of the terminals' face, regular and bold. The browser editor
/// draws no terminal and does not carry them.
#[cfg(not(target_arch = "wasm32"))]
pub const TERMINAL_BYTES: [&[u8]; 2] = [
    include_bytes!("../assets/fonts/ComicShannsMonoNerdFontMono-Regular.otf"),
    include_bytes!("../assets/fonts/ComicShannsMonoNerdFontMono-Bold.otf"),
];

/// The face terminal cells and log excerpts are drawn in; shaping takes the
/// bold file for a bold cell, since both report this family.
#[cfg(not(target_arch = "wasm32"))]
pub const TERMINAL: Font = Font::with_name("ComicShannsMono Nerd Font Mono");
