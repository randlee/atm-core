//! Capability-authenticated loopback TCP transport adapter.
//!
//! This module owns only loopback listener admission and endpoint-record
//! lifecycle. It deliberately does not decode ATM request bodies or invoke
//! storage/hooks: after capability authentication it delegates every request
//! to the canonical AL.2 Axum router.

use sc_error::Error;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use atm_core::local_http::{LOCAL_CAPABILITY_HEADER, LocalCapability, LocalHttpEndpointRecord};
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::Request;
use axum::middleware::{self, Next};
use axum::response::Response;
use ulid::Ulid;

/// Loopback listener metadata owned by the TCP adapter.
///
/// The listener publishes only its actual loopback address and a fresh local
/// capability to `endpoint_record_path`. The daemon singleton owner is
/// composed elsewhere; its instance identifier is carried here solely to bind
/// that owner record to this endpoint publication.
#[derive(Debug, Clone)]
pub struct LoopbackTcpConfig {
    pub(crate) bind_address: SocketAddr,
    pub(crate) endpoint_record_path: PathBuf,
    pub(crate) daemon_instance_id: Ulid,
}

impl LoopbackTcpConfig {
    #[must_use]
    pub fn new(
        bind_address: SocketAddr,
        endpoint_record_path: PathBuf,
        daemon_instance_id: Ulid,
    ) -> Self {
        Self {
            bind_address,
            endpoint_record_path,
            daemon_instance_id,
        }
    }
}

pub(crate) fn validate_loopback_config(config: &LoopbackTcpConfig) -> Result<(), Error> {
    if !config.bind_address.ip().is_loopback() {
        return Err(preflight(
            "loopback_tcp.bind_address",
            "must be a loopback address",
        ));
    }
    if config.endpoint_record_path.as_os_str().is_empty() {
        return Err(preflight(
            "loopback_tcp.endpoint_record_path",
            "must not be empty",
        ));
    }
    Ok(())
}

fn preflight(field: &str, requirement: &str) -> Error {
    atm_error::atm_config_parse_failed(format!("invalid runtime configuration field `{field}`"))
        .with_source(requirement)
}

/// Adds only loopback peer and capability authentication to the canonical
/// router. The body, caller, and destination remain untouched; after this
/// middleware succeeds the existing local connector converts provenance to
/// `AuthenticatedIngress::Local` inside the one canonical handler.
pub(crate) fn authenticated_loopback_router(
    router: axum::Router,
    capability: LocalCapability,
) -> axum::Router {
    router.layer(middleware::from_fn_with_state(
        capability,
        authenticate_loopback_request,
    ))
}

async fn authenticate_loopback_request(
    State(capability): State<LocalCapability>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    if !peer.ip().is_loopback() {
        return crate::message_handler::error_response(
            atm_error::atm_local_http_endpoint_non_loopback(
                "local HTTP request did not originate from a loopback peer",
            ),
        );
    }

    let header_count = request
        .headers()
        .get_all(LOCAL_CAPABILITY_HEADER)
        .iter()
        .count();
    let presented = request.headers_mut().remove(LOCAL_CAPABILITY_HEADER);
    let is_valid = header_count == 1
        && presented
            .and_then(|value| value.to_str().ok().map(str::to_owned))
            .is_some_and(|value| capability.matches_header(&value));
    if !is_valid {
        return crate::message_handler::error_response(
            atm_error::atm_local_http_capability_invalid(
                "local HTTP request must present the active loopback capability",
            ),
        );
    }

    next.run(request).await
}

/// Owns precisely the endpoint-record generation published by this runtime.
/// Cleanup cannot remove a record written by a successor daemon instance.
#[derive(Debug)]
pub(crate) struct LoopbackEndpointRecordGuard {
    path: PathBuf,
    expected: LocalHttpEndpointRecord,
}

/// Removes the record only after the owned Axum task has stopped.
///
/// Endpoint-record I/O is synchronous filesystem work, so lifecycle code must
/// await it through Tokio's blocking pool rather than performing it in `Drop`
/// on a runtime worker.
pub(crate) async fn cleanup_loopback_endpoint_record(
    record: LoopbackEndpointRecordGuard,
) -> Result<(), Error> {
    tokio::task::spawn_blocking(move || record.cleanup_blocking())
        .await
        .map_err(|source| {
            atm_error::atm_daemon_unavailable_default(
                "replacement loopback endpoint cleanup task ended unexpectedly",
            )
            .with_source(source)
        })?
}

impl LoopbackEndpointRecordGuard {
    fn cleanup_blocking(self) -> Result<(), Error> {
        let contents = match std::fs::read(&self.path) {
            Ok(contents) => contents,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(source) => {
                return Err(atm_error::atm_daemon_unavailable_default(
                    "failed to read local HTTP endpoint record during cleanup",
                )
                .with_source(source));
            }
        };
        let Ok(current) = serde_json::from_slice::<LocalHttpEndpointRecord>(&contents) else {
            return Ok(());
        };
        if current == self.expected {
            std::fs::remove_file(&self.path).map_err(|source| {
                atm_error::atm_daemon_unavailable_default(
                    "failed to remove local HTTP endpoint record",
                )
                .with_source(source)
            })?;
        }
        Ok(())
    }
}

pub(crate) fn publish_loopback_endpoint_record(
    config: &LoopbackTcpConfig,
    endpoint: SocketAddr,
    capability: &LocalCapability,
) -> Result<LoopbackEndpointRecordGuard, Error> {
    let parent = prepare_endpoint_record_parent(config, endpoint)?;
    let record = active_endpoint_record(config.daemon_instance_id, endpoint, capability);
    let bytes = serialize_endpoint_record(&record)?;
    publish_private_endpoint_record(&config.endpoint_record_path, parent, &bytes)?;
    Ok(LoopbackEndpointRecordGuard {
        path: config.endpoint_record_path.clone(),
        expected: record,
    })
}

fn prepare_endpoint_record_parent(
    config: &LoopbackTcpConfig,
    endpoint: SocketAddr,
) -> Result<&Path, Error> {
    if !endpoint.ip().is_loopback() {
        return Err(atm_error::atm_local_http_endpoint_non_loopback(
            "local HTTP listener must bind only a loopback address",
        ));
    }
    let parent = config
        .endpoint_record_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| {
            atm_error::atm_local_http_runtime_directory_missing(
                "local HTTP endpoint record must have a runtime-directory parent",
            )
        })?;
    std::fs::create_dir_all(parent).map_err(|source| {
        atm_error::atm_daemon_unavailable_default(
            "failed to create local HTTP endpoint record directory",
        )
        .with_source(source)
    })?;
    validate_record_parent(parent)?;
    Ok(parent)
}

fn serialize_endpoint_record(record: &LocalHttpEndpointRecord) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(record).map_err(|source| {
        atm_error::from_code_with_defaults(
            atm_error::ATM_SERIALIZATION_FAILED,
            "failed to serialize local HTTP endpoint record",
        )
        .with_source(source)
    })
}

fn publish_private_endpoint_record(
    destination: &Path,
    parent: &Path,
    bytes: &[u8],
) -> Result<(), Error> {
    use std::fs;

    let (staging_path, file) =
        crate::private_staging::allocate(parent, "loopback", create_private_record_file).map_err(
            |source| {
                atm_error::atm_daemon_unavailable_default(
                    "failed to create private local HTTP endpoint record",
                )
                .with_source(source)
            },
        )?;
    if let Err(error) = write_and_publish_endpoint_record(file, &staging_path, destination, bytes) {
        let _ = fs::remove_file(&staging_path);
        return Err(error);
    }
    Ok(())
}

fn write_and_publish_endpoint_record(
    mut file: std::fs::File,
    staging_path: &Path,
    destination: &Path,
    bytes: &[u8],
) -> Result<(), Error> {
    use std::io::Write;

    file.write_all(bytes).map_err(|source| {
        atm_error::atm_daemon_unavailable_default("failed to write local HTTP endpoint record")
            .with_source(source)
    })?;
    file.sync_all().map_err(|source| {
        atm_error::atm_daemon_unavailable_default("failed to sync local HTTP endpoint record")
            .with_source(source)
    })?;
    restrict_record_to_owner(staging_path)?;
    std::fs::rename(staging_path, destination).map_err(|source| {
        atm_error::atm_daemon_unavailable_default("failed to publish local HTTP endpoint record")
            .with_source(source)
    })
}

fn active_endpoint_record(
    daemon_instance_id: Ulid,
    endpoint: SocketAddr,
    capability: &LocalCapability,
) -> LocalHttpEndpointRecord {
    let (ipv4_loopback, ipv6_loopback) = if endpoint.is_ipv4() {
        (Some(endpoint), None)
    } else {
        (None, Some(endpoint))
    };
    LocalHttpEndpointRecord::active(daemon_instance_id, ipv4_loopback, ipv6_loopback, capability)
}

#[cfg(unix)]
fn create_private_record_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_private_record_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(unix)]
fn validate_record_parent(parent: &Path) -> Result<(), Error> {
    let metadata = std::fs::metadata(parent).map_err(|source| {
        atm_error::atm_daemon_unavailable_default(
            "failed to inspect local HTTP endpoint record directory",
        )
        .with_source(source)
    })?;
    if crate::unix_socket::parent_is_writable_by_others(&metadata) {
        return Err(atm_error::atm_config_parse_failed(
            "local HTTP endpoint record directory must not be writable by others",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_record_parent(_parent: &Path) -> Result<(), Error> {
    Ok(())
}

#[cfg(unix)]
fn restrict_record_to_owner(path: &Path) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|source| {
        atm_error::atm_daemon_unavailable_default(
            "failed to restrict local HTTP endpoint record to owner",
        )
        .with_source(source)
    })
}

#[cfg(not(unix))]
#[cfg(not(windows))]
fn restrict_record_to_owner(_path: &Path) -> Result<(), Error> {
    Ok(())
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Windows owner-only ACL FFI is confined to loopback endpoint-record publication"
)]
fn restrict_record_to_owner(path: &Path) -> Result<(), Error> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        SetFileSecurityW,
    };

    let path = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let descriptor_text = "D:P(A;;FA;;;OW)\0".encode_utf16().collect::<Vec<_>>();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let mut descriptor_size = 0_u32;
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor_text.as_ptr(),
            1,
            &mut descriptor,
            &mut descriptor_size,
        )
    };
    if converted == 0 {
        return Err(atm_error::atm_daemon_unavailable_default(
            "failed to create Windows owner-only local HTTP endpoint record ACL",
        ));
    }
    let applied = unsafe {
        SetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
    };
    unsafe { LocalFree(descriptor) };
    if applied == 0 {
        return Err(atm_error::atm_daemon_unavailable_default(
            "failed to restrict local HTTP endpoint record to its Windows owner",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

    use atm_core::local_http::LocalCapability;
    use ulid::Ulid;

    use super::active_endpoint_record;

    #[test]
    fn endpoint_record_preserves_its_loopback_address_family() {
        let capability = LocalCapability::generate().expect("capability");
        let daemon_instance_id = Ulid::generate();
        let ipv4 = active_endpoint_record(
            daemon_instance_id,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 43101)),
            &capability,
        );
        assert!(ipv4.ipv4_loopback.is_some());
        assert!(ipv4.ipv6_loopback.is_none());

        let ipv6 = active_endpoint_record(
            daemon_instance_id,
            SocketAddr::from((Ipv6Addr::LOCALHOST, 43101)),
            &capability,
        );
        assert!(ipv6.ipv4_loopback.is_none());
        assert!(ipv6.ipv6_loopback.is_some());
    }
}
