//! What a restarted daemon needs to bring a user's workspace back: the
//! structure, the id counters, and per terminal what its activity reports.
//! Written to `<state-dir>/users/<user>/workspace.json` whenever the
//! structure or the set of terminals changes, read once at start. What a
//! terminal runs is never written: its request holds an environment and the
//! values its log masks.

use std::path::Path;

use serde::{Deserialize, Serialize};
use zeughaus_link::ActivityKind;
use zeughaus_workspace::{GroupId, PaneNode, TabId, TerminalId};

/// Bumped when a field changes meaning. A file of another version is not
/// read: the user starts with a fresh workspace, and the shims of the
/// terminals it named are refused when they park.
pub const VERSION: u32 = 3;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWorkspace {
    pub version: u32,
    /// The top level in display order.
    pub items: Vec<SavedItem>,
    pub next_tab: u64,
    pub next_group: u64,
    pub next_split: u64,
    pub next_pane: u64,
    /// The user's terminal id counter: no id is used twice, so a shim that
    /// parks after a restart is the terminal its id names.
    pub next_terminal: u64,
    pub owned: Vec<TerminalId>,
    pub detached: Vec<TerminalId>,
    pub terminals: Vec<SavedTerminal>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SavedItem {
    Tab(SavedTab),
    Group(SavedGroup),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedGroup {
    pub id: GroupId,
    pub name: String,
    pub color_rgba: [u8; 4],
    pub locked: bool,
    /// The repository of a project group; `None` for a user group and the
    /// `Triggered` group.
    pub project: Option<String>,
    pub tabs: Vec<SavedTab>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub id: TabId,
    pub title: Option<String>,
    pub accent: Option<[u8; 4]>,
    pub root: PaneNode,
}

/// A terminal whose shim may park again after a restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedTerminal {
    pub id: TerminalId,
    pub label: String,
    pub kind: ActivityKind,
    /// Unix seconds.
    pub started: u64,
    /// Whether a CI archives its log: its shim then ends by itself, and
    /// `close_on_exit` leaves it alone.
    pub archived: bool,
}

/// Writes `saved` to `path` through a temporary file and a rename, so a
/// daemon killed mid-write leaves the previous state rather than half of
/// the new one.
pub fn store(path: &Path, saved: &SavedWorkspace) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(saved).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

/// Reads `path`. `None` when there is nothing usable, with the reason on
/// stderr unless the file does not exist.
pub fn load(path: &Path) -> Option<SavedWorkspace> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            eprintln!("[daemon] cannot read {}: {e}", path.display());
            return None;
        }
    };
    match parse(&bytes) {
        Ok(saved) => Some(saved),
        Err(e) => {
            eprintln!(
                "[daemon] {}: {e}; starting with a fresh workspace",
                path.display()
            );
            None
        }
    }
}

/// A saved workspace of this version.
fn parse(bytes: &[u8]) -> Result<SavedWorkspace, String> {
    #[derive(Deserialize)]
    struct Header {
        version: u32,
    }
    let unparsable = |e: serde_json::Error| format!("cannot parse: {e}");
    let Header { version } = serde_json::from_slice(bytes).map_err(unparsable)?;
    if version != VERSION {
        return Err(format!("version {version} is not {VERSION}"));
    }
    serde_json::from_slice(bytes).map_err(unparsable)
}

#[cfg(test)]
mod tests {
    use zeughaus_workspace::{PaneId, SurfaceRef};

    use super::*;

    #[test]
    fn a_saved_workspace_reads_back_and_another_version_is_not_read() {
        let saved = SavedWorkspace {
            version: VERSION,
            items: vec![SavedItem::Group(SavedGroup {
                id: GroupId(1),
                name: "zeughaus".to_owned(),
                color_rgba: [1, 2, 3, 4],
                locked: true,
                project: Some("h/o/zeughaus".to_owned()),
                tabs: vec![SavedTab {
                    id: TabId(2),
                    title: None,
                    accent: None,
                    root: PaneNode::Leaf {
                        pane_id: PaneId(3),
                        surface: SurfaceRef::Terminal(TerminalId(4)),
                    },
                }],
            })],
            next_tab: 3,
            next_group: 2,
            next_split: 1,
            next_pane: 4,
            next_terminal: 5,
            owned: vec![TerminalId(4)],
            detached: Vec::new(),
            terminals: vec![SavedTerminal {
                id: TerminalId(4),
                label: "plan".to_owned(),
                kind: ActivityKind::Session,
                started: 7,
                archived: true,
            }],
        };
        let bytes = serde_json::to_vec(&saved).expect("serializes");
        assert_eq!(parse(&bytes), Ok(saved.clone()));

        let mut older = serde_json::to_value(&saved).expect("serializes");
        older["version"] = 2.into();
        let older = serde_json::to_vec(&older).expect("serializes");
        assert_eq!(parse(&older), Err("version 2 is not 3".to_owned()));
    }
}
