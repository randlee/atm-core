/// Runtime-owned process inspection, injectable for deterministic tests.
pub trait ProcessProbe: sealed::Sealed + Send + Sync {
    fn pid_presence(&self, pid: u32) -> atm_storage::contract::HarnessProcessStatus;
    fn process_identity(&self, pid: u32) -> Option<ProcessIdentity>;
    fn is_cli_harness(&self, _pid: u32) -> bool {
        false
    }
    fn harness_process_status(
        &self,
        identity: &atm_storage::contract::HarnessIdentity,
    ) -> atm_storage::contract::HarnessProcessStatus;
}

pub(crate) mod sealed {
    pub trait Sealed {}
}

/// The host operating system process adapter.
pub struct OsProcessProbe;
impl sealed::Sealed for OsProcessProbe {}
impl ProcessProbe for OsProcessProbe {
    fn pid_presence(&self, pid: u32) -> atm_storage::contract::HarnessProcessStatus {
        process_presence(pid)
    }
    fn process_identity(&self, pid: u32) -> Option<ProcessIdentity> {
        process_identity(pid)
    }
    /// Recognizes a standalone executable outside an application bundle.
    fn is_cli_harness(&self, pid: u32) -> bool {
        executable_path(pid).is_some_and(|path| {
            path.is_absolute()
                && !path
                    .components()
                    .any(|part| part.as_os_str().to_string_lossy().ends_with(".app"))
        })
    }
    fn harness_process_status(
        &self,
        identity: &atm_storage::contract::HarnessIdentity,
    ) -> atm_storage::contract::HarnessProcessStatus {
        harness_process_status(identity)
    }
}

#[cfg(unix)]
pub fn process_is_alive(pid: u32) -> bool {
    process_presence(pid) == atm_storage::contract::HarnessProcessStatus::Alive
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
#[derive(Clone, Debug)]
pub struct ProcessIdentity {
    pub name: String,
    pub started_at: u64,
    pub parent: Option<u32>,
}

#[cfg(target_os = "macos")]
fn process_identity(pid: u32) -> Option<ProcessIdentity> {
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
fn process_identity(pid: u32) -> Option<ProcessIdentity> {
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
fn process_identity(_pid: u32) -> Option<ProcessIdentity> {
    None
}

#[cfg(target_os = "macos")]
fn executable_path(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: The buffer is valid for the supplied length.
    let read = unsafe {
        libc::proc_pidpath(
            i32::try_from(pid).ok()?,
            path.as_mut_ptr().cast(),
            path.len() as u32,
        )
    };
    let end = path.iter().position(|byte| *byte == 0)?;
    (read > 0).then(|| std::ffi::OsStr::from_bytes(&path[..end]).into())
}

#[cfg(target_os = "linux")]
fn executable_path(pid: u32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn executable_path(_: u32) -> Option<std::path::PathBuf> {
    None
}

/// Finds the first integrated harness in the current or explicit parent chain.
pub fn harness_pid(
    from: Option<u32>,
    expected: Option<atm_storage::contract::RosterHarness>,
) -> Option<u32> {
    let start = from.or_else(|| OsProcessProbe.process_identity(std::process::id())?.parent)?;
    find_harness_pid(start, expected, |pid| OsProcessProbe.process_identity(pid))
}

fn find_harness_pid(
    mut pid: u32,
    expected: Option<atm_storage::contract::RosterHarness>,
    lookup: impl Fn(u32) -> Option<ProcessIdentity>,
) -> Option<u32> {
    use atm_storage::contract::RosterHarness::{ClaudeCode, CodexCli};
    for _ in 0..12 {
        if pid <= 1 {
            break;
        }
        let process = lookup(pid)?;
        let harness = match process.name.as_str() {
            "claude" | "claude.exe" => Some(ClaudeCode),
            "codex" | "codex.exe" => Some(CodexCli),
            _ => None,
        };
        if harness.is_some() && expected.is_none_or(|expected| Some(expected) == harness) {
            return Some(pid);
        }
        pid = process.parent?;
    }
    None
}

/// Checks a previously captured process identity without treating probe failure as death.
fn harness_process_status(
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
        None if process_presence(pid) == Gone => Gone,
        None => Unknown,
    }
}

#[cfg(unix)]
fn process_presence(pid: u32) -> atm_storage::contract::HarnessProcessStatus {
    use atm_storage::contract::HarnessProcessStatus::{Alive, Gone, Unknown};
    let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return Unknown;
    };
    // SAFETY: signal zero checks for the process without signalling it.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return Alive;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EPERM) => Alive,
        Some(libc::ESRCH) => Gone,
        _ => Unknown,
    }
}

#[cfg(not(unix))]
fn process_presence(_pid: u32) -> atm_storage::contract::HarnessProcessStatus {
    atm_storage::contract::HarnessProcessStatus::Unknown
}

#[cfg(test)]
mod tests {
    use super::process_is_alive;

    #[test]
    fn process_is_alive_reports_current_process() {
        assert!(process_is_alive(std::process::id()));
    }
}

#[cfg(test)]
#[test]
fn harness_ancestry_handles_hooks_tool_shells_and_terminals() {
    use atm_storage::contract::RosterHarness::{ClaudeCode, CodexCli};
    let table = |pid| {
        let (name, parent) = match pid {
            12 => ("claude.exe", 1),
            21 => ("python3", 12),
            22 => ("sh", 21),
            23 => ("zsh", 12),
            24 => ("bash", 1),
            25 => ("codex", 21),
            _ => return None,
        };
        Some(ProcessIdentity {
            name: name.into(),
            parent: Some(parent),
            started_at: 1,
        })
    };
    assert_eq!(find_harness_pid(22, None, table), Some(12));
    assert_eq!(find_harness_pid(23, None, table), Some(12));
    assert_eq!(find_harness_pid(24, None, table), None);
    assert_eq!(find_harness_pid(25, Some(CodexCli), table), Some(25));
    assert_eq!(find_harness_pid(25, Some(ClaudeCode), table), Some(12));
}
