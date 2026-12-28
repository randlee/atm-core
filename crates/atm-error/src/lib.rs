//! Stable ATM error codes and adapters shared across crate layers.
pub mod code_serde;
mod codes;
mod wire;

pub use codes::*;
pub use wire::{ErrorWire, UnknownAtmErrorCode};

/// Serde adapter for the established ATM error wire object.
pub mod error_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    /// Serialize an error as an ATM wire object.
    pub fn serialize<S: Serializer>(
        error: &sc_error::Error,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        crate::ErrorWire::of(error).serialize(serializer)
    }
    /// Deserialize an ATM wire object, rejecting unknown codes.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<sc_error::Error, D::Error> {
        crate::ErrorWire::deserialize(deserializer)?
            .into_error()
            .map_err(serde::de::Error::custom)
    }
}

/// CLI exit codes by error class; unlisted classes use exit code 1.
pub const ATM_EXIT: &sc_error_cli::ExitTable = &[
    (ARGUMENT, 3),
    (NOT_FOUND, 3),
    (CONFLICT, 3),
    (PERMISSION, 3),
    (CONFIG, 2),
    (RUNTIME, 4),
    (STORE, 5),
    (FILE_REFERENCE, 6),
    (OBSERVABILITY, 7),
    (SERIALIZATION, 8),
    (TIMEOUT, 9),
];
/// HTTP statuses by rejection class; all other classes use the caller's 503 default.
pub const ATM_STATUS: &[(sc_error::Class, u16)] = &[
    (ARGUMENT, 400),
    (NOT_FOUND, 400),
    (CONFLICT, 400),
    (PERMISSION, 400),
];
/// Look up an HTTP status by class, defaulting to 503.
// Remove this fallback and restore sc-error-http when 0.2.3 ships (atm-phase-bx.53).
pub fn status_for(error: &sc_error::Error) -> u16 {
    ATM_STATUS
        .iter()
        .find(|(class, _)| *class == error.class())
        .map_or(503, |(_, status)| *status)
}
/// Classes representing invalid or refused requests.
pub const VALIDATION_CLASSES: &[sc_error::Class] = &[ARGUMENT, NOT_FOUND, CONFLICT, PERMISSION];
/// Codes that retain daemon usage exit status 64.
pub const DAEMON_USAGE_EXIT_CODES: &[sc_error::Code] = &[
    ATM_MESSAGE_VALIDATION_FAILED,
    ATM_TASK_NOT_FOUND,
    ATM_TASK_ALREADY_ACTIVE,
    ATM_TASK_ALREADY_CLOSED,
    ATM_TASK_NOT_COUNTERPARTY,
    ATM_TASK_STALE_COUNTERPARTY,
    ATM_TASK_MOVE_INVALID,
    ATM_TASK_MAX_ACTIVE_REACHED,
    ATM_PEER_WIRE_MODE_INVALID,
    ATM_PEER_WIRE_MODE_SOURCE_FORBIDDEN,
    ATM_PEER_WIRE_PLAINTEXT_AUTHENTICATION_REQUIRED,
    ATM_HOOK_MODULE_INVALID,
    ATM_CRON_EXPR_INVALID,
    ATM_CRON_TRIGGER_DELAY_INVALID,
    ATM_HOOK_REFUSED,
    ATM_CONFIG_PARSE_FAILED,
    ATM_CONFIG_HOME_UNAVAILABLE,
    ATM_DAEMON_SERVING_STATE_REJECTED,
];

/// Resolve a known ATM wire code.
pub fn code_from_wire(wire: &str) -> Option<sc_error::Code> {
    ALL.iter().copied().find(|code| code.wire() == wire)
}
/// Construct an error from a runtime code with its established default recovery.
pub fn from_code_with_defaults(
    code: sc_error::Code,
    message: impl std::fmt::Display,
) -> sc_error::Error {
    let error = sc_error::Error::from_code(code, message);
    let hint = if code == ATM_DAEMON_UNAVAILABLE {
        Some(DEFAULT_ATM_DAEMON_UNAVAILABLE_HINT)
    } else if code == ATM_DAEMON_CONNECTION_SATURATED {
        Some(DEFAULT_ATM_DAEMON_CONNECTION_SATURATED_HINT)
    } else if code == ATM_MESSAGE_VALIDATION_FAILED {
        Some(DEFAULT_ATM_MESSAGE_VALIDATION_FAILED_HINT)
    } else if code == TEMPLATE_CONTENT_NOT_UTF8 {
        Some(DEFAULT_TEMPLATE_CONTENT_NOT_UTF8_HINT)
    } else {
        None
    };
    match hint {
        Some(hint) => error.with_hint(hint),
        None => error,
    }
}
/// Construct a daemon-unavailable error with its default recovery.
pub fn atm_daemon_unavailable_default(detail: impl std::fmt::Display) -> sc_error::Error {
    atm_daemon_unavailable(detail).with_hint(DEFAULT_ATM_DAEMON_UNAVAILABLE_HINT)
}
/// Construct a saturated-daemon error with its default recovery.
pub fn atm_daemon_connection_saturated_default(detail: impl std::fmt::Display) -> sc_error::Error {
    atm_daemon_connection_saturated(detail).with_hint(DEFAULT_ATM_DAEMON_CONNECTION_SATURATED_HINT)
}
/// Construct a validation error with its default recovery.
pub fn atm_message_validation_failed_default(detail: impl std::fmt::Display) -> sc_error::Error {
    atm_message_validation_failed(detail).with_hint(DEFAULT_ATM_MESSAGE_VALIDATION_FAILED_HINT)
}
const POST_SEND_DEFAULT: &str =
    "Repair the configured post-send target and retry if delivery is required.";

/// Construct the original pane-missing message without a recovery line.
pub fn atm_post_send_pane_missing_default() -> sc_error::Error {
    atm_post_send_pane_missing(POST_SEND_DEFAULT)
}
/// Construct the original tmux-send failure message without a recovery line.
pub fn atm_post_send_tmux_send_failed_default() -> sc_error::Error {
    atm_post_send_tmux_send_failed(POST_SEND_DEFAULT)
}
/// Construct the original graft-unavailable message without a recovery line.
pub fn atm_post_send_graft_unavailable_default() -> sc_error::Error {
    atm_post_send_graft_unavailable(POST_SEND_DEFAULT)
}
/// Display an error in ATM's established message and recovery format.
#[derive(Debug, Clone)]
pub struct Rendered(pub sc_error::Error);
impl std::fmt::Display for Rendered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&render(&self.0))
    }
}
impl From<sc_error::Error> for Rendered {
    fn from(error: sc_error::Error) -> Self {
        Self(error)
    }
}
impl From<Rendered> for sc_error::Error {
    fn from(error: Rendered) -> Self {
        error.0
    }
}
/// Render the existing ATM message and recovery-line format.
pub fn render(error: &sc_error::Error) -> String {
    let fields = error.fields();
    let mut message = fields.message.into_owned();
    for hint in fields.hints {
        message.push_str("\n  Recovery: ");
        message.push_str(&hint);
    }
    message
}
/// Classify codes whose delivery may have taken effect.
pub fn is_delivery_uncertain(code: sc_error::Code) -> bool {
    [
        ATM_DAEMON_MAY_HAVE_EXECUTED,
        REMOTE_DELIVERY_UNCONFIRMED,
        ATM_WAIT_TIMEOUT,
    ]
    .contains(&code)
}
/// Preserve the established JSON serialization failure text.
pub fn json_error(source: impl std::fmt::Display) -> sc_error::Error {
    atm_serialization_failed(format!("json error: {source}"))
}
/// Preserve the established TOML parse failure text.
pub fn toml_error(source: impl std::fmt::Display) -> sc_error::Error {
    atm_config_parse_failed(format!("toml error: {source}"))
}
/// Report a template verification failure while retaining its source.
pub fn template_render_verification_failed_with_cause(
    cause: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> sc_error::Error {
    template_render_verification_failed("template verification render failed").with_source(cause)
}
/// Report an include outside its allowed root while retaining its source.
pub fn template_include_unresolved_with_cause(
    cause: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> sc_error::Error {
    template_include_unresolved("template include could not be resolved within its declared root")
        .with_source(cause)
}
/// Report checked JSON requiring template migration, retaining the parser source.
pub fn template_json_escape_migration_required(
    cause: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> sc_error::Error {
    template_render_verification_failed("JSON template rendered invalid output after checked composition. If it manually quotes a placeholder such as `\"{{ value }}\"`, migrate it to `{{ value }}` for sc-compose automatic JSON escaping, or declare `json_escape_mode: legacy` in the template frontmatter.").with_source(cause)
}
/// Attach one recovery hint matched to the observability bootstrap failure.
pub fn observability_bootstrap(detail: impl std::fmt::Display) -> sc_error::Error {
    let detail = detail.to_string();
    let hint = if detail.starts_with("failed to create retained log directory") {
        "Create the retained-log directory or repair its ownership and permissions, then retry."
    } else if detail.starts_with("failed to open retained log file") {
        "Make the retained log path a writable regular file, then retry."
    } else if detail.starts_with("invalid ATM_LOG value") {
        "Set ATM_LOG to trace, debug, info, warn, error, or off, then retry."
    } else {
        "Check the retained-log directory and file permissions, then restart the daemon."
    };
    atm_observability_bootstrap_failed(detail).with_hint(hint)
}
#[cfg(test)]
mod tests;
