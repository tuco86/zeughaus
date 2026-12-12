//! The logs of the Windows service and of the processes it starts as their
//! users: no console or journal takes their errors there, so each writes to
//! a `zeughausd.log`, and one previous file beyond 10 MB is kept, as the
//! boot task's wrapper kept it.

use std::fs::File;
use std::path::Path;

/// The log's file name: in the service's state directory for the daemon, in
/// a user's state directory for their worker and shims.
pub const LOG: &str = "zeughausd.log";

/// The size beyond which a log is moved aside.
const LIMIT: u64 = 10 << 20;

/// Moves `path` to `<path>.1` once it is beyond 10 MB, replacing the one
/// before. A process still writing to it writes on into the moved file.
pub fn rotate(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() > LIMIT) {
        let mut previous = path.as_os_str().to_owned();
        previous.push(".1");
        if let Err(e) = std::fs::rename(path, &previous) {
            eprintln!("[daemon] cannot move {} aside: {e}", path.display());
        }
    }
}

/// `path` opened for appending, its directory created.
pub fn open(path: &Path) -> Result<File, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))
}

/// Makes `path` the stderr of this process, rotated first: what the daemon
/// says from then on goes there.
pub fn redirect_stderr(path: &Path) -> Result<(), String> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};

    rotate(path);
    let file = open(path)?;
    // The handle stays open for as long as the process writes to it.
    let handle = file.into_raw_handle();
    // SAFETY: `handle` is an open file this process keeps.
    if unsafe { SetStdHandle(STD_ERROR_HANDLE, handle) } == 0 {
        return Err(format!(
            "cannot write the log to {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}
