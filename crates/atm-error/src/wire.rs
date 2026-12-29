use serde::{Deserialize, Serialize};
use std::fmt;

/// An ATM error code not present in the local registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownAtmErrorCode(pub String);
impl fmt::Display for UnknownAtmErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown ATM error code: {}", self.0)
    }
}
impl std::error::Error for UnknownAtmErrorCode {}

/// The established ATM wire representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorWire {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}
impl ErrorWire {
    /// Project an error to the established representation.
    pub fn of(error: &sc_error::Error) -> Self {
        Self {
            code: error.code().wire().to_owned(),
            message: crate::render(error),
            cause: std::error::Error::source(error).map(ToString::to_string),
        }
    }
    /// Decode the representation, preserving same-version recovery lines.
    pub fn into_error(self) -> Result<sc_error::Error, UnknownAtmErrorCode> {
        const RECOVERY: &str = "\n  Recovery: ";
        let code = crate::code_from_wire(&self.code).ok_or(UnknownAtmErrorCode(self.code))?;
        let mut parts = self.message.split(RECOVERY);
        let detail = parts.next().unwrap_or_default();
        let mut error = sc_error::Error::from_code(code, detail);
        let row_hint = error.fields().hints.into_iter().next();
        let mut hints: Vec<_> = parts.collect();
        if hints.last().copied() == row_hint.as_deref() && row_hint.is_some() {
            hints.pop();
        }
        for hint in hints {
            error = error.with_hint(hint);
        }
        if let Some(cause) = self.cause {
            error = error.with_source(cause);
        }
        Ok(error)
    }
}
