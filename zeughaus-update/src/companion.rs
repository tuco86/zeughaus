//! What a daemon's update replaces besides its own binary: the editor and
//! the command line client installed beside it. They are replaced and rolled
//! back with the daemon, so every binary of a host runs one build: the
//! editor speaks the daemon's wire, and the daemon's workers start
//! `zeughaus-cli` for agent sessions and work shells.

use std::path::{Path, PathBuf};

use crate::Product;
use crate::editor::Editor;
use crate::replace::{self, Replacement};

/// The command line client's binary, without the platform's suffix.
const CLI: &str = "zeughaus-cli";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Companions {
    /// The editor, whose running copies are asked to restart into a new
    /// build.
    pub editor: Option<Editor>,
    /// `zeughaus-cli` in the daemon's directory. A running copy (an MCP
    /// server, a session's program) keeps its build until it ends; there is
    /// no service of it to restart.
    pub cli: Option<PathBuf>,
}

impl Companions {
    /// What is installed beside `exe`; `zeughaus-ci` has no companions.
    pub fn find(product: Product, exe: &Path, home: Option<&Path>) -> Companions {
        match product {
            Product::Daemon => Companions {
                editor: Editor::find(exe, home),
                cli: cli_beside(exe),
            },
            Product::Ci => Companions::default(),
        }
    }

    /// Their replacements from the unpacked release at `top`.
    pub fn replacements(&self, top: &Path) -> Vec<Replacement> {
        let mut replacements = Vec::with_capacity(2);
        if let Some(editor) = &self.editor {
            replacements.push(editor.replacement(top));
        }
        if let Some(cli) = &self.cli {
            let name = cli.file_name().expect("the client has a name");
            replacements.push(Replacement::new(top.join(name), cli.clone(), false));
        }
        replacements
    }

    /// Puts each one's `.previous` back. One that cannot go back is said,
    /// and the others still do: the daemon has already gone back.
    pub fn restore(&self) {
        let editor = self.editor.iter().map(|e| (e.target(), e.is_bundle()));
        let cli = self.cli.iter().map(|path| (path.as_path(), false));
        for (target, bundle) in editor.chain(cli) {
            if let Err(e) = replace::restore(target, bundle) {
                eprintln!("[update] {e}");
            }
        }
    }

    /// Asks the running editors to restart into what is installed now. `old`
    /// is the build they run.
    pub fn restart(&self, old: u64) {
        if let Some(editor) = &self.editor {
            editor.restart(old);
        }
    }
}

/// `zeughaus-cli` beside `exe`, when it is there.
fn cli_beside(exe: &Path) -> Option<PathBuf> {
    let cli = exe.with_file_name(format!("{CLI}{}", std::env::consts::EXE_SUFFIX));
    cli.is_file().then_some(cli)
}
