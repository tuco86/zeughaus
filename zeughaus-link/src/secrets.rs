//! The OpenBao side of a zeughaus terminal, which the shim and `zh secret`
//! share: the documents a terminal's token reads, the policy the shim mints
//! that token with, and the variables through which the terminal's programs
//! find both. A terminal's environment holds no secret value: `zh secret`
//! reads them with the token in the file [`TOKEN_FILE_ENV`] names.
//!
//! Pure: what a function needs of the environment it is handed, so the
//! browser build of the editor compiles this too.

use std::path::{Path, PathBuf};

use crate::daemon::SecretDocs;

/// The KV v2 mount every document is under.
pub const MOUNT: &str = "secret";

/// The token role a shim mints a terminal's token through.
pub const TERMINAL_ROLE: &str = "zeughaus-terminal";

/// How long a terminal's token lives at most; it is not renewable.
pub const TERMINAL_TOKEN_TTL: &str = "168h";

/// OpenBao's address when `BAO_ADDR` is unset, as `get-secret` has it.
pub const DEFAULT_ADDR: &str = "http://10.8.0.1:8200";

/// Names the file that holds the terminal's token.
pub const TOKEN_FILE_ENV: &str = "ZEUGHAUS_BAO_TOKEN_FILE";

/// The terminal's documents, comma-separated, the first one holding a name
/// winning.
pub const DOCUMENTS_ENV: &str = "ZEUGHAUS_SECRET_DOCUMENTS";

/// Why the terminal got no token, when it got none.
pub const ERROR_ENV: &str = "ZEUGHAUS_SECRET_ERROR";

/// The documents a terminal reads, relative to [`MOUNT`], the first one
/// winning. An agent session reads the `omp` documents only: release keys
/// and forge tokens live in the `shell` ones.
pub fn documents(docs: &SecretDocs) -> Vec<String> {
    match docs {
        SecretDocs::None => Vec::new(),
        SecretDocs::Pane => vec!["zeughaus/shell".into()],
        SecretDocs::Work(origin) => {
            vec![format!("zeughaus/{origin}/shell"), "zeughaus/shell".into()]
        }
        SecretDocs::Session(origin) => {
            vec![format!("zeughaus/{origin}/omp"), "zeughaus/omp".into()]
        }
    }
}

/// The policy a terminal's token gets: one per kind of document, for every
/// origin.
pub fn policy(docs: &SecretDocs) -> Option<&'static str> {
    match docs {
        SecretDocs::None => None,
        SecretDocs::Pane | SecretDocs::Work(_) => Some("zeughaus-read-shell"),
        SecretDocs::Session(_) => Some("zeughaus-read-omp"),
    }
}

/// OpenBao's address: `BAO_ADDR`, else [`DEFAULT_ADDR`].
pub fn addr(var: impl Fn(&str) -> Option<String>) -> String {
    var("BAO_ADDR")
        .filter(|addr| !addr.is_empty())
        .unwrap_or_else(|| DEFAULT_ADDR.to_owned())
}

/// The files of the user's AppRole `workstation`, role id then secret id,
/// where `get-secret` finds them: `BAO_ROLE_ID_FILE` and
/// `BAO_SECRET_ID_FILE`, else `role_id` and `secret_id` in `BAO_CONFIG_DIR`,
/// else in `<home>/.config/openbao`. An empty variable counts as unset.
pub fn approle_files(
    var: impl Fn(&str) -> Option<String>,
    home: Option<&Path>,
) -> Option<(PathBuf, PathBuf)> {
    let var = |key: &str| {
        var(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let dir = var("BAO_CONFIG_DIR").or_else(|| home.map(|home| home.join(".config/openbao")));
    let role = var("BAO_ROLE_ID_FILE").or_else(|| dir.as_ref().map(|dir| dir.join("role_id")))?;
    let secret =
        var("BAO_SECRET_ID_FILE").or_else(|| dir.as_ref().map(|dir| dir.join("secret_id")))?;
    Some((role, secret))
}

/// The value of [`DOCUMENTS_ENV`].
pub fn documents_env(documents: &[String]) -> String {
    documents.join(",")
}

/// The documents [`DOCUMENTS_ENV`] lists.
pub fn documents_from_env(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|doc| !doc.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn documents_follow_what_the_terminal_is() {
        assert!(documents(&SecretDocs::None).is_empty());
        assert_eq!(documents(&SecretDocs::Pane), ["zeughaus/shell"]);
        assert_eq!(
            documents(&SecretDocs::Work("h/o/r".into())),
            ["zeughaus/h/o/r/shell", "zeughaus/shell"]
        );
        assert_eq!(
            documents(&SecretDocs::Session("h/o/r".into())),
            ["zeughaus/h/o/r/omp", "zeughaus/omp"]
        );
    }

    #[test]
    fn shells_read_the_shell_documents_and_sessions_the_omp_ones() {
        assert_eq!(policy(&SecretDocs::None), None);
        assert_eq!(policy(&SecretDocs::Pane), Some("zeughaus-read-shell"));
        assert_eq!(
            policy(&SecretDocs::Work("h/o/r".into())),
            Some("zeughaus-read-shell")
        );
        assert_eq!(
            policy(&SecretDocs::Session("h/o/r".into())),
            Some("zeughaus-read-omp")
        );
    }

    #[test]
    fn approle_files_take_the_variables_before_the_home_default() {
        let home = Path::new("/home/u");
        assert_eq!(
            approle_files(vars(&[]), Some(home)),
            Some((
                PathBuf::from("/home/u/.config/openbao/role_id"),
                PathBuf::from("/home/u/.config/openbao/secret_id")
            ))
        );
        assert_eq!(
            approle_files(vars(&[("BAO_CONFIG_DIR", "/c")]), Some(home)),
            Some((PathBuf::from("/c/role_id"), PathBuf::from("/c/secret_id")))
        );
        assert_eq!(
            approle_files(
                vars(&[
                    ("BAO_CONFIG_DIR", "/c"),
                    ("BAO_ROLE_ID_FILE", "/r"),
                    ("BAO_SECRET_ID_FILE", "")
                ]),
                Some(home)
            ),
            Some((PathBuf::from("/r"), PathBuf::from("/c/secret_id")))
        );
        assert_eq!(
            approle_files(
                vars(&[("BAO_ROLE_ID_FILE", "/r"), ("BAO_SECRET_ID_FILE", "/s")]),
                None
            ),
            Some((PathBuf::from("/r"), PathBuf::from("/s")))
        );
        assert_eq!(
            approle_files(vars(&[("BAO_ROLE_ID_FILE", "/r")]), None),
            None
        );
    }

    #[test]
    fn the_address_defaults_to_the_wireguard_server() {
        assert_eq!(addr(vars(&[])), DEFAULT_ADDR);
        assert_eq!(addr(vars(&[("BAO_ADDR", "")])), DEFAULT_ADDR);
        assert_eq!(
            addr(vars(&[("BAO_ADDR", "https://bao:8200")])),
            "https://bao:8200"
        );
    }

    #[test]
    fn the_documents_travel_through_one_variable() {
        let docs = documents(&SecretDocs::Work("h/o/r".into()));
        assert_eq!(documents_env(&docs), "zeughaus/h/o/r/shell,zeughaus/shell");
        assert_eq!(documents_from_env(&documents_env(&docs)), docs);
        assert_eq!(documents_from_env(" a , ,b,"), ["a", "b"]);
        assert!(documents_from_env("").is_empty());
    }
}
