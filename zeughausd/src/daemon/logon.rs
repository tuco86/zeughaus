//! A served user's logon on Windows: what the service starts that user's
//! worker and shims with, as that user, without a password.
//!
//! - **Token**: an S4U logon through the LSA, logon type Batch, as Task
//!   Scheduler makes one for a task that stores no password
//!   (`MSV1_0_S4U_LOGON` for a local account, `KERB_S4U_LOGON` for a domain
//!   one). It carries no network credentials and opens no DPAPI secrets,
//!   and the account needs the right "Log on as a batch job". Made once per
//!   user and kept while the daemon runs.
//! - **Profile**: loaded once and kept loaded, so `HKCU` and
//!   `%LOCALAPPDATA%` exist; an account that never logged on gets its
//!   profile created here.
//! - **Environment**: `CreateEnvironmentBlock` of the token, which carries
//!   the user's own variables from `HKCU\Environment`; made again for every
//!   start, so a variable set since reaches the next process.
//! - **Window station**: session 0's service desktop admits LocalSystem
//!   alone, and a console program started on it fails to initialise
//!   (`0xC0000142`). Each user gets the window station `zeughaus-<user>`
//!   with the desktop `Default`, both granting that user's SID.
//! - **Process**: `CreateProcessAsUserW`, detached, in a process group of
//!   its own, out of the daemon's job where the job allows it, in the
//!   profile directory; stdin and stdout are `NUL`, stderr the log the
//!   caller opened, and no other handle is inherited.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{
    ERROR_LOGON_TYPE_NOT_GRANTED, GENERIC_ALL, HANDLE, HANDLE_FLAG_INHERIT, LUID,
    SetHandleInformation,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    KERB_S4U_LOGON, KerbS4ULogon, LSA_STRING, LSA_UNICODE_STRING, LsaDeregisterLogonProcess,
    LsaFreeReturnBuffer, LsaLogonUser, LsaLookupAuthenticationPackage, LsaNtStatusToWinError,
    LsaRegisterLogonProcess, MSV1_0_S4U_LOGON, MsV1_0S4ULogon, SECURITY_LOGON_TYPE,
};
use windows_sys::Win32::Security::{AllocateLocallyUniqueId, QUOTA_LIMITS, TOKEN_SOURCE};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, GetProcessWindowStation, HDESK, HWINSTA,
    SetProcessWindowStation,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT,
    CreateProcessAsUserW, DETACHED_PROCESS, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    STARTUPINFOW, UpdateProcThreadAttribute,
};
use windows_sys::Win32::System::WindowsProgramming::GetComputerNameW;
use windows_sys::Win32::UI::Shell::{GetUserProfileDirectoryW, LoadUserProfileW, PROFILEINFOW};

use super::users::User;
use super::win::{Descriptor, Handle, wide};

/// `PI_NOUI` of `userenv.h`: a profile that cannot be loaded says so in the
/// error, never in a dialog.
const PI_NOUI: u32 = 1;

/// The rights a user gets on their window station: `WINSTA_ALL_ACCESS` and
/// the standard rights.
const STATION_ACCESS: u32 = 0x000f_037f;

/// The rights a user gets on their desktop: every desktop right and the
/// standard rights.
const DESKTOP_ACCESS: u32 = 0x000f_01ff;

/// The DACL of a user's window station: LocalSystem, which creates it, and
/// the user, whose processes run in it.
pub fn station_sddl(sid: &str) -> String {
    format!("D:P(A;;{STATION_ACCESS:#x};;;SY)(A;;{STATION_ACCESS:#x};;;{sid})")
}

/// The DACL of the desktop in a user's window station.
pub fn desktop_sddl(sid: &str) -> String {
    format!("D:P(A;;{DESKTOP_ACCESS:#x};;;SY)(A;;{DESKTOP_ACCESS:#x};;;{sid})")
}

/// A handle the daemon keeps for as long as it runs: a loaded profile, a
/// window station and its desktop.
struct Kept<T>(#[allow(dead_code)] T);

// SAFETY: the kept handles are never used through this value again.
unsafe impl<T> Send for Kept<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for Kept<T> {}

/// One served user's logon.
pub struct Session {
    name: String,
    token: Handle,
    /// The user's profile directory.
    pub home: PathBuf,
    /// The user's state directory, as their own processes resolve it from
    /// the logon's environment (`ZEUGHAUS_STATE_DIR` among the user's
    /// variables included).
    pub state_dir: PathBuf,
    /// `zeughaus-<user>\Default`, NUL-terminated.
    desktop: Vec<u16>,
    _kept: [Kept<*mut c_void>; 3],
}

impl Session {
    /// Logs `user` on, loads their profile and gives them a window station.
    pub fn open(user: &User) -> Result<Session, String> {
        let token = s4u(user)?;
        let mut name = wide(&user.name);
        let mut profile = PROFILEINFOW {
            dwSize: size_of::<PROFILEINFOW>() as u32,
            dwFlags: PI_NOUI,
            lpUserName: name.as_mut_ptr(),
            ..Default::default()
        };
        // SAFETY: `profile` is a complete `PROFILEINFOW` whose name outlives
        // the call; the hive it loads stays loaded through `_kept`.
        if unsafe { LoadUserProfileW(token.0, &mut profile) } == 0 {
            return Err(format!(
                "cannot load the profile of {}: {}",
                user.name,
                io::Error::last_os_error()
            ));
        }
        let home = profile_dir(&token)
            .map_err(|e| format!("the profile directory of {}: {e}", user.name))?;
        let environment = environment(&token, &user.name)?;
        let state_dir =
            zeughaus_link::credentials::state_dir_from(|key| env_var(&environment, key));
        let (station, desktop, path) = station(user)?;
        Ok(Session {
            name: user.name.clone(),
            token,
            home,
            state_dir,
            desktop: path,
            _kept: [Kept(profile.hProfile), Kept(station), Kept(desktop)],
        })
    }

    /// Starts `exe` with `args` as the user; `stderr` is where its errors go.
    pub fn spawn(&self, exe: &Path, args: &[OsString], stderr: &File) -> Result<(), String> {
        let environment = environment(&self.token, &self.name)?;
        let null = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("NUL")
            .map_err(|e| format!("NUL: {e}"))?;
        let handles = [
            null.as_raw_handle() as HANDLE,
            stderr.as_raw_handle() as HANDLE,
        ];
        for handle in handles {
            // SAFETY: both handles are open files of this process.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) }
                == 0
            {
                return Err(format!(
                    "cannot hand a file to the process: {}",
                    io::Error::last_os_error()
                ));
            }
        }
        let list = HandleList::new(&handles)?;
        let mut desktop = self.desktop.clone();
        let mut info = STARTUPINFOEXW::default();
        info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        info.StartupInfo.lpDesktop = desktop.as_mut_ptr();
        info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        info.StartupInfo.hStdInput = handles[0];
        info.StartupInfo.hStdOutput = handles[0];
        info.StartupInfo.hStdError = handles[1];
        info.lpAttributeList = list.list;
        let application = wide(exe);
        let cwd = wide(&self.home);
        let start = |flags: u32| {
            let mut line = command_line(exe.as_os_str(), args);
            let mut process = PROCESS_INFORMATION::default();
            // SAFETY: every pointer is valid for the call: the strings are
            // NUL-terminated, the command line is writable as the call
            // requires, the environment is a complete Unicode block, and
            // `info` is a `STARTUPINFOEXW` whose attribute list and handles
            // outlive the call.
            let ok = unsafe {
                CreateProcessAsUserW(
                    self.token.0,
                    application.as_ptr(),
                    line.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    1,
                    flags,
                    environment.as_ptr().cast(),
                    cwd.as_ptr(),
                    ptr::from_ref(&info).cast::<STARTUPINFOW>(),
                    &mut process,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            drop((Handle(process.hProcess), Handle(process.hThread)));
            Ok(())
        };
        let flags = CREATE_NEW_PROCESS_GROUP
            | DETACHED_PROCESS
            | CREATE_UNICODE_ENVIRONMENT
            | EXTENDED_STARTUPINFO_PRESENT;
        // A job that forbids breaking away refuses the flag: the process
        // then stays in the daemon's job.
        start(flags | CREATE_BREAKAWAY_FROM_JOB)
            .or_else(|_| start(flags))
            .map_err(|e| format!("cannot start {} as {}: {e}", exe.display(), self.name))
    }
}

/// The value of `key` in an environment block, compared as Windows does:
/// without regard to ASCII case.
pub fn env_var(block: &[u16], key: &str) -> Option<OsString> {
    let key: Vec<u16> = key.encode_utf16().collect();
    block
        .split(|&c| c == 0)
        .take_while(|entry| !entry.is_empty())
        .find_map(|entry| {
            // A leading `=` belongs to the name (`=C:=C:\dir`).
            let at = entry.iter().skip(1).position(|&c| c == u16::from(b'='))? + 1;
            let (name, value) = (&entry[..at], &entry[at + 1..]);
            let same =
                name.len() == key.len() && name.iter().zip(&key).all(|(a, b)| fold(*a) == fold(*b));
            same.then(|| String::from_utf16_lossy(value).into())
        })
}

fn fold(unit: u16) -> u16 {
    match unit {
        0x61..=0x7a => unit - 0x20,
        _ => unit,
    }
}

/// The command line `CreateProcess` takes for `program` and `args`, quoted
/// the way the C runtime splits it again: the program always in quotes, an
/// argument in quotes when it is empty or holds a space or tab, a quote
/// escaped, and backslashes doubled where they precede a quote.
pub fn command_line(program: &OsStr, args: &[OsString]) -> Vec<u16> {
    let mut line: Vec<u16> = Vec::new();
    line.push(u16::from(b'"'));
    line.extend(program.encode_wide());
    line.push(u16::from(b'"'));
    for arg in args {
        line.push(u16::from(b' '));
        let arg: Vec<u16> = arg.encode_wide().collect();
        let quote = arg.is_empty()
            || arg
                .iter()
                .any(|&c| c == u16::from(b' ') || c == u16::from(b'\t'));
        if quote {
            line.push(u16::from(b'"'));
        }
        let mut backslashes = 0;
        for &c in &arg {
            if c == u16::from(b'\\') {
                backslashes += 1;
            } else {
                if c == u16::from(b'"') {
                    line.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes + 1));
                }
                backslashes = 0;
            }
            line.push(c);
        }
        if quote {
            line.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes));
            line.push(u16::from(b'"'));
        }
    }
    line.push(0);
    line
}

/// The handles a process is to inherit, and nothing else.
struct HandleList {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _buffer: Vec<u64>,
    _handles: Box<[HANDLE]>,
}

impl HandleList {
    fn new(handles: &[HANDLE]) -> Result<HandleList, String> {
        let failed = |what: &str| format!("{what}: {}", io::Error::last_os_error());
        let mut size = 0usize;
        // SAFETY: a sizing call; it fails and says how much it needs.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size) };
        let mut buffer = vec![0u64; size.div_ceil(8)];
        let list: LPPROC_THREAD_ATTRIBUTE_LIST = buffer.as_mut_ptr().cast();
        // SAFETY: `buffer` holds `size` bytes, aligned for the list.
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) } == 0 {
            return Err(failed("InitializeProcThreadAttributeList"));
        }
        let handles: Box<[HANDLE]> = handles.into();
        // SAFETY: `handles` lives in the returned value as long as the
        // list, which reads it when the process is created.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(&*handles),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        let list = HandleList {
            list,
            _buffer: buffer,
            _handles: handles,
        };
        if ok == 0 {
            return Err(failed("UpdateProcThreadAttribute"));
        }
        Ok(list)
    }
}

impl Drop for HandleList {
    fn drop(&mut self) {
        // SAFETY: initialised in `new`, deleted once.
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

/// An `LSA_STRING` over `text`, which outlives its use.
fn lsa_string(text: &[u8]) -> LSA_STRING {
    LSA_STRING {
        Length: text.len() as u16,
        MaximumLength: text.len() as u16,
        Buffer: text.as_ptr().cast_mut(),
    }
}

/// An S4U logon request: the header `T` followed by its two strings in one
/// buffer, which is what the LSA reads the strings' addresses against.
fn s4u_request<T>(
    first: &str,
    second: &str,
    header: impl FnOnce(LSA_UNICODE_STRING, LSA_UNICODE_STRING) -> T,
) -> (Vec<u64>, u32) {
    let first: Vec<u16> = first.encode_utf16().collect();
    let second: Vec<u16> = second.encode_utf16().collect();
    let head = size_of::<T>();
    let bytes = head + 2 * (first.len() + second.len());
    let mut buffer = vec![0u64; bytes.div_ceil(8)];
    let base = buffer.as_mut_ptr().cast::<u8>();
    let string = |at: *mut u16, len: usize| LSA_UNICODE_STRING {
        Length: (2 * len) as u16,
        MaximumLength: (2 * len) as u16,
        Buffer: at,
    };
    // SAFETY: `buffer` holds `bytes` bytes, 8-aligned; the header takes the
    // first `head` (a multiple of 8 for these headers), the strings follow
    // it back to back, and nothing is written past the end.
    unsafe {
        let first_at = base.add(head).cast::<u16>();
        ptr::copy_nonoverlapping(first.as_ptr(), first_at, first.len());
        let second_at = first_at.add(first.len());
        ptr::copy_nonoverlapping(second.as_ptr(), second_at, second.len());
        base.cast::<T>().write(header(
            string(first_at, first.len()),
            string(second_at, second.len()),
        ));
    }
    (buffer, bytes as u32)
}

/// The LSA connection of a logon process, deregistered on drop.
struct Lsa(HANDLE);

impl Drop for Lsa {
    fn drop(&mut self) {
        // SAFETY: registered in `s4u`, deregistered once.
        unsafe { LsaDeregisterLogonProcess(self.0) };
    }
}

/// An S4U logon of `user`: a primary token without a password.
fn s4u(user: &User) -> Result<Handle, String> {
    let lsa_error = |what: &str, status: i32| {
        // SAFETY: a plain conversion of a status code.
        let code = unsafe { LsaNtStatusToWinError(status) };
        format!("{what}: {}", io::Error::from_raw_os_error(code as i32))
    };
    let process = b"zeughausd";
    let mut lsa: HANDLE = ptr::null_mut();
    let mut mode = 0u32;
    // SAFETY: the name outlives the call; `lsa` receives the connection
    // `Lsa` deregisters. LocalSystem holds the TCB privilege it needs.
    let status = unsafe { LsaRegisterLogonProcess(&lsa_string(process), &mut lsa, &mut mode) };
    if status != 0 {
        return Err(lsa_error("LsaRegisterLogonProcess", status));
    }
    let lsa = Lsa(lsa);
    let local = user.domain.eq_ignore_ascii_case(&computer_name()?);
    let (package, (request, len)): (&[u8], _) = if local {
        (
            b"MICROSOFT_AUTHENTICATION_PACKAGE_V1_0",
            s4u_request(&user.name, &user.domain, |name, domain| MSV1_0_S4U_LOGON {
                MessageType: MsV1_0S4ULogon,
                Flags: 0,
                UserPrincipalName: name,
                DomainName: domain,
            }),
        )
    } else {
        (
            b"Kerberos",
            s4u_request(&user.name, &user.domain, |name, realm| KERB_S4U_LOGON {
                MessageType: KerbS4ULogon,
                Flags: 0,
                ClientUpn: name,
                ClientRealm: realm,
            }),
        )
    };
    let mut id = 0u32;
    // SAFETY: the package name outlives the call.
    let status = unsafe { LsaLookupAuthenticationPackage(lsa.0, &lsa_string(package), &mut id) };
    if status != 0 {
        return Err(lsa_error("LsaLookupAuthenticationPackage", status));
    }
    let mut source = TOKEN_SOURCE {
        SourceName: b"zeughaus".map(|b| b as i8),
        SourceIdentifier: LUID::default(),
    };
    // SAFETY: a valid out-pointer.
    unsafe { AllocateLocallyUniqueId(&mut source.SourceIdentifier) };
    let origin = b"zeughausd";
    let mut profile: *mut c_void = ptr::null_mut();
    let mut profile_len = 0u32;
    let mut logon = LUID::default();
    let mut token: HANDLE = ptr::null_mut();
    let mut quotas = QUOTA_LIMITS::default();
    let mut sub_status = 0i32;
    // SAFETY: every input outlives the call, the request is one buffer
    // with its strings inside it, and every out-pointer is valid; the
    // profile buffer is freed and the token closed by `Handle`.
    let status = unsafe {
        LsaLogonUser(
            lsa.0,
            &lsa_string(origin),
            SECURITY_LOGON_TYPE::Batch,
            id,
            request.as_ptr().cast(),
            len,
            ptr::null(),
            &source,
            &mut profile,
            &mut profile_len,
            &mut logon,
            &mut token,
            &mut quotas,
            &mut sub_status,
        )
    };
    if !profile.is_null() {
        // SAFETY: allocated by the LSA for this call, freed once.
        unsafe { LsaFreeReturnBuffer(profile) };
    }
    if status != 0 {
        // SAFETY: a plain conversion of a status code.
        let code = unsafe { LsaNtStatusToWinError(status) };
        if code == ERROR_LOGON_TYPE_NOT_GRANTED {
            return Err(format!(
                "{} may not log on as a batch job: grant the account the right \
                 \"Log on as a batch job\" (SeBatchLogonRight)",
                user.name
            ));
        }
        return Err(format!(
            "cannot log {} on (S4U, {}): {} (sub-status {sub_status:#x})",
            user.name,
            if local {
                "local account"
            } else {
                "domain account"
            },
            io::Error::from_raw_os_error(code as i32)
        ));
    }
    Ok(Handle(token))
}

/// This computer's NetBIOS name, which a local account's domain is.
fn computer_name() -> Result<String, String> {
    let mut buffer = [0u16; 64];
    let mut len = buffer.len() as u32;
    // SAFETY: `buffer` holds `len` units.
    if unsafe { GetComputerNameW(buffer.as_mut_ptr(), &mut len) } == 0 {
        return Err(format!(
            "this computer's name: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(String::from_utf16_lossy(&buffer[..len as usize]))
}

/// The environment a new logon of `token` gets: a block of NUL-terminated
/// `NAME=value` entries ending in an empty one. Made anew at every call, so
/// what the user set since is in it.
fn environment(token: &Handle, name: &str) -> Result<Vec<u16>, String> {
    let mut block: *mut c_void = ptr::null_mut();
    // SAFETY: `block` receives a block freed below; the token is a primary
    // token.
    if unsafe { CreateEnvironmentBlock(&mut block, token.0, 0) } == 0 {
        return Err(format!(
            "the environment of {name}: {}",
            io::Error::last_os_error()
        ));
    }
    let start = block.cast::<u16>();
    let mut len = 0;
    // SAFETY: the block ends in two NULs, which bound the walk.
    while unsafe { *start.add(len) != 0 || *start.add(len + 1) != 0 } {
        len += 1;
    }
    // SAFETY: the `len + 2` units up to and with the final NULs are the
    // block's.
    let copy = unsafe { std::slice::from_raw_parts(start, len + 2) }.to_vec();
    // SAFETY: made by `CreateEnvironmentBlock`, freed once.
    unsafe { DestroyEnvironmentBlock(block) };
    Ok(copy)
}

/// The profile directory of the account `token` is a logon of.
fn profile_dir(token: &Handle) -> io::Result<PathBuf> {
    let mut len = 0u32;
    // SAFETY: a sizing call.
    unsafe { GetUserProfileDirectoryW(token.0, ptr::null_mut(), &mut len) };
    let mut text = vec![0u16; len as usize];
    // SAFETY: `text` holds `len` units.
    if unsafe { GetUserProfileDirectoryW(token.0, text.as_mut_ptr(), &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    Ok(PathBuf::from(String::from_utf16_lossy(&text[..end])))
}

/// Window stations are created through this process's current one, which
/// the creation switches for a moment.
static STATION: Mutex<()> = Mutex::new(());

/// The window station `zeughaus-<user>` with its desktop `Default`, made or
/// opened again, and the desktop's path for `STARTUPINFO`.
fn station(user: &User) -> Result<(HWINSTA, HDESK, Vec<u16>), String> {
    let name = format!("zeughaus-{}", user.name);
    let station_dacl = Descriptor::from_sddl(&station_sddl(&user.sid))
        .map_err(|e| format!("the window station's descriptor: {e}"))?;
    let desktop_dacl = Descriptor::from_sddl(&desktop_sddl(&user.sid))
        .map_err(|e| format!("the desktop's descriptor: {e}"))?;
    let _switch = STATION.lock().unwrap_or_else(|e| e.into_inner());
    let attributes = station_dacl.attributes();
    // SAFETY: the name is NUL-terminated and the attributes point to a
    // descriptor that outlives the call. An existing station is opened.
    let station =
        unsafe { CreateWindowStationW(wide(&name).as_ptr(), 0, GENERIC_ALL, &attributes) };
    if station.is_null() {
        return Err(format!(
            "cannot create the window station {name}: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: the current station of this process, restored below.
    let previous = unsafe { GetProcessWindowStation() };
    // SAFETY: `station` is the handle just made.
    if unsafe { SetProcessWindowStation(station) } == 0 {
        return Err(format!(
            "cannot enter the window station {name}: {}",
            io::Error::last_os_error()
        ));
    }
    let attributes = desktop_dacl.attributes();
    // SAFETY: as for the station; the desktop is made in the station this
    // process is in now, and an existing one is opened.
    let desktop = unsafe {
        CreateDesktopW(
            wide("Default").as_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            GENERIC_ALL,
            &attributes,
        )
    };
    let created = io::Error::last_os_error();
    // SAFETY: the station this process was in before.
    unsafe { SetProcessWindowStation(previous) };
    if desktop.is_null() {
        return Err(format!("cannot create the desktop of {name}: {created}"));
    }
    Ok((station, desktop, wide(format!(r"{name}\Default"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(entries: &[&str]) -> Vec<u16> {
        let mut block: Vec<u16> = Vec::new();
        for entry in entries {
            block.extend(entry.encode_utf16());
            block.push(0);
        }
        block.push(0);
        block
    }

    #[test]
    fn a_variable_is_found_without_regard_to_case() {
        let env = block(&[
            "=C:=C:\\work",
            "Path=C:\\bin",
            "ZEUGHAUS_STATE_DIR=C:\\zeughaus\\state",
        ]);
        assert_eq!(
            env_var(&env, "zeughaus_state_dir"),
            Some(OsString::from("C:\\zeughaus\\state"))
        );
        assert_eq!(env_var(&env, "PATH"), Some(OsString::from("C:\\bin")));
        assert_eq!(env_var(&env, "=C:"), Some(OsString::from("C:\\work")));
        assert_eq!(env_var(&env, "LOCALAPPDATA"), None);
        assert_eq!(env_var(&block(&[]), "PATH"), None);
    }

    #[test]
    fn the_command_line_splits_back_into_the_arguments() {
        let args: Vec<OsString> = ["worker", "--state-dir", r"C:\a b\", r#"x"y"#, ""]
            .into_iter()
            .map(OsString::from)
            .collect();
        let line = command_line(
            OsStr::new(r"C:\Program Files\zeughaus\zeughausd.exe"),
            &args,
        );
        assert_eq!(
            String::from_utf16(&line[..line.len() - 1]).unwrap(),
            r#""C:\Program Files\zeughaus\zeughausd.exe" worker --state-dir "C:\a b\\" x\"y """#
        );
        assert_eq!(line.last(), Some(&0));
    }

    #[test]
    fn a_users_station_and_desktop_admit_that_user_and_local_system() {
        let sid = "S-1-5-21-1-2-3-1001";
        for (sddl, rights) in [
            (station_sddl(sid), STATION_ACCESS),
            (desktop_sddl(sid), DESKTOP_ACCESS),
        ] {
            assert_eq!(
                super::super::win::aces(&sddl),
                [(rights, "S-1-5-18".to_owned()), (rights, sid.to_owned())],
                "{sddl}"
            );
        }
    }
}
