//! The users of this host: the passwd database on unix, the account
//! database on Windows.

use std::path::PathBuf;

use weida::PeerIdentity;
use zeughaus_link::route::Caller;

/// A user as the daemon starts processes for them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    #[cfg(unix)]
    pub uid: u32,
    #[cfg(unix)]
    pub gid: u32,
    /// The passwd home on unix; on Windows the profile directory, empty
    /// while the account has none yet (the service's logon creates it).
    pub home: PathBuf,
    #[cfg(unix)]
    pub shell: String,
    /// The supplementary groups, the primary one included.
    #[cfg(unix)]
    pub groups: Vec<u32>,
    /// The account SID in its string form (`S-1-5-21-...`).
    #[cfg(windows)]
    pub sid: String,
    /// The domain the account belongs to: this computer's name for a local
    /// account.
    #[cfg(windows)]
    pub domain: String,
}

impl User {
    /// Whether the kernel proved `peer` to run as this user: by uid on
    /// unix, by account SID on Windows.
    pub fn is_peer(&self, peer: &PeerIdentity) -> bool {
        match peer {
            #[cfg(unix)]
            PeerIdentity::Local(local) => local.uid == self.uid,
            #[cfg(windows)]
            PeerIdentity::Windows(principal) => *principal.sid == *self.sid,
            _ => false,
        }
    }
}

/// Who a proved peer of the daemon's front is: its key, or the served user
/// a local peer runs as. `None` for a local peer that is no served user.
pub fn caller_of<'a>(
    peer: &PeerIdentity,
    mut served: impl Iterator<Item = &'a User>,
) -> Option<Caller> {
    match peer {
        PeerIdentity::Key(fp) => Some(Caller::Key(fp.to_string())),
        local => served
            .find(|user| user.is_peer(local))
            .map(|user| Caller::Local {
                user: user.name.clone(),
            }),
    }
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

/// The user this process runs as.
#[cfg(unix)]
pub fn current() -> Option<User> {
    by_uid(effective_uid())
}

/// Whether this process runs as root, which serves every mapped user.
#[cfg(unix)]
pub fn is_root() -> bool {
    cfg!(not(target_os = "macos")) && effective_uid() == 0
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use std::ptr;

    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, LookupAccountNameW, LookupAccountSidW, PSID, SID_NAME_USE,
        SidTypeUser, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use super::super::win::{Handle, sid_string, wide};
    use super::User;

    /// LocalSystem, which the service runs as.
    pub const SYSTEM_SID: &str = "S-1-5-18";

    /// A user account by name: local (`name`) or of a domain
    /// (`DOMAIN\name`). Groups and well-known principals are no users.
    pub fn by_name(name: &str) -> Option<User> {
        let account = wide(name);
        let (mut sid_len, mut domain_len, mut kind): (u32, u32, SID_NAME_USE) = (0, 0, 0);
        // SAFETY: a sizing call: null buffers with zero sizes, valid
        // out-pointers for the sizes it needs.
        unsafe {
            LookupAccountNameW(
                ptr::null(),
                account.as_ptr(),
                ptr::null_mut(),
                &mut sid_len,
                ptr::null_mut(),
                &mut domain_len,
                &mut kind,
            )
        };
        if sid_len == 0 {
            return None;
        }
        // A SID holds 32-bit sub-authorities: the buffer is `u32`s.
        let mut sid = vec![0u32; (sid_len as usize).div_ceil(4)];
        let mut domain = vec![0u16; domain_len as usize];
        // SAFETY: the buffers have the sizes the sizing call asked for.
        let ok = unsafe {
            LookupAccountNameW(
                ptr::null(),
                account.as_ptr(),
                sid.as_mut_ptr().cast(),
                &mut sid_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            )
        };
        if ok == 0 || kind != SidTypeUser {
            return None;
        }
        let sid = sid_string(sid.as_mut_ptr().cast()).ok()?;
        Some(User {
            name: name.to_owned(),
            home: profile_dir(&sid).unwrap_or_default(),
            domain: String::from_utf16_lossy(&domain[..domain_len as usize]),
            sid,
        })
    }

    /// The account this process runs as, from its token.
    pub fn current() -> Option<User> {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: the pseudo handle of this process is valid; `token` is
        // closed by `Handle`.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let token = Handle(token);
        let mut len = 0u32;
        // SAFETY: a sizing call.
        unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut len) };
        // SAFETY: reads this thread's last error.
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `buffer` holds `len` bytes, aligned for `TOKEN_USER`.
        if unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                len,
                &mut len,
            )
        } == 0
        {
            return None;
        }
        // SAFETY: filled with a `TOKEN_USER` whose SID points into
        // `buffer`, which outlives every use below.
        let sid: PSID = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let (name, domain) = account_of(sid)?;
        let sid = sid_string(sid).ok()?;
        Some(User {
            name,
            home: std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .or_else(|| profile_dir(&sid))
                .unwrap_or_default(),
            domain,
            sid,
        })
    }

    /// The name and domain of the account `sid` names.
    fn account_of(sid: PSID) -> Option<(String, String)> {
        let (mut name_len, mut domain_len, mut kind): (u32, u32, SID_NAME_USE) = (0, 0, 0);
        // SAFETY: a sizing call with null buffers.
        unsafe {
            LookupAccountSidW(
                ptr::null(),
                sid,
                ptr::null_mut(),
                &mut name_len,
                ptr::null_mut(),
                &mut domain_len,
                &mut kind,
            )
        };
        let mut name = vec![0u16; name_len as usize];
        let mut domain = vec![0u16; domain_len as usize];
        // SAFETY: the buffers have the sizes the sizing call asked for.
        let ok = unsafe {
            LookupAccountSidW(
                ptr::null(),
                sid,
                name.as_mut_ptr(),
                &mut name_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            )
        };
        (ok != 0).then(|| {
            (
                String::from_utf16_lossy(&name[..name_len as usize]),
                String::from_utf16_lossy(&domain[..domain_len as usize]),
            )
        })
    }

    /// The profile directory of the account `sid`, once it has one.
    fn profile_dir(sid: &str) -> Option<PathBuf> {
        let key = wide(format!(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid}"
        ));
        let value = wide("ProfileImagePath");
        let mut len = 0u32;
        // SAFETY: a sizing call; `RRF_RT_REG_SZ` also takes the
        // `REG_EXPAND_SZ` the value is, expanded.
        let error = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut len,
            )
        };
        if error != 0 {
            return None;
        }
        let mut text = vec![0u16; (len as usize).div_ceil(2)];
        // SAFETY: `text` holds `len` bytes.
        let error = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                text.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if error != 0 {
            return None;
        }
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        Some(PathBuf::from(String::from_utf16_lossy(&text[..end])))
    }
}

#[cfg(windows)]
pub use imp::{SYSTEM_SID, by_name, current};

/// Whether this process runs as LocalSystem, which serves every mapped user
/// as the Windows service.
#[cfg(windows)]
pub fn is_root() -> bool {
    current().is_some_and(|user| user.sid == SYSTEM_SID)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use weida::{Fingerprint, PeerIdentity};
    use zeughaus_link::route::Caller;

    use super::*;

    #[cfg(unix)]
    fn user(name: &str, id: u32) -> User {
        User {
            name: name.to_owned(),
            uid: id,
            gid: id,
            home: PathBuf::from(format!("/home/{name}")),
            shell: "/bin/sh".to_owned(),
            groups: vec![id],
        }
    }

    #[cfg(windows)]
    fn user(name: &str, id: u32) -> User {
        User {
            name: name.to_owned(),
            home: PathBuf::from(format!(r"C:\Users\{name}")),
            sid: format!("S-1-5-21-1-2-3-{id}"),
            domain: "HOST".to_owned(),
        }
    }

    /// The peer a process of the user with `id` is on this platform's local
    /// transport.
    #[cfg(unix)]
    fn local(id: u32) -> PeerIdentity {
        PeerIdentity::Local(weida::LocalPrincipal {
            uid: id,
            gid: id,
            pid: Some(7),
        })
    }

    #[cfg(windows)]
    fn local(id: u32) -> PeerIdentity {
        PeerIdentity::Windows(weida::WindowsPrincipal {
            sid: Arc::from(format!("S-1-5-21-1-2-3-{id}")),
            pid: Some(7),
        })
    }

    #[test]
    fn a_local_peer_is_the_served_user_it_runs_as_and_no_other() {
        let served = [user("hannes", 1000), user("zeughaus", 1001)];
        assert_eq!(
            caller_of(&local(1001), served.iter()),
            Some(Caller::Local {
                user: "zeughaus".to_owned()
            })
        );
        // A user of the host the daemon does not serve is nobody here.
        assert_eq!(caller_of(&local(1002), served.iter()), None);
        let key = Fingerprint::from_bytes([7; 32]);
        assert_eq!(
            caller_of(&PeerIdentity::Key(key), served.iter()),
            Some(Caller::Key(key.to_string()))
        );
    }

    /// The other platform's proof names nobody: a uid is no SID.
    #[test]
    fn a_principal_of_the_other_platform_is_nobody() {
        let served = [user("hannes", 1000)];
        #[cfg(unix)]
        let foreign = PeerIdentity::Windows(weida::WindowsPrincipal {
            sid: Arc::from("S-1-5-21-1-2-3-1000"),
            pid: None,
        });
        #[cfg(windows)]
        let foreign = PeerIdentity::Local(weida::LocalPrincipal {
            uid: 1000,
            gid: 1000,
            pid: None,
        });
        assert_eq!(caller_of(&foreign, served.iter()), None);
    }

    mod io {
        use super::super::*;

        #[test]
        fn the_current_user_reads_back_by_name() {
            let me = current().expect("the user running the tests is in the account database");
            let again = by_name(&me.name).expect("the current user by name");
            #[cfg(unix)]
            {
                assert_eq!(again.uid, me.uid);
                assert!(me.groups.contains(&me.gid));
            }
            #[cfg(windows)]
            assert_eq!(again.sid, me.sid);
            assert!(by_name("no-such-user-of-zeughaus").is_none());
        }
    }
}
