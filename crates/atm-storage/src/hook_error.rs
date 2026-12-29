//! Typed hook-exit causes rendered by the shared ATM error registry.

use std::path::PathBuf;

/// Why a hook process produced no usable reply.
///
/// Kept beside the shared error constructors by the bk-1 contract, even though
/// the runner produces these causes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookExitCause {
    /// The hook exited non-zero; `stderr_tail` is the last bytes of its stderr.
    Exit { code: i32, stderr_tail: String },
    /// The hook was terminated by a signal.
    Signal(i32),
    /// The hook could not be started at `path`.
    Spawn { path: PathBuf, cause: String },
    /// The runner could not read the hook's `stdout` or `stderr` pipe.
    Read { stream: String, cause: String },
    /// The hook runner panicked; `payload` is the panic message.
    Panic(String),
    /// A required interpreter or environment entry is missing.
    Missing(String),
}

impl std::fmt::Display for HookExitCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exit { code, stderr_tail } => write!(f, "exit {code}: {stderr_tail}"),
            Self::Signal(signal) => write!(f, "terminated by signal {signal}"),
            Self::Spawn { path, cause } => write!(f, "cannot run {}: {cause}", path.display()),
            Self::Read { stream, cause } => write!(f, "cannot read {stream}: {cause}"),
            Self::Panic(payload) => write!(f, "hook runner panicked: {payload}"),
            Self::Missing(what) => f.write_str(what),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::HookExitCause;

    #[test]
    fn hook_exit_causes_display_their_details() {
        for (cause, detail) in [
            (
                HookExitCause::Exit {
                    code: 2,
                    stderr_tail: "boom".into(),
                },
                "exit 2: boom",
            ),
            (HookExitCause::Signal(9), "terminated by signal 9"),
            (
                HookExitCause::Spawn {
                    path: PathBuf::from("/h.py"),
                    cause: "denied".into(),
                },
                "cannot run /h.py: denied",
            ),
            (
                HookExitCause::Read {
                    stream: "stderr".into(),
                    cause: "connection reset".into(),
                },
                "cannot read stderr: connection reset",
            ),
            (
                HookExitCause::Panic("oops".into()),
                "hook runner panicked: oops",
            ),
            (
                HookExitCause::Missing("python3 not found on PATH".into()),
                "python3 not found on PATH",
            ),
        ] {
            assert_eq!(cause.to_string(), detail);
        }
    }
}
