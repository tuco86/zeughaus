//! The users of this host, from the passwd database.

use std::path::PathBuf;

/// A user as the daemon starts processes for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    pub shell: String,
    /// The supplementary groups, the primary one included.
    pub groups: Vec<u32>,
}

#[cfg(unix)]
mod imp {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    use super::User;

    /// Reads one passwd entry through `get`, which fills `pwd` from `buf`.
    fn entry(
        get: impl Fn(*mut libc::passwd, *mut libc::c_char, usize, *mut *mut libc::passwd) -> i32,
    ) -> Option<User> {
        let mut buf = vec![0 as libc::c_char; 16 << 10];
        loop {
            // SAFETY: a zeroed passwd is a valid out-parameter; the call
            // fills it with pointers into `buf`, which outlives every read
            // below.
            let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
            let mut found: *mut libc::passwd = std::ptr::null_mut();
            let rc = get(&mut pwd, buf.as_mut_ptr(), buf.len(), &mut found);
            if rc == libc::ERANGE && buf.len() < (1 << 20) {
                buf.resize(buf.len() * 2, 0);
                continue;
            }
            if rc != 0 || found.is_null() {
                return None;
            }
            // SAFETY: on success the strings point into `buf` and are NUL
            // terminated.
            let (name, home, shell) = unsafe {
                (
                    CStr::from_ptr(pwd.pw_name).to_string_lossy().into_owned(),
                    PathBuf::from(std::ffi::OsStr::from_bytes(
                        CStr::from_ptr(pwd.pw_dir).to_bytes(),
                    )),
                    CStr::from_ptr(pwd.pw_shell).to_string_lossy().into_owned(),
                )
            };
            let groups = groups(&name, pwd.pw_gid);
            return Some(User {
                name,
                uid: pwd.pw_uid,
                gid: pwd.pw_gid,
                home,
                shell,
                groups,
            });
        }
    }

    pub fn by_name(name: &str) -> Option<User> {
        let cname = CString::new(name).ok()?;
        // SAFETY: the arguments are valid for the call, see `entry`.
        entry(|pwd, buf, len, found| unsafe {
            libc::getpwnam_r(cname.as_ptr(), pwd, buf, len, found)
        })
    }

    pub fn by_uid(uid: u32) -> Option<User> {
        // SAFETY: the arguments are valid for the call, see `entry`.
        entry(|pwd, buf, len, found| unsafe { libc::getpwuid_r(uid, pwd, buf, len, found) })
    }

    /// The groups `name` belongs to, with `gid` first.
    fn groups(name: &str, gid: u32) -> Vec<u32> {
        let Ok(cname) = CString::new(name) else {
            return vec![gid];
        };
        let mut count: libc::c_int = 64;
        loop {
            let mut list = vec![0 as libc::gid_t; count as usize];
            let mut n = count;
            // SAFETY: `list` holds `n` entries; the call writes at most that
            // many and says how many it needed.
            #[cfg(target_os = "macos")]
            let rc = unsafe {
                libc::getgrouplist(
                    cname.as_ptr(),
                    gid as libc::c_int,
                    list.as_mut_ptr().cast(),
                    &mut n,
                )
            };
            #[cfg(not(target_os = "macos"))]
            let rc = unsafe { libc::getgrouplist(cname.as_ptr(), gid, list.as_mut_ptr(), &mut n) };
            if rc >= 0 {
                list.truncate(n.max(0) as usize);
                // gid_t is u32 wherever this compiles.
                return list;
            }
            if n <= count || count >= 65536 {
                return vec![gid];
            }
            count = n;
        }
    }

    pub fn effective_uid() -> u32 {
        // SAFETY: geteuid cannot fail.
        unsafe { libc::geteuid() }
    }
}

#[cfg(unix)]
pub use imp::{by_name, by_uid, effective_uid};

/// Windows: the daemon serves its own user alone.
#[cfg(windows)]
pub fn by_name(name: &str) -> Option<User> {
    let own = std::env::var("USERNAME").ok()?;
    (own.eq_ignore_ascii_case(name)).then(|| User {
        name: own,
        uid: 0,
        gid: 0,
        home: std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_default(),
        shell: String::new(),
        groups: Vec::new(),
    })
}

#[cfg(windows)]
pub fn by_uid(uid: u32) -> Option<User> {
    let own = std::env::var("USERNAME").ok()?;
    (uid == 0).then(|| by_name(&own)).flatten()
}

#[cfg(windows)]
pub fn effective_uid() -> u32 {
    0
}

/// The user this process runs as.
pub fn current() -> Option<User> {
    by_uid(effective_uid())
}

/// Whether this process runs as root, which serves every mapped user.
pub fn is_root() -> bool {
    cfg!(all(unix, not(target_os = "macos"))) && effective_uid() == 0
}

#[cfg(all(test, unix))]
mod tests {
    mod io {
        use super::super::*;

        #[test]
        fn the_current_user_reads_back_by_name() {
            let me = current().expect("the user running the tests is in passwd");
            assert_eq!(by_name(&me.name).map(|u| u.uid), Some(me.uid));
            assert!(me.groups.contains(&me.gid));
            assert!(by_name("no-such-user-of-zeughaus").is_none());
        }
    }
}
