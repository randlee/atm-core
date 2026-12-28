//! Serialize ATM codes as their exact wire strings.
use serde::{Deserialize, Deserializer, Serializer};

/// Serialize a code as its wire string.
pub fn serialize<S: Serializer>(code: &sc_error::Code, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(code.wire())
}
/// Deserialize a known code; unknown codes are rejected.
pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<sc_error::Code, D::Error> {
    let wire = String::deserialize(deserializer)?;
    crate::code_from_wire(&wire)
        .ok_or_else(|| serde::de::Error::custom(format!("unknown ATM error code: {wire}")))
}
/// Optional code values use the same wire representation.
pub mod option {
    use serde::{Deserialize, Deserializer, Serializer};
    /// Serialize an optional code.
    pub fn serialize<S: Serializer>(
        code: &Option<sc_error::Code>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match code {
            Some(code) => serializer.serialize_some(code.wire()),
            None => serializer.serialize_none(),
        }
    }
    /// Deserialize an optional known code.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<sc_error::Code>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|wire| {
                crate::code_from_wire(&wire).ok_or_else(|| {
                    serde::de::Error::custom(format!("unknown ATM error code: {wire}"))
                })
            })
            .transpose()
    }
}
