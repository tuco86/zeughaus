//! What this editor looks like, kept per machine.
//!
//! Native only: a browser tab has no state directory, so the bundled pack is
//! the whole choice there and nothing outlives the tab.
//!
//! Two things live under the state directory: `editor.toml`, one flat table
//! small enough to edit by hand (theme, tab placement, open projects, the
//! release channel followed), and
//! `themes/`, whose `*.toml` files are
//! WezTerm colour schemes -- the format every iTerm2-Color-Schemes entry is
//! published in, so a scheme is dropped in rather than converted.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use iced_tabs::Placement;
use serde::{Deserialize, Serialize};
use zeughaus_route::client::LocalInfo;
use zeughaus_theme::Theme;

/// The preferences file under the state directory.
const FILE: &str = "editor.toml";
/// The directory user themes are read from.
const THEMES: &str = "themes";
/// The file listing the hosts and CIs this editor reaches besides the host
/// of this machine.
const CONFIG: &str = "zeughaus.toml";

/// What one editor window starts as.
///
/// `serde(default)`: the file is edited by hand, and a table naming only the
/// theme must keep the placement rather than lose both to one missing key.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// The theme's name, matched against the pack and then the file themes. A
    /// name nothing answers to leaves the default in place: a theme removed
    /// from `themes/` must not stop the editor from opening.
    pub theme: String,
    pub tabs: Tabs,
    /// The origins (`host/owner/name`) of the projects the user opened in
    /// the bar.
    pub projects: Vec<String>,
    /// The release channel this editor updates itself from (`update`).
    pub channel: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: Theme::default().name().to_owned(),
            tabs: Tabs::Top,
            projects: Vec::new(),
            channel: "dev".to_owned(),
        }
    }
}

/// Where the tab bar sits. Its own type because [`Placement`] belongs to
/// `iced_tabs` and cannot carry a serde impl of this crate's.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tabs {
    Top,
    Left,
}

impl From<Placement> for Tabs {
    fn from(placement: Placement) -> Self {
        match placement {
            Placement::Top => Tabs::Top,
            Placement::Left => Tabs::Left,
        }
    }
}

impl From<Tabs> for Placement {
    fn from(tabs: Tabs) -> Self {
        match tabs {
            Tabs::Top => Placement::Top,
            Tabs::Left => Placement::Left,
        }
    }
}

/// Where `editor.toml` lives.
fn file() -> PathBuf {
    zeughaus_link::credentials::state_dir().join(FILE)
}

/// What the last session left, or the defaults.
///
/// A file that cannot be read or parsed is reported once and then ignored: a
/// preference is not worth refusing to start over.
pub fn load() -> Prefs {
    let path = file();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Prefs::default(),
        Err(e) => {
            eprintln!("[prefs] {}: {e} -- using the defaults", path.display());
            return Prefs::default();
        }
    };
    match toml::from_str(&text) {
        Ok(prefs) => prefs,
        Err(e) => {
            eprintln!("[prefs] {}: {e} -- using the defaults", path.display());
            Prefs::default()
        }
    }
}

/// Records the theme, the tab placement, the projects shown in the bar and
/// the channel followed. Best effort: a preference that cannot be written
/// earns one line on stderr and nothing else.
pub fn save(theme: &str, placement: Placement, projects: Vec<String>, channel: &str) {
    let prefs = Prefs {
        theme: theme.to_owned(),
        tabs: placement.into(),
        projects,
        channel: channel.to_owned(),
    };
    let path = file();
    let text = match toml::to_string(&prefs) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("[prefs] cannot render {}: {e}", path.display());
            return;
        }
    };
    if let Some(dir) = path.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        eprintln!("[prefs] cannot create {}: {e}", dir.display());
        return;
    }
    if let Err(e) = std::fs::write(&path, text) {
        eprintln!("[prefs] cannot write {}: {e}", path.display());
    }
}

/// The themes the user dropped into `<state-dir>/themes`, by file stem.
///
/// Sorted by name: `read_dir` has no order of its own, and the palette lists
/// these after the pack.
pub fn themes() -> Vec<Theme> {
    let dir = zeughaus_link::credentials::state_dir().join(THEMES);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!("[themes] cannot read {}: {e}", dir.display());
            return Vec::new();
        }
    };
    let mut themes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "toml") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => match Theme::from_wezterm(name, &text) {
                Ok(theme) => themes.push(theme),
                Err(e) => eprintln!("[themes] {}: {e} -- skipped", path.display()),
            },
            Err(e) => eprintln!("[themes] {}: {e} -- skipped", path.display()),
        }
    }
    themes.sort_by(|a, b| a.name().cmp(b.name()));
    themes
}

/// `zeughaus.toml`: what the user adds by hand.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Config {
    /// Host daemon URLs (`weida://sha256:...@host:port/`), each pinning its
    /// host, dialled directly.
    remotes: Vec<String>,
    /// CI service URLs, in the same form. A CI holds pipelines and
    /// transcripts, no graphs.
    ci: Vec<String>,
}

/// The `remotes` and `ci` of a `zeughaus.toml` text.
fn parse_config(text: &str) -> Result<Config, String> {
    toml::from_str::<Config>(text).map_err(|e| e.to_string())
}

/// Modification time of `path`; `None` while it is missing.
fn stamp(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The peers this editor reaches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sources {
    /// This machine's host daemon, as its `local.json` says.
    pub local: Option<LocalInfo>,
    /// Direct daemon URLs, each pinning its host.
    pub remotes: Vec<String>,
    /// CI services.
    pub ci: Vec<String>,
}

/// Which files the peer lists were read from, as of when.
///
/// `local.json` is rewritten by every start of this machine's daemon and
/// `zeughaus.toml` by hand while the editor runs, so the editor asks
/// [`Self::poll`] on its clock instead of reading them again every turn.
pub struct SourceFiles {
    stamps: Vec<Option<SystemTime>>,
}

impl SourceFiles {
    /// The sources as they are now, with what they name.
    pub fn load() -> (Self, Sources) {
        let dir = zeughaus_link::credentials::state_dir();
        let files = Self {
            stamps: watched(&dir).iter().map(|path| stamp(path)).collect(),
        };
        (files, read_sources(&dir))
    }

    /// The new lists when a file changed (or appeared or vanished) since the
    /// last call, else `None`.
    pub fn poll(&mut self) -> Option<Sources> {
        let dir = zeughaus_link::credentials::state_dir();
        let stamps: Vec<Option<SystemTime>> =
            watched(&dir).iter().map(|path| stamp(path)).collect();
        if stamps == self.stamps {
            return None;
        }
        self.stamps = stamps;
        Some(read_sources(&dir))
    }
}

/// Every file the lists are read from.
fn watched(dir: &Path) -> Vec<PathBuf> {
    let mut paths = zeughaus_route::client::local_json_candidates(dir).to_vec();
    paths.push(dir.join(CONFIG));
    paths
}

/// All three lists. A rejected entry is reported once per reload.
fn read_sources(dir: &Path) -> Sources {
    let mut config = Config::default();
    let path = dir.join(CONFIG);
    match std::fs::read_to_string(&path) {
        Ok(text) => match parse_config(&text) {
            Ok(parsed) => config = parsed,
            Err(e) => eprintln!("[config] {}: {e}", path.display()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("[config] {}: {e}", path.display()),
    }
    Sources {
        local: read_local(dir),
        remotes: pinned(config.remotes),
        ci: pinned(config.ci),
    }
}

/// This machine's daemon, from the first `local.json` that reads.
fn read_local(dir: &Path) -> Option<LocalInfo> {
    for path in zeughaus_route::client::local_json_candidates(dir) {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!("[config] {}: {e}", path.display());
                continue;
            }
        };
        match parse_local(&text) {
            Ok(local) => return Some(local),
            Err(e) => eprintln!("[config] {}: {e}", path.display()),
        }
    }
    None
}

/// A `local.json` text, its host named in the spelling every other list of
/// hosts uses: the daemon's own socket is only taken for the host the CIs
/// and the remotes name alike.
fn parse_local(text: &str) -> Result<LocalInfo, String> {
    let mut local: LocalInfo = serde_json::from_str(text).map_err(|e| e.to_string())?;
    local.fingerprint = crate::transport::fingerprint(&local.fingerprint)
        .ok_or_else(|| format!("{:?} is no fingerprint", local.fingerprint))?;
    Ok(local)
}

/// What of `candidates` pins a peer, each in the one spelling its
/// fingerprint is compared in; the rest is reported and dropped.
fn pinned(candidates: Vec<String>) -> Vec<String> {
    candidates
        .into_iter()
        .filter_map(|url| match weida::EndpointAddr::parse(&url) {
            Ok(addr) if addr.peer.is_some() => Some(addr.to_string()),
            Ok(_) => {
                eprintln!("[config] skipping {url}: no pinned fingerprint");
                None
            }
            Err(e) => {
                eprintln!("[config] skipping {url}: {e}");
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file is the contract between two runs of the editor and the hand
    /// that edits it: the placement is a word, not a Rust variant name, and a
    /// table naming one key keeps the default for the other.
    #[test]
    fn the_file_states_the_theme_and_the_placement_in_plain_words() {
        let written = toml::to_string(&Prefs {
            theme: "Nord".to_owned(),
            tabs: Tabs::Left,
            projects: Vec::new(),
            channel: "dev".to_owned(),
        })
        .expect("prefs render");
        assert!(written.contains("theme = \"Nord\""), "{written}");
        assert!(written.contains("tabs = \"left\""), "{written}");

        let read: Prefs = toml::from_str(&written).expect("prefs parse");
        assert_eq!(read.theme, "Nord");
        assert!(matches!(Placement::from(read.tabs), Placement::Left));

        let partial: Prefs = toml::from_str("theme = \"Dracula\"").expect("partial parse");
        assert_eq!(partial.theme, "Dracula");
        assert!(matches!(Placement::from(partial.tabs), Placement::Top));
        // A file from before the channel follows `dev`.
        assert_eq!(partial.channel, "dev");
    }

    #[test]
    fn remotes_and_ci_are_read_from_their_lists_and_bad_toml_is_an_error() {
        let config = parse_config("remotes = [\"weida://a\", \"weida://b\"]\nci = [\"weida://c\"]")
            .expect("parse");
        assert_eq!(config.remotes, ["weida://a", "weida://b"]);
        assert_eq!(config.ci, ["weida://c"]);
        let empty = parse_config("").expect("empty");
        assert!(empty.remotes.is_empty() && empty.ci.is_empty());
        assert!(parse_config("remotes = [").is_err());
    }

    #[test]
    fn a_url_without_a_pinned_fingerprint_is_rejected() {
        assert!(pinned(vec!["weida://127.0.0.1:7444/".to_owned()]).is_empty());
        assert!(pinned(vec!["not a url".to_owned()]).is_empty());
    }

    /// The local host is matched against the hosts the CIs and the remotes
    /// name by its fingerprint, so `local.json` has to read in their
    /// spelling, and one that names no fingerprint names no host.
    #[test]
    fn local_json_names_its_host_in_the_one_spelling() {
        let canonical = format!("sha256:{}", "ab".repeat(32));
        let text = format!(
            r#"{{"fingerprint":"{}","alias":"tuco-pc","socket":"weida+unix://%2Frun%2Fzeughausd%2Fsock/"}}"#,
            canonical.to_uppercase().replacen("SHA256", "sha256", 1)
        );
        let local = parse_local(&text).expect("local.json");
        assert_eq!(local.fingerprint, canonical);
        assert_eq!(local.alias, "tuco-pc");
        assert!(parse_local(r#"{"fingerprint":"x","alias":"a","socket":"s"}"#).is_err());
    }
}
