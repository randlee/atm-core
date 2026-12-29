//! Runtime metadata for authenticated local HTTP ingress.
//!
//! This record is intentionally transport metadata only: it publishes no
//! storage handle, routing decision, or application state.

use std::fs;
use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::types::IsoTimestamp;
use sc_error::Error;

pub const LOCAL_HTTP_RECORD_FILENAME: &str = "local-http.json";
pub const LOCAL_CAPABILITY_HEADER: &str = "X-ATM-Local-Capability";
pub use atm_storage::{LOCAL_CAPABILITY_BYTES, LocalCapability};

/// Owner-readable local endpoint publication next to the singleton lock.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalHttpEndpointRecord {
    pub schema_version: u8,
    pub daemon_instance_id: Ulid,
    pub ipv4_loopback: Option<SocketAddr>,
    pub ipv6_loopback: Option<SocketAddr>,
    pub capability_base64url: String,
    pub issued_at: IsoTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<IsoTimestamp>,
}

impl LocalHttpEndpointRecord {
    pub fn active(
        daemon_instance_id: Ulid,
        ipv4_loopback: Option<SocketAddr>,
        ipv6_loopback: Option<SocketAddr>,
        capability: &LocalCapability,
    ) -> Self {
        Self {
            schema_version: 1,
            daemon_instance_id,
            ipv4_loopback,
            ipv6_loopback,
            capability_base64url: capability.to_base64url(),
            issued_at: IsoTimestamp::now(),
            revoked_at: None,
        }
    }

    pub fn capability(&self) -> Result<LocalCapability, Error> {
        if self.schema_version != 1 {
            return Err(atm_error::atm_local_http_endpoint_schema_unsupported(
                format!(
                    "unsupported local HTTP endpoint record schema version {}",
                    self.schema_version
                ),
            ));
        }
        if self.revoked_at.is_some() {
            return Err(atm_error::atm_local_http_capability_revoked());
        }
        Self::validate_loopback(self.ipv4_loopback)?;
        Self::validate_loopback(self.ipv6_loopback)?;
        if self.ipv4_loopback.is_none() && self.ipv6_loopback.is_none() {
            return Err(atm_error::atm_local_http_endpoint_missing(
                "local HTTP endpoint record has no loopback endpoint",
            ));
        }
        LocalCapability::parse_base64url(&self.capability_base64url)
    }

    /// Marks a published endpoint unavailable before its runtime file is removed.
    pub fn revoke(&mut self) {
        self.revoked_at = Some(IsoTimestamp::now());
    }

    fn validate_loopback(endpoint: Option<SocketAddr>) -> Result<(), Error> {
        if let Some(endpoint) = endpoint
            && !endpoint.ip().is_loopback()
        {
            return Err(atm_error::atm_local_http_endpoint_non_loopback(
                "local HTTP endpoint record contains a non-loopback address",
            ));
        }
        Ok(())
    }
}

/// Reads the instance identifier committed by the current singleton owner.
///
/// The owner record is deliberately checked by a local TCP client before it
/// trusts `local-http.json`: a stale runtime record must not connect a client
/// to a successor daemon instance with a different capability.
pub fn owner_instance_id_for_local_http_record(record_path: &Path) -> Result<Ulid, Error> {
    let runtime_dir = record_path.parent().ok_or_else(|| {
        atm_error::atm_local_http_runtime_directory_missing(
            "local HTTP endpoint record has no runtime directory",
        )
    })?;
    let lock_path = runtime_dir.join(crate::home::HOST_RUNTIME_OWNER_LOCK_FILE);
    let record = read_owner_record(&lock_path)?;
    let mut fields = record.trim().splitn(3, ':');
    let _pid = fields.next();
    let _token = fields.next();
    let instance = fields.next().ok_or_else(|| {
        atm_error::atm_daemon_unavailable_default("daemon owner record has no instance identifier")
    })?;
    instance.parse::<Ulid>().map_err(|source| {
        atm_error::atm_daemon_unavailable_default(
            "daemon owner record has an invalid instance identifier",
        )
        .with_source(source)
    })
}

fn read_owner_record(lock_path: &Path) -> Result<String, Error> {
    match fs::read_to_string(lock_path) {
        Ok(record) if !record.trim().is_empty() => Ok(record),
        Ok(_) => Err(atm_error::atm_daemon_unavailable_default(
            "daemon owner record is empty while local HTTP metadata is present",
        )),
        Err(source) if should_read_owner_shadow(&source) => read_owner_shadow_record(lock_path),
        Err(source) => Err(atm_error::atm_daemon_unavailable_default(
            "failed to read daemon owner record for local HTTP metadata",
        )
        .with_source((source).to_string())),
    }
}

#[cfg(windows)]
fn should_read_owner_shadow(_source: &std::io::Error) -> bool {
    true
}

#[cfg(not(windows))]
fn should_read_owner_shadow(source: &std::io::Error) -> bool {
    source.kind() == std::io::ErrorKind::NotFound
}

#[cfg(windows)]
fn read_owner_shadow_record(lock_path: &Path) -> Result<String, Error> {
    let shadow_path = lock_path.with_file_name(format!(
        "{}.meta",
        lock_path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("owner.lock")
    ));
    fs::read_to_string(&shadow_path).map_err(|source| {
        atm_error::atm_daemon_unavailable_default(
            "daemon owner record is unavailable while local HTTP metadata is present",
        )
        .with_source((source).to_string())
    })
}

#[cfg(not(windows))]
fn read_owner_shadow_record(_lock_path: &Path) -> Result<String, Error> {
    Err(atm_error::atm_daemon_unavailable_default(
        "daemon owner record is unavailable while local HTTP metadata is present",
    ))
}

#[cfg(test)]
mod tests {
    use super::{LocalCapability, LocalHttpEndpointRecord};

    use std::net::SocketAddr;
    use ulid::Ulid;

    #[test]
    fn capability_is_base64url_and_exactly_32_bytes() {
        let capability = LocalCapability::generate().expect("capability");
        let encoded = capability.to_base64url();
        assert!(!encoded.contains('='));
        assert!(capability.matches_header(&encoded));
        assert!(!capability.matches_header("invalid"));
        assert_eq!(
            LocalCapability::parse_base64url(&encoded)
                .expect("decode")
                .to_base64url(),
            encoded
        );
        assert_eq!(encoded.len(), 43, "32 bytes in unpadded base64url");
    }

    #[test]
    fn record_rejects_non_loopback_endpoint() {
        let capability = LocalCapability::generate().expect("capability");
        let record = LocalHttpEndpointRecord::active(
            Ulid::generate(),
            Some("192.168.1.4:43101".parse::<SocketAddr>().expect("address")),
            None,
            &capability,
        );
        assert_eq!(
            record.capability().expect_err("reject non-loopback").code(),
            atm_error::ATM_LOCAL_HTTP_ENDPOINT_NON_LOOPBACK
        );
    }

    #[test]
    fn revoked_record_rejects_its_capability() {
        let capability = LocalCapability::generate().expect("capability");
        let mut record = LocalHttpEndpointRecord::active(
            Ulid::generate(),
            Some("127.0.0.1:43101".parse::<SocketAddr>().expect("address")),
            None,
            &capability,
        );

        record.revoke();

        assert_eq!(
            record
                .capability()
                .expect_err("reject revoked record")
                .code(),
            atm_error::ATM_LOCAL_HTTP_CAPABILITY_REVOKED
        );
    }

    #[test]
    fn local_http_metadata_failures_have_specific_error_codes() {
        assert_eq!(
            LocalCapability::parse_base64url("not-base64url!")
                .expect_err("reject malformed capability")
                .code(),
            atm_error::ATM_LOCAL_HTTP_CAPABILITY_INVALID
        );

        let capability = LocalCapability::generate().expect("capability");
        let mut record = LocalHttpEndpointRecord::active(Ulid::generate(), None, None, &capability);
        record.schema_version = 2;
        assert_eq!(
            record.capability().expect_err("reject schema").code(),
            atm_error::ATM_LOCAL_HTTP_ENDPOINT_SCHEMA_UNSUPPORTED
        );

        let record = LocalHttpEndpointRecord::active(Ulid::generate(), None, None, &capability);
        assert_eq!(
            record.capability().expect_err("require endpoint").code(),
            atm_error::ATM_LOCAL_HTTP_ENDPOINT_MISSING
        );

        assert_eq!(
            super::owner_instance_id_for_local_http_record(std::path::Path::new(""))
                .expect_err("require record runtime directory")
                .code(),
            atm_error::ATM_LOCAL_HTTP_RUNTIME_DIRECTORY_MISSING
        );
    }

    #[test]
    fn owner_record_read_preserves_io_cause() {
        let tempdir = tempfile::tempdir().expect("tempdir");
        let error =
            super::read_owner_record(tempdir.path()).expect_err("directory is not a lock file");
        assert!(error.is(atm_error::ATM_DAEMON_UNAVAILABLE));
        assert!(atm_error::ErrorWire::of(&error).cause.is_some());
    }

    #[test]
    fn owner_instance_id_is_read_from_the_runtime_owner_record() {
        let tempdir = tempfile::tempdir().expect("tempdir");
        let instance_id = Ulid::generate();
        std::fs::write(
            tempdir.path().join("owner.lock"),
            format!("123:owner-token:{instance_id}\n"),
        )
        .expect("write owner record");

        let found =
            super::owner_instance_id_for_local_http_record(&tempdir.path().join("local-http.json"))
                .expect("parse owner instance");

        assert_eq!(found, instance_id);
    }
}
