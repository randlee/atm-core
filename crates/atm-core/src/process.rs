#[cfg(unix)]
pub fn process_is_alive(pid: u32) -> bool {
    let pid: libc::pid_t = match pid.try_into() {
        Ok(pid) => pid,
        Err(_) => return false,
    };
    // SAFETY: libc::kill with signal 0 performs an existence/permission check
    // only and does not deliver a signal.
    let result = unsafe { libc::kill(pid, 0) };
    if result == 0 {
        return true;
    }

    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
pub fn process_is_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: OpenProcess is called read-only for process liveness inspection.
    let process_id: u32 = pid;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if handle.is_null() {
        return false;
    }

    let mut exit_code = 0u32;
    // SAFETY: handle was returned by OpenProcess and remains valid until CloseHandle below.
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    // SAFETY: handle was opened successfully above and must be closed once.
    unsafe { CloseHandle(handle) };
    ok != 0 && exit_code == STILL_ACTIVE as u32
}

/// Local process identity read by the daemon to distinguish reused PIDs.
pub struct ProcessIdentity {
    pub name: String,
    pub started_at: u64,
    pub parent: Option<u32>,
}

#[cfg(target_os = "macos")]
pub fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    let pid = i32::try_from(pid).ok().filter(|pid| *pid > 0)?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the buffer is writable for the size requested by PROC_PIDTBSDINFO.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: proc_pidinfo initialized the entire BSD info record.
    let info = unsafe { info.assume_init() };
    let name: Vec<u8> = info
        .pbi_comm
        .iter()
        .take_while(|&&byte| byte != 0)
        .map(|&byte| byte as u8)
        .collect();
    Some(ProcessIdentity {
        name: String::from_utf8(name).ok()?,
        started_at: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        parent: Some(info.pbi_ppid),
    })
}

#[cfg(target_os = "linux")]
pub fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, record) = stat.split_once('(')?;
    let (name, fields) = record.rsplit_once(')')?;
    let mut fields = fields.split_ascii_whitespace();
    Some(ProcessIdentity {
        name: name.to_owned(),
        parent: Some(fields.nth(1)?.parse().ok()?),
        started_at: fields.nth(17)?.parse().ok()?,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_identity(_pid: u32) -> Option<ProcessIdentity> {
    None
}

/// Checks a previously captured process identity without treating probe failure as death.
pub fn harness_process_status(
    entry: &atm_storage::contract::HarnessIdentity,
) -> atm_storage::contract::HarnessProcessStatus {
    use atm_storage::contract::HarnessProcessStatus::{Alive, Gone, Unknown};
    let (Some(pid), Some(name), Some(started_at)) =
        (entry.pid, &entry.process_name, entry.process_started_at)
    else {
        return Unknown;
    };
    match process_identity(pid) {
        Some(current) if current.name == *name && current.started_at == started_at => {
            if process_is_alive(pid) {
                Alive
            } else {
                Unknown
            }
        }
        Some(_) => Gone,
        None if process_is_gone(pid) => Gone,
        None => Unknown,
    }
}

#[cfg(unix)]
fn process_is_gone(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: signal zero checks for the process without signalling it.
    let result = unsafe { libc::kill(pid, 0) };
    result != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn process_is_gone(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::process_is_alive;

    #[test]
    fn process_is_alive_reports_current_process() {
        assert!(process_is_alive(std::process::id()));
    }
}
