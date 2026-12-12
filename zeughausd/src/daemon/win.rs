//! The Win32 pieces the daemon's Windows parts share: wide strings, SIDs,
//! security descriptors made from SDDL, DACLs of files and the privileges
//! of this process's token.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, AdjustTokenPrivileges, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
    LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SE_PRIVILEGE_ENABLED, SECURITY_ATTRIBUTES, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::core::PCWSTR;

/// The service's state directory: LocalSystem and the administrators, and
/// nothing inherited from `%ProgramData%`, whose default lets every user
/// read. It holds the host key and every user's workspace.
pub const STATE_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// `local.json`: readable by every account that signed in as well, whose
/// clients find the service's pipe in it.
pub const LOCAL_JSON_SDDL: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;AU)";

/// `share\` in the state directory: what every served user's worker reads
/// (`maintain.toml`), written by the service and the installer alone.
pub const SHARE_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;AU)";

/// `text` as a NUL-terminated UTF-16 string.
pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

/// The text of a NUL-terminated wide string.
///
/// # Safety
///
/// `text` points to a readable NUL-terminated UTF-16 string.
pub unsafe fn from_wide(text: *const u16) -> String {
    let mut len = 0;
    // SAFETY: the caller guarantees a terminating NUL within the string.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` units before the NUL are readable.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) })
}

/// The string form (`S-1-5-...`) of `sid`.
pub fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = ptr::null_mut();
    // SAFETY: `sid` is a valid SID the caller holds; `text` receives a
    // `LocalAlloc`ed string, freed below.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success `text` is a NUL-terminated wide string.
    let string = unsafe { from_wide(text) };
    // SAFETY: allocated by the call above, freed once.
    unsafe { LocalFree(text.cast()) };
    Ok(string)
}

/// A handle closed on drop.
pub struct Handle(pub HANDLE);

// SAFETY: a kernel handle may be used and closed from any thread.
unsafe impl Send for Handle {}
// SAFETY: as above; nothing here mutates through a shared reference.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed exactly once.
        unsafe { CloseHandle(self.0) };
    }
}

/// A security descriptor made from SDDL, freed on drop.
pub struct Descriptor(PSECURITY_DESCRIPTOR);

// SAFETY: written once by the conversion and only read afterwards.
unsafe impl Send for Descriptor {}
// SAFETY: as above.
unsafe impl Sync for Descriptor {}

impl Descriptor {
    pub fn from_sddl(sddl: &str) -> io::Result<Descriptor> {
        let text = wide(sddl);
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `text` is NUL-terminated and outlives the call; `sd`
        // receives a `LocalAlloc`ed self-relative descriptor that `Drop`
        // frees.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Descriptor(sd))
    }

    /// Attributes that give an object this descriptor as it is created;
    /// valid while `self` lives.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }

    fn dacl(&self) -> io::Result<*mut ACL> {
        let (mut present, mut defaulted) = (0, 0);
        let mut dacl: *mut ACL = ptr::null_mut();
        // SAFETY: `self.0` is a valid descriptor; the out-pointers are
        // valid, and the DACL points into the descriptor.
        let ok =
            unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(dacl)
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the conversion, which documents `LocalFree`.
        unsafe { LocalFree(self.0) };
    }
}

/// Replaces the DACL of the file or directory at `path` with the one `sddl`
/// describes, protected from what its parent would pass on. Entries it
/// marks inheritable reach what the directory holds already.
pub fn set_dacl(path: &Path, sddl: &str) -> io::Result<()> {
    let descriptor = Descriptor::from_sddl(sddl)?;
    let dacl = descriptor.dacl()?;
    let name = wide(path);
    // SAFETY: `name` is NUL-terminated, `dacl` lives in `descriptor`, which
    // outlives the call; owner, group and SACL are left as they are.
    let error = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            dacl,
            ptr::null(),
        )
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    Ok(())
}

/// Enables each of `names` this process's token holds. A privilege the
/// token does not hold is left out; its absence shows in the call that
/// needs it.
pub fn enable_privileges(names: &[PCWSTR]) -> io::Result<()> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the pseudo handle of this process is always valid; `token`
    // receives a handle closed by `Handle`.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let token = Handle(token);
    for &name in names {
        let mut luid = LUID::default();
        // SAFETY: `name` is a NUL-terminated privilege name constant.
        if unsafe { LookupPrivilegeValueW(ptr::null(), name, &mut luid) } == 0 {
            continue;
        }
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: `privileges` is a complete one-entry list; the previous
        // state is not asked for.
        let ok = unsafe {
            AdjustTokenPrivileges(token.0, 0, &privileges, 0, ptr::null_mut(), ptr::null_mut())
        };
        // SAFETY: reads this thread's last error, set by the call above.
        if ok == 0 && unsafe { GetLastError() } != ERROR_NOT_ALL_ASSIGNED {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The access-allowed entries of the DACL `sddl` describes, each as its
/// rights and the SID they are granted to.
#[cfg(test)]
pub fn aces(sddl: &str) -> Vec<(u32, String)> {
    use windows_sys::Win32::Security::{ACCESS_ALLOWED_ACE, GetAce};

    let descriptor = Descriptor::from_sddl(sddl).expect("a valid descriptor");
    let dacl = descriptor.dacl().expect("a DACL");
    // SAFETY: `dacl` points into `descriptor`, which outlives every read.
    let count = unsafe { (*dacl).AceCount };
    (0..u32::from(count))
        .map(|index| {
            let mut ace: *mut std::ffi::c_void = ptr::null_mut();
            // SAFETY: `index` is below the ACL's count.
            assert_ne!(unsafe { GetAce(dacl, index, &mut ace) }, 0);
            let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
            // SAFETY: every entry these descriptors hold is access-allowed;
            // its SID starts at `SidStart`, inside the ACL.
            unsafe {
                assert_eq!((*allowed).Header.AceType, 0, "an access-allowed entry");
                let sid = ptr::addr_of_mut!((*allowed).SidStart).cast();
                ((*allowed).Mask, sid_string(sid).expect("a SID"))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: u32 = 0x001f_01ff;
    const READ: u32 = 0x0012_0089;
    const SYSTEM: &str = "S-1-5-18";
    const ADMINISTRATORS: &str = "S-1-5-32-544";
    const AUTHENTICATED_USERS: &str = "S-1-5-11";

    #[test]
    fn the_state_directory_is_local_system_and_the_administrators_alone() {
        let owners = vec![(ALL, SYSTEM.to_owned()), (ALL, ADMINISTRATORS.to_owned())];
        assert_eq!(aces(STATE_DIR_SDDL), owners);
        let mut readable = owners;
        readable.push((READ, AUTHENTICATED_USERS.to_owned()));
        // Every signed-in account reads where the pipe is and what its
        // worker maintains, and writes neither.
        assert_eq!(aces(LOCAL_JSON_SDDL), readable);
        assert_eq!(aces(SHARE_SDDL), readable);
    }
}
