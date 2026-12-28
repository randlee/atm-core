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
    use crate::hook_types::PhaseId;

    #[test]
    fn hook_error_constructors_format_and_classify() {
        let exit = |cause: HookExitCause| atm_error::render(&atm_error::atm_hook_exit(cause));
        let recovery = "Fix the hook module so it starts and exits with a valid reply, then retry.";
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
            assert_eq!(
                exit(cause),
                format!("HOOK.EXIT: {detail}\n  Recovery: {recovery}")
            );
        }

        let phase = PhaseId::parse("bk").expect("phase");
        let timeout = atm_error::atm_hook_timeout(phase.as_str(), "no reply within 2500 ms");
        assert_eq!(
            atm_error::render(&timeout),
            concat!(
                "HOOK.TIMEOUT: phase bk: no reply within 2500 ms\n  Recovery: ",
                "Make the hook reply within its timeout or raise the timeout within the budget, then retry."
            )
        );
        assert_eq!(
            atm_error::render(&atm_error::atm_hook_malformed("empty atm-action list")),
            "HOOK.MALFORMED: empty atm-action list\n  Recovery: Make the hook reply match the JSON reply contract, then retry."
        );
        assert_eq!(
            atm_error::render(&atm_error::atm_hook_module_invalid(
                "cron.tick is not a task hook"
            )),
            concat!(
                "HOOK.MODULE_INVALID: cron.tick is not a task hook\n  Recovery: ",
                "Register a task hook module path and name the hook from the supported list, then retry."
            )
        );
        assert_eq!(
            atm_error::render(&atm_error::atm_cron_expr_invalid("bad field")),
            concat!(
                "CRON.EXPR_INVALID: bad field\n  Recovery: ",
                "Use a five-field cron expression or an --until time later than now, then retry."
            )
        );

        let refused = atm_error::atm_hook_refused("bd not ready");
        assert_eq!(refused.fields().message, "bd not ready");
        assert_eq!(atm_error::render(&refused), "bd not ready");
        assert!(!atm_error::render(&refused).contains("Recovery:"));

        let validation_codes = [
            atm_error::atm_hook_module_invalid("x"),
            atm_error::atm_cron_expr_invalid("x"),
            atm_error::atm_hook_refused("x"),
        ];
        for error in &validation_codes {
            assert!(
                atm_error::VALIDATION_CLASSES.contains(&error.class()),
                "{}",
                error.code().wire()
            );
        }
        for error in [
            atm_error::atm_hook_exit(HookExitCause::Signal(1)),
            timeout,
            atm_error::atm_hook_malformed("x"),
        ] {
            assert!(
                !atm_error::VALIDATION_CLASSES.contains(&error.class()),
                "{}",
                error.code().wire()
            );
        }
    }
}
