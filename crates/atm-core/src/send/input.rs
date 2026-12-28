use std::io::Read;

use crate::config::types::DEFAULT_MAX_MESSAGE_BYTES;
use sc_error::Error;

/// Default bounded message payload policy when no workspace config is present.
pub const DEFAULT_MESSAGE_MAX_BYTES: usize = DEFAULT_MAX_MESSAGE_BYTES as usize;

/// Validate a caller-selected payload policy before it crosses a process or
/// host boundary.
///
/// The daemon treats [`crate::send::WriteRequest::max_message_bytes`] as
/// untrusted wire data: a client may lower the configured limit, but cannot
/// use the field to widen the server's fixed admission budget.
pub fn validate_message_size_limit(max_message_bytes: usize) -> Result<(), Error> {
    if max_message_bytes == 0 || max_message_bytes > DEFAULT_MESSAGE_MAX_BYTES {
        return Err(atm_error::atm_message_validation_failed_default(format!(
            "message byte limit must be between 1 and {DEFAULT_MESSAGE_MAX_BYTES} bytes"
        )));
    }

    Ok(())
}

/// Serde default for additive write requests from older clients.
#[must_use]
pub const fn default_message_max_bytes() -> usize {
    DEFAULT_MESSAGE_MAX_BYTES
}

/// Materialize stdin under the caller-selected bounded message policy.
pub fn read_message_from_stdin_with_limit(max_message_bytes: usize) -> Result<String, Error> {
    read_message_from_reader_with_limit(std::io::stdin(), max_message_bytes)
}

/// Validate one inline or stdin message under the shared configured limit.
pub fn validate_message_text_with_limit(
    message: impl Into<String>,
    max_message_bytes: usize,
) -> Result<String, Error> {
    validate_message_size_limit(max_message_bytes)?;
    let message = message.into();
    if message.trim().is_empty() {
        return Err(atm_error::atm_message_validation_failed_default(
            "message text cannot be empty",
        ));
    }
    if message.len() > max_message_bytes {
        return Err(atm_error::atm_message_validation_failed_default(format!(
            "message text exceeds the {}-byte limit",
            max_message_bytes
        )));
    }

    Ok(message)
}

fn read_message_from_reader_with_limit(
    reader: impl Read,
    max_message_bytes: usize,
) -> Result<String, Error> {
    validate_message_size_limit(max_message_bytes)?;
    let mut bytes = Vec::new();
    reader
        .take((max_message_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            atm_error::from_code_with_defaults(
                atm_error::ATM_MAILBOX_READ_FAILED,
                format!("failed to read stdin: {error}"),
            )
        })?;

    if bytes.len() > max_message_bytes {
        return Err(atm_error::atm_message_validation_failed_default(format!(
            "stdin message exceeds the {}-byte limit",
            max_message_bytes
        )));
    }

    let buffer = String::from_utf8(bytes).map_err(|error| {
        atm_error::from_code_with_defaults(
            atm_error::ATM_MAILBOX_READ_FAILED,
            format!("failed to read stdin as UTF-8 text: {error}"),
        )
    })?;
    validate_message_text_with_limit(buffer, max_message_bytes)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor, Read};

    use super::{
        DEFAULT_MESSAGE_MAX_BYTES, read_message_from_reader_with_limit, validate_message_size_limit,
    };

    struct Unreadable;

    impl Read for Unreadable {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("stdin device failed"))
        }
    }

    #[test]
    fn read_message_from_reader_accepts_small_utf8_input() {
        let message = read_message_from_reader_with_limit(
            Cursor::new("hello from stdin"),
            DEFAULT_MESSAGE_MAX_BYTES,
        )
        .expect("stdin message");

        assert_eq!(message, "hello from stdin");
    }

    #[test]
    fn read_message_from_reader_rejects_oversized_input() {
        let oversized = "a".repeat(DEFAULT_MESSAGE_MAX_BYTES + 1);

        let error =
            read_message_from_reader_with_limit(Cursor::new(oversized), DEFAULT_MESSAGE_MAX_BYTES)
                .expect_err("oversized stdin");

        assert!(error.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
        assert!(error.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
        assert!(atm_error::render(&error).contains("stdin message exceeds"));
        assert!(atm_error::render(&error).contains("Recovery:"));
    }

    #[test]
    fn validate_message_text_rejects_oversized_inline_input() {
        let oversized = "a".repeat(DEFAULT_MESSAGE_MAX_BYTES + 1);

        let error = super::validate_message_text_with_limit(oversized, DEFAULT_MESSAGE_MAX_BYTES)
            .expect_err("oversized inline message");

        assert!(atm_error::render(&error).contains("message text exceeds"));
    }

    #[test]
    fn read_message_from_reader_rejects_empty_and_whitespace_input() {
        for input in ["", " \n\t "] {
            let error =
                read_message_from_reader_with_limit(Cursor::new(input), DEFAULT_MESSAGE_MAX_BYTES)
                    .expect_err("empty stdin");
            assert!(error.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
            assert!(atm_error::render(&error).contains("cannot be empty"));
        }
    }

    #[test]
    fn read_message_from_reader_rejects_non_utf8_input() {
        let error =
            read_message_from_reader_with_limit(Cursor::new(vec![0xff]), DEFAULT_MESSAGE_MAX_BYTES)
                .expect_err("non UTF-8 stdin");

        assert!(error.is(atm_error::ATM_MAILBOX_READ_FAILED));
        assert!(atm_error::render(&error).contains("UTF-8"));
    }

    #[test]
    fn read_message_from_reader_reports_unreadable_input() {
        let error = read_message_from_reader_with_limit(Unreadable, DEFAULT_MESSAGE_MAX_BYTES)
            .expect_err("unreadable stdin");

        assert!(error.is(atm_error::ATM_MAILBOX_READ_FAILED));
        assert!(atm_error::render(&error).contains("failed to read stdin"));
    }

    #[test]
    fn caller_cannot_widen_or_disable_the_message_size_policy() {
        for limit in [0, DEFAULT_MESSAGE_MAX_BYTES + 1] {
            let error = validate_message_size_limit(limit).expect_err("invalid message policy");

            assert!(error.is(atm_error::ATM_MESSAGE_VALIDATION_FAILED));
            assert!(atm_error::render(&error).contains("message byte limit"));
        }
    }
}
