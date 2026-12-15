//! What a daemon's update replaces besides its own binary: the command line
//! client installed beside it, replaced and rolled back with the daemon,
//! since the daemon's workers start `zh` for agent sessions and work shells.
//! The editor updates itself ([`crate::managed`]).

use std::path::{Path, PathBuf};

use crate::Product;
use crate::replace::{self, Replacement};

/// The command line client's binary, without the platform's suffix.
const CLI: &str = "zh";

#[derive(Debug, Default)]
pub(crate) struct Companions {
    /// `zh` in the daemon's directory. A running copy (a session's
    /// program, a work shell) keeps its build until it ends; there is no
    /// service of it to restart.
    pub cli: Option<PathBuf>,
}

impl Companions {
    /// What is installed beside `exe`; `zeughaus-ci` has no companions.
    pub fn find(product: Product, exe: &Path) -> Companions {
        match product {
            Product::Daemon => Companions {
                cli: cli_beside(exe),
            },
            Product::Ci => Companions::default(),
        }
    }

    /// The client's replacement from the unpacked release at `top`.
    pub fn replacement(&self, top: &Path) -> Option<Replacement> {
        let cli = self.cli.as_ref()?;
        let name = cli.file_name().expect("the client has a name");
        Some(Replacement::new(top.join(name), cli.clone(), false))
    }

    /// Puts the client's `.previous` back. One that cannot go back is said
    /// and left: the daemon has already gone back.
    pub fn restore(&self) {
        if let Some(cli) = &self.cli
            && let Err(e) = replace::restore(cli)
        {
            eprintln!("[update] {e}");
        }
    }
}

/// `zh` beside `exe`, when it is there.
fn cli_beside(exe: &Path) -> Option<PathBuf> {
    let cli = exe.with_file_name(format!("{CLI}{}", std::env::consts::EXE_SUFFIX));
    cli.is_file().then_some(cli)
}
