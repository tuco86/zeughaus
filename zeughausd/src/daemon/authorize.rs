//! Who may do what on this host: one pure function over the configuration,
//! the caller, the user and service addressed, and the path.

use zeughaus_link::route::{Access, Caller, Service};

use super::config::Config;

/// Whether a path is the daemon's local API, which only the host's own
/// processes use.
pub fn is_local_api(path: &str) -> bool {
    path.starts_with("/daemon/")
}

/// What `caller` may do on `path` of `service` of `user`, or nothing.
///
/// - A process of the host (`Local`) controls its own user's services and
///   reaches no other user's.
/// - A client key on the direct listener gets what its `allow` entry for
///   that user says.
/// - A CI that forwards a client key is believed only when it is one of the
///   configured CIs; the key then gets what its `allow` entry says.
/// - A CI for itself may copy a terminal's log (`/kraxn/replicate`) and
///   list it (`/kraxn/catalog`) for the users it is allowed, read only.
/// - The local API under `/daemon/` is for the host's own processes alone.
pub fn authorize(
    config: &Config,
    caller: &Caller,
    user: &str,
    service: Service,
    path: &str,
    uid_of: impl Fn(&str) -> Option<u32>,
) -> Option<Access> {
    if let Caller::Local { uid } = caller {
        return (uid_of(user) == Some(*uid)).then_some(Access::Control);
    }
    if is_local_api(path) {
        return None;
    }
    match caller {
        Caller::Local { .. } => None,
        Caller::Key(key) => config.allowed(key, user),
        Caller::Ci {
            ci,
            on_behalf: Some(key),
        } => {
            config.ci(ci)?;
            config.allowed(key, user)
        }
        Caller::Ci {
            ci,
            on_behalf: None,
        } => {
            let ci = config.ci(ci)?;
            let copies = matches!(service, Service::Session(_))
                && matches!(path, "/kraxn/replicate" | "/kraxn/catalog")
                && ci.users.iter().any(|u| u == user);
            copies.then_some(Access::View)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::{Mode, parse};
    use super::*;

    const CI: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER_CI: &str =
        "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const EDITOR: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const VIEWER: &str = "sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

    fn config() -> Config {
        let text = format!(
            r#"
[[ci]]
url = "weida://{CI}@ci:7450/"
users = ["zeughaus"]
[[allow]]
key = "{EDITOR}"
user = "hannes"
access = "control"
[[allow]]
key = "{VIEWER}"
user = "hannes"
access = "view"
"#
        );
        parse(&text, &Mode::Root, |_| true).unwrap()
    }

    fn uid(user: &str) -> Option<u32> {
        match user {
            "hannes" => Some(1000),
            "zeughaus" => Some(1001),
            _ => None,
        }
    }

    fn check(caller: Caller, user: &str, service: Service, path: &str) -> Option<Access> {
        authorize(&config(), &caller, user, service, path, uid)
    }

    #[test]
    fn a_local_process_controls_its_own_user_only() {
        let local = Caller::Local { uid: 1000 };
        assert_eq!(
            check(local.clone(), "hannes", Service::Session(3), "/kraxn/view"),
            Some(Access::Control)
        );
        assert_eq!(
            check(local.clone(), "hannes", Service::Daemon, "/daemon/spawn"),
            Some(Access::Control)
        );
        assert_eq!(check(local, "zeughaus", Service::Worker, "/graph"), None);
    }

    #[test]
    fn a_key_gets_what_its_allow_entry_says_and_never_the_local_api() {
        let editor = Caller::Key(EDITOR.into());
        let viewer = Caller::Key(VIEWER.into());
        assert_eq!(
            check(editor.clone(), "hannes", Service::Daemon, "/workspace"),
            Some(Access::Control)
        );
        assert_eq!(
            check(viewer.clone(), "hannes", Service::Daemon, "/activity"),
            Some(Access::View)
        );
        assert_eq!(
            check(editor.clone(), "zeughaus", Service::Worker, "/graph"),
            None
        );
        assert_eq!(
            check(editor, "hannes", Service::Daemon, "/daemon/spawn"),
            None
        );
        assert_eq!(
            check(Caller::Key(CI.into()), "hannes", Service::Worker, "/graph"),
            None
        );
    }

    #[test]
    fn a_ci_forwards_keys_only_when_it_is_configured() {
        let forwarded = |ci: &str| Caller::Ci {
            ci: ci.into(),
            on_behalf: Some(EDITOR.into()),
        };
        assert_eq!(
            check(forwarded(CI), "hannes", Service::Session(1), "/kraxn/view"),
            Some(Access::Control)
        );
        assert_eq!(
            check(
                forwarded(OTHER_CI),
                "hannes",
                Service::Session(1),
                "/kraxn/view"
            ),
            None
        );
        assert_eq!(
            check(forwarded(CI), "hannes", Service::Daemon, "/daemon/close"),
            None
        );
    }

    #[test]
    fn a_ci_for_itself_copies_the_logs_of_its_users_read_only() {
        let ci = |fp: &str| Caller::Ci {
            ci: fp.into(),
            on_behalf: None,
        };
        assert_eq!(
            check(ci(CI), "zeughaus", Service::Session(4), "/kraxn/replicate"),
            Some(Access::View)
        );
        assert_eq!(
            check(ci(CI), "zeughaus", Service::Session(4), "/kraxn/catalog"),
            Some(Access::View)
        );
        assert_eq!(
            check(ci(CI), "zeughaus", Service::Session(4), "/kraxn/view"),
            None
        );
        assert_eq!(
            check(ci(CI), "hannes", Service::Session(4), "/kraxn/replicate"),
            None
        );
        assert_eq!(
            check(ci(CI), "zeughaus", Service::Worker, "/kraxn/replicate"),
            None
        );
        assert_eq!(
            check(
                ci(OTHER_CI),
                "zeughaus",
                Service::Session(4),
                "/kraxn/replicate"
            ),
            None
        );
    }
}
