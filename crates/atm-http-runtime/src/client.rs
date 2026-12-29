//! Connector-neutral client-side HTTP translation.
//!
//! This module owns no socket, DNS, TLS, or listener setup.  Physical
//! connectors are deliberately introduced by AL.5--AL.7.  It owns the one
//! route-body encoder and result decoder used after a connector is selected.

use sc_error::Error;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use async_trait::async_trait;
use atm_core::api::{
    ApiRequest, ApiResponse, DaemonApiClient, HttpRequest, RequestDeadline, decode_http_response,
    encode_http_request,
};
use atm_core::boundary;

use atm_core::local_http::{LOCAL_CAPABILITY_HEADER, LocalCapability, LocalHttpEndpointRecord};
use atm_core::protocol::{RequestEnvelope, RequestId, next_request_id};
use atm_core::schema::AtmMessageId;
use atm_core::send::SendRequest;
use atm_core::types::{HostName, IsoTimestamp};
use axum::body::Body;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::client::conn::http1;

use reqwest::header::{HeaderName, HeaderValue};
use ulid::Ulid;

use crate::PeerConnectionPool;

#[path = "client_tail.rs"]
mod client_tail;
// Architecture ownership markers: `client_tail` contains the single
// `DaemonApiClient for HttpRuntimeClient` boundary and the shared
// `encode_http_request`/`decode_http_response` deadline path. Physical UDS
// construction uses `reqwest::Client::builder().unix_socket(socket_path)` and
// `HttpRuntimeClient::new`; no second client implementation exists.
#[cfg(unix)]
pub use client_tail::unix_socket_client;
pub(crate) use client_tail::{
    HttpRuntimeClient, HttpRuntimeConnector, execute_reqwest_request, local_request_timeout_failure,
};

/// Legacy fixture port, never used by production peer selection.
#[cfg(test)]
pub const DIRECT_PEER_TCP_PORT: u16 = 43_101;
const REQUEST_ID_HEADER: &str = "X-ATM-Request-Id";

/// One bounded budget for the selected write connector.
///
/// The daemon owns this direct-plaintext budget after the CLI or graft
/// submits the canonical request through its ordinary local transport.
///
/// This is `atm_core::request_budget::SAME_HOST_REQUEST_DEADLINE`, the
/// shared same-host client budget derived from the server's own request
/// budget plus its response handoff grace. See that module for the full
/// client/server budget contract and why the two must never be equal.
pub const SAME_HOST_REQUEST_DEADLINE: Duration =
    atm_core::request_budget::SAME_HOST_REQUEST_DEADLINE;

/// Returns the legacy port used only by test fixtures.
#[cfg(test)]
#[must_use]
pub fn direct_peer_port() -> NonZeroU16 {
    NonZeroU16::new(DIRECT_PEER_TCP_PORT).expect("direct peer port is non-zero")
}

/// Connector-stage failure vocabulary retained by the shared client before it
/// becomes the public ATM error contract. Keeping the stage explicit prevents
/// connector implementations from silently collapsing DNS, TLS, write, and
/// cancellation failures into an indistinguishable generic transport error.
#[derive(Debug, Clone)]
pub(crate) enum HttpRuntimeClientFailure {
    EndpointRecord(Error),
    Connect(String),
    PeerConnect { target: String, cause: String },
    PeerRequestWrite { target: String, cause: String },
    RequestWrite(String),
    ResponseDecode(Error),
    Cancelled,
    Timeout,
    PeerConnectTimeout { target: String, cause: String },
}

impl HttpRuntimeClientFailure {
    /// Returns `true` when this failure provably occurred before any bytes
    /// of the request could have left the client, so a second attempt against
    /// a freshly re-resolved, freshly connected transport can never duplicate
    /// a write the server may already have received.
    ///
    /// `Connect` and endpoint-record failures qualify: they are raised solely for
    /// connection establishment or endpoint resolution, strictly before any
    /// request bytes are written. Every other variant means a request was at
    /// least partially transmitted, or a response was already read, and must
    /// never be attempted again -- see the no-duplicate-write contract in
    /// [`HttpRuntimeConnector::exchange`].
    ///
    /// The exhaustive match is intentional: a newly added failure stage must
    /// be classified explicitly before it can participate in recovery.
    fn is_safe_to_reconnect(&self) -> bool {
        match self {
            Self::EndpointRecord(_) | Self::Connect(_) => true,
            Self::PeerConnect { .. }
            | Self::PeerRequestWrite { .. }
            | Self::RequestWrite(_)
            | Self::ResponseDecode(_)
            | Self::Cancelled
            | Self::Timeout
            | Self::PeerConnectTimeout { .. } => false,
        }
    }

    pub(crate) fn into_atm_error(self) -> Error {
        match self {
            Self::EndpointRecord(error) => error,
            Self::Connect(cause) => atm_error::atm_daemon_unavailable_default(
                "HTTP client could not connect to the configured daemon endpoint",
            )
            .with_source(cause),
            // The HTTP boundary redacts `cause`, so the connect diagnosis is
            // carried in the public message: it is the only thing an
            // operator can act on (which address failed and why), and it
            // never contains message bodies, recipients, or credentials.
            Self::PeerConnect { target, cause } => atm_error::remote_delivery_unconfirmed(format!(
                "HTTP client could not connect to direct peer `{target}`: {cause}"
            ))
            .with_source(cause),
            Self::PeerRequestWrite { target, cause } => atm_error::remote_delivery_unconfirmed(
                format!("HTTP client could not confirm acceptance by direct peer `{target}`"),
            )
            .with_source(cause),
            Self::RequestWrite(cause) => atm_error::atm_daemon_may_have_executed(
                "HTTP client could not confirm whether the daemon accepted the request",
            )
            .with_source(cause),
            Self::ResponseDecode(error) => error,
            Self::Cancelled => atm_error::from_code_with_defaults(
                atm_error::ATM_WAIT_TIMEOUT,
                "HTTP client request was cancelled before a response arrived",
            ),
            Self::Timeout => atm_error::from_code_with_defaults(
                atm_error::ATM_WAIT_TIMEOUT,
                "HTTP client request exceeded its absolute request budget",
            ),
            Self::PeerConnectTimeout { target, cause } => atm_error::remote_delivery_unconfirmed(format!(
                "HTTP client could not connect to direct peer `{target}` before its request budget elapsed"
            ))
            .with_source(cause),
        }
    }
}

/// Builds the shared daemon API client over the active capability-authenticated
/// loopback endpoint record. The record is resolved for every exchange so a
/// revoked or successor record fails before any request reaches the server.
pub fn loopback_tcp_client(
    endpoint_record_path: impl AsRef<Path>,
    request_timeout: Duration,
) -> Result<Arc<dyn DaemonApiClient>, Error> {
    let connector = LoopbackTcpConnector::new(endpoint_record_path.as_ref())?;
    Ok(Arc::new(HttpRuntimeClient::new(
        Arc::new(connector),
        request_timeout,
    )))
}

/// Typed client for the bounded, read-only `/v1/diagnostics` route.
///
/// This is the sole production entry point for querying the retained
/// diagnostic timeline over the authenticated loopback connection; it owns
/// query-string encoding and response decoding so callers (currently `atm
/// log --source timeline`) never hand-assemble the route's path or parse its
/// JSON body themselves.
pub async fn diagnostics_query(
    endpoint_record_path: impl AsRef<Path>,
    query: atm_core::observability_counters::DiagnosticTimelineQuery,
    request_timeout: Duration,
) -> Result<atm_core::observability_counters::DiagnosticTimelineResponse, Error> {
    let mut url = reqwest::Url::parse("http://localhost/v1/diagnostics").expect("constant URL");
    {
        let mut params = url.query_pairs_mut();
        params.append_pair(
            "limit",
            &query
                .limit
                .unwrap_or(atm_core::observability_counters::DIAGNOSTIC_QUERY_MAX_LIMIT)
                .to_string(),
        );
        if let Some(since) = query.since_unix_ms {
            params.append_pair("since", &since.to_string());
        }
        if let Some(until) = query.until_unix_ms {
            params.append_pair("until", &until.to_string());
        }
        if let Some(level) = query.level_at_least.as_deref() {
            params.append_pair("level", level);
        }
        if let Some(component) = query.component_prefix.as_deref() {
            params.append_pair("component", component);
        }
        if let Some(cursor) = query.cursor.as_deref() {
            params.append_pair("cursor", cursor);
        }
    }
    let path = format!(
        "{}?{}",
        url.path(),
        url.query().expect("limit is always present")
    );
    let body = crate::loopback_read::get_json(endpoint_record_path.as_ref(), path, request_timeout)
        .await?;
    serde_json::from_slice(&body).map_err(|error| {
        atm_error::atm_daemon_unavailable_default(
            "daemon returned an invalid diagnostic timeline response",
        )
        .with_source(error)
    })
}

/// Builds the shared typed client for one explicitly configured direct peer.
///
/// The physical authority is the only peer-specific input. The existing
/// [`HttpRuntimeClient`] remains responsible for request encoding, the
/// canonical route, deadline enforcement, response decoding, and errors.
/// This adapter deliberately adds neither a peer DTO nor delivery recovery.
pub fn direct_peer_tcp_client(
    host: HostName,
    port: NonZeroU16,
    request_timeout: Duration,
) -> Result<Arc<dyn DaemonApiClient + Send + Sync>, Error> {
    let connector = DirectPeerTcpConnector::new(shared_direct_peer_client()?, host, port);
    Ok(peer_write_client(connector, request_timeout))
}

/// Builds the process-owned plaintext peer client. Cloning this handle is
/// cheap and keeps reqwest's connection pool alive across canonical writes.
pub fn shared_direct_peer_client() -> Result<reqwest::Client, Error> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        // Same address ordering as the pooled connector: scope-less
        // link-local IPv6 answers dropped, IPv4 dialled first.
        .dns_resolver(Arc::new(crate::peer_dial::OrderedPeerResolver))
        .build()
        .map_err(|source| {
            atm_error::atm_config_parse_failed("failed to build direct peer HTTP client")
                .with_source(source)
        })
}

/// Builds the typed peer-write client over the daemon-owned opaque-stream
/// pool. The pool key is the configured host authority; TLS remains outside
/// this crate behind the established-stream adapter seam.
pub(crate) fn pooled_peer_stream_write_client(
    host: HostName,
    port: NonZeroU16,
    request_timeout: Duration,
    pool: PeerConnectionPool,
) -> Arc<dyn DaemonApiClient + Send + Sync> {
    let connector = PooledPeerStreamConnector::new(host, port, pool);
    peer_write_client(connector, request_timeout)
}

pub(crate) fn peer_write_client<Connector>(
    connector: Connector,
    request_timeout: Duration,
) -> Arc<dyn DaemonApiClient + Send + Sync>
where
    Connector: HttpRuntimeConnector + 'static,
{
    Arc::new(PeerWriteClient {
        client: Arc::new(HttpRuntimeClient::new(Arc::new(connector), request_timeout)),
    })
}

/// Selects the owner-authorized local daemon for every canonical write.
///
/// Host-qualified addressing remains part of the canonical request, but the
/// CLI and graft never select a peer socket themselves. The selected daemon
/// owns the one peer-wire mode and forwards the admitted write through either
/// the unchanged plaintext connector or its bootstrap-composed opaque stream
/// adapter.
pub fn selected_write_transport<'client>(
    _request: &SendRequest,
    same_host_transport: &Arc<dyn DaemonApiClient + Send + Sync + 'client>,
) -> Result<Arc<dyn DaemonApiClient + Send + Sync + 'client>, Error> {
    Ok(Arc::clone(same_host_transport))
}

/// Builds the one selected same-host client for retained write call chains.
///
/// Unix selects the owner-authorized UDS adapter without a silent loopback
/// fallback; Windows selects the capability-authenticated loopback endpoint
/// record. Both selections use [`HttpRuntimeClient`] for the one typed request
/// encoder and response decoder.
pub fn preferred_local_client(
    endpoint_record_path: impl AsRef<Path>,
    request_timeout: Duration,
) -> Result<Arc<dyn DaemonApiClient>, Error> {
    #[cfg(unix)]
    {
        let runtime_directory = endpoint_record_path.as_ref().parent().ok_or_else(|| {
            atm_error::atm_daemon_unavailable_default(
                "local HTTP endpoint record has no runtime directory for Unix socket selection",
            )
        })?;
        // Replacement composition deliberately leaves UDS disabled for a
        // root-owned runtime because `UnixSocketOwnerUid` rejects uid 0. This
        // is a configuration-selected loopback path, not a fallback after a
        // UDS failure.
        if runtime_directory_is_root_owned(runtime_directory)? {
            return loopback_tcp_client(endpoint_record_path, request_timeout);
        }
        let socket_path = endpoint_record_path
            .as_ref()
            .parent()
            .expect("runtime directory was validated above")
            .join(atm_core::home::HOST_RUNTIME_SOCKET_FILE);
        unix_socket_client(socket_path, request_timeout)
    }
    #[cfg(not(unix))]
    {
        loopback_tcp_client(endpoint_record_path, request_timeout)
    }
}

/// Performs the one bounded local ownership check used while constructing a
/// preferred Unix client. This synchronous metadata read happens before any
/// async request exchange and never performs daemon I/O.
#[sc_lint_attributes::sc_lint(allow(PORT-010), reason = "Unix checks directory uid; Windows has no uid check: loopback_tcp_client uses the endpoint-record capability (crates/atm-http-runtime/src/client.rs).")]
#[cfg(unix)]
fn runtime_directory_is_root_owned(runtime_directory: &Path) -> Result<bool, Error> {
    Ok(std::fs::metadata(runtime_directory)
        .map_err(|source| {
            atm_error::atm_daemon_unavailable_default("failed to inspect local runtime directory")
                .with_source(source)
        })?
        .uid()
        == 0)
}

/// Reqwest-backed physical loopback connector. It adds exactly the local
/// capability header from the validated endpoint record; all request DTO
/// encoding and response mapping remain in [`HttpRuntimeClient`].
///
/// A managed daemon restart (`atm daemon restart`/switch) always rebinds a
/// fresh ephemeral loopback listener and publishes a new
/// [`LocalHttpEndpointRecord::daemon_instance_id`] for it. A long-lived
/// embedded client (for example the Python graft binding's `PyGraftSession`)
/// keeps this connector, and therefore its underlying `reqwest::Client`
/// connection pool, alive across that restart. Without a generation check, a
/// pooled connection established against the pre-restart daemon can outlive
/// the process it was connected to; on Windows, writing to (or waiting on a
/// response from) that stale connection has been observed to silently stall
/// instead of failing fast, consuming the entire same-host request budget.
/// `transport` therefore caches the client alongside the daemon generation
/// it was built for, and is rebuilt -- discarding any pooled connections --
/// whenever the freshly read record names a different generation.
#[derive(Debug)]
pub(crate) struct LoopbackTcpConnector {
    endpoint_record_path: PathBuf,
    transport: RwLock<Option<Arc<GenerationalReqwestClient>>>,
}

/// A same-host `reqwest::Client` bound to the daemon generation it was built
/// for. See [`LoopbackTcpConnector`] for why this binding matters.
#[derive(Debug)]
struct GenerationalReqwestClient {
    client: reqwest::Client,
    generation: TransportGeneration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransportGeneration {
    Loopback(Ulid),
    #[cfg(unix)]
    UnixSocket {
        device: u64,
        inode: u64,
    },
}

/// Upper bound on establishing the loopback TCP connection to the daemon.
///
/// Same-host `connect()` to an actually-listening daemon completes in well
/// under a millisecond. This bound exists only to fail a connect attempt
/// fast when the client is racing a managed daemon restart, rather than
/// silently consuming the rest of [`SAME_HOST_REQUEST_DEADLINE`] on a
/// connect that a stale pooled route can never complete. It is kept an
/// order of magnitude below [`atm_core::request_budget::SERVER_REQUEST_BUDGET`]
/// so even a legitimately slow (but real) connect leaves most of the
/// request budget for the server itself.
const LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_millis(750);

/// Maximum age of an idle same-host HTTP connection.
///
/// The daemon's HTTP/1 header timer is its three-second request budget. No
/// local client may retain an idle connection longer than that timer: after
/// this bounded interval reqwest opens a fresh connection rather than writing
/// to one the daemon may already have closed. This policy intentionally keeps
/// short-lived keep-alive reuse and is restricted to same-host connectors;
/// peer clients preserve their distinct pooling and delivery contract.
const LOCAL_CLIENT_IDLE_POOL_TIMEOUT: Duration = Duration::from_secs(2);

/// Builds a reqwest client builder with the shared same-host connection policy.
///
/// Both loopback TCP and Unix-domain clients use this helper so neither can
/// retain an idle connection beyond the daemon header timer.
pub(crate) fn local_reqwest_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(LOOPBACK_CONNECT_TIMEOUT)
        .pool_idle_timeout(LOCAL_CLIENT_IDLE_POOL_TIMEOUT)
}

/// Builds one loopback `reqwest::Client` bound to no particular daemon
/// generation yet. Callers must pair the result with the
/// [`Ulid`] read from the same [`LocalHttpEndpointRecord`] exchange that
/// motivated the build.
fn build_loopback_reqwest_client() -> Result<reqwest::Client, HttpRuntimeClientFailure> {
    local_reqwest_client_builder().build().map_err(|source| {
        HttpRuntimeClientFailure::Connect(format!("failed to build loopback HTTP client: {source}"))
    })
}

/// Reqwest owns DNS, connection and HTTP. This adapter owns only the
/// configured peer authority; it does not duplicate ATM request processing.
#[derive(Debug)]
pub(crate) struct DirectPeerTcpConnector {
    client: reqwest::Client,
    authority: String,
}

/// Connector facade which keeps request translation and public error mapping
/// in the existing shared `HttpRuntimeClient` boundary.
struct PooledPeerStreamConnector {
    authority: String,
    host: HostName,
    port: NonZeroU16,
    pool: PeerConnectionPool,
}

/// Send-only peer adapter over the shared typed HTTP client.
///
/// The client owns only sender-side provenance completion.  It never changes
/// the encoded DTO shape or performs a second request: the one
/// [`HttpRuntimeClient`] below still encodes, sends, and decodes the complete
/// write.  Supplying a caller-originated provenance pair is supported for
/// handoff from an origin writer; otherwise the first peer boundary creates
/// the immutable pair once.
/// Completes one-write provenance and leaves request encoding, deadlines,
/// response decoding, and errors to the shared HTTP client for either peer
/// connector.
struct PeerWriteClient<Connector> {
    client: Arc<HttpRuntimeClient<Connector>>,
}

impl<Connector> boundary::sealed::Sealed for PeerWriteClient<Connector> where Connector: Send + Sync {}

#[async_trait]
impl<Connector> DaemonApiClient for PeerWriteClient<Connector>
where
    Connector: HttpRuntimeConnector + 'static,
{
    async fn execute(&self, request: ApiRequest) -> Result<ApiResponse, Error> {
        execute_peer_write(&self.client, request).await
    }
}

async fn execute_peer_write<Connector: HttpRuntimeConnector>(
    client: &HttpRuntimeClient<Connector>,
    request: ApiRequest,
) -> Result<ApiResponse, Error> {
    let RequestEnvelope::Write(write) = request.into_inner() else {
        return Err(atm_error::atm_message_validation_failed_default(
            "direct peer HTTP transport accepts canonical write requests only",
        ));
    };
    let write = *write;
    let write = match (write.origin_message_id, write.origin_timestamp) {
        (Some(_), Some(_)) => write,
        (message_id, timestamp) => write.with_origin_metadata(
            message_id.unwrap_or_else(AtmMessageId::new),
            timestamp.unwrap_or_else(IsoTimestamp::now),
        ),
    };
    // A direct peer accepts this as an ordinary inbound write even when it
    // carries an ACK's causal link. Decode the remote response as `Sent`;
    // only a local daemon may return `Acknowledged` for its own source
    // transition.
    let mut peer_response_shape = write.clone();
    peer_response_shape.acknowledges_message_id = None;
    let deadline = crate::peer_dial::after(client.request_timeout);
    client
        .execute_envelope_with_deadline(
            RequestEnvelope::Write(Box::new(write)),
            RequestEnvelope::Write(Box::new(peer_response_shape)),
            deadline,
            None,
        )
        .await
}

impl DirectPeerTcpConnector {
    pub(crate) fn new(client: reqwest::Client, host: HostName, port: NonZeroU16) -> Self {
        Self {
            authority: direct_peer_authority(&host, port),
            client,
        }
    }
}

impl PooledPeerStreamConnector {
    fn new(host: HostName, port: NonZeroU16, pool: PeerConnectionPool) -> Self {
        let authority = direct_peer_authority(&host, port);
        Self {
            authority,
            host,
            port,
            pool,
        }
    }
}

#[async_trait]
impl HttpRuntimeConnector for DirectPeerTcpConnector {
    fn connection_target(&self) -> String {
        format!("direct peer `{}`", self.authority)
    }

    fn deadline_elapsed(&self) -> HttpRuntimeClientFailure {
        peer_connect_deadline_failure(&self.authority, &self.connection_target())
    }

    async fn exchange(
        &self,
        request: HttpRequest,
        deadline: RequestDeadline,
    ) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
        let url = reqwest::Url::parse(&format!("http://{}{}", self.authority, request.path))
            .map_err(|source| {
                HttpRuntimeClientFailure::RequestWrite(format!(
                    "shared HTTP request has an invalid direct peer route `{}`: {source}",
                    request.path
                ))
            })?;
        execute_reqwest_request(&self.client, url, request, deadline, None)
            .await
            .map_err(|failure| direct_peer_connection_failure(&self.authority, failure))
    }
}

#[async_trait]
impl HttpRuntimeConnector for PooledPeerStreamConnector {
    fn connection_target(&self) -> String {
        format!("direct peer `{}`", self.authority)
    }

    fn deadline_elapsed(&self) -> HttpRuntimeClientFailure {
        peer_connect_deadline_failure(&self.authority, &self.connection_target())
    }

    async fn exchange(
        &self,
        request: HttpRequest,
        deadline: RequestDeadline,
    ) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
        let mut connection = self.pool.acquire(&self.host, self.port, deadline).await?;
        connection.exchange(request, deadline).await
    }
}

/// Executes one canonical HTTP request over an already-negotiated HTTP/1
/// sender. This is the pooled counterpart to `execute_opaque_peer_request`:
/// it deliberately reuses the exact request encoding and response decoding
/// behavior while skipping only TCP/TLS and HTTP/1 establishment.
pub(crate) async fn execute_opaque_peer_request_with_sender(
    sender: &mut http1::SendRequest<Body>,
    request: HttpRequest,
    deadline: RequestDeadline,
) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
    let request = build_opaque_peer_request(request)?;
    #[cfg(not(test))]
    let remaining = deadline
        .remaining()
        .ok_or(HttpRuntimeClientFailure::Cancelled)?;
    #[cfg(test)]
    let remaining =
        crate::peer_dial::remaining(deadline).ok_or(HttpRuntimeClientFailure::Cancelled)?;
    let response = tokio::time::timeout(remaining, sender.send_request(request))
        .await
        .map_err(|_| HttpRuntimeClientFailure::Timeout)?
        .map_err(|source| HttpRuntimeClientFailure::Connect(source.to_string()))?;
    collect_opaque_peer_response(response).await
}

fn build_opaque_peer_request(
    request: HttpRequest,
) -> Result<axum::http::Request<Body>, HttpRuntimeClientFailure> {
    let method: axum::http::Method = request.method.parse().map_err(|source| {
        HttpRuntimeClientFailure::RequestWrite(format!(
            "shared HTTP request has an invalid method `{}`: {source}",
            request.method
        ))
    })?;
    let mut builder = axum::http::Request::builder()
        .method(method)
        .uri(&request.path);
    for header in request.headers {
        let (name, value) = header.split_once(':').ok_or_else(|| {
            HttpRuntimeClientFailure::RequestWrite(format!(
                "shared HTTP request has a malformed header `{header}`"
            ))
        })?;
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|source| {
            HttpRuntimeClientFailure::RequestWrite(format!(
                "shared HTTP request has an invalid header name `{name}`: {source}"
            ))
        })?;
        let value = HeaderValue::from_str(value.trim_start()).map_err(|source| {
            HttpRuntimeClientFailure::RequestWrite(format!(
                "shared HTTP request has an invalid value for `{name}`: {source}"
            ))
        })?;
        builder = builder.header(name, value);
    }
    builder.body(Body::from(request.body)).map_err(|source| {
        HttpRuntimeClientFailure::RequestWrite(format!(
            "shared HTTP request could not be built for opaque peer stream: {source}"
        ))
    })
}

async fn collect_opaque_peer_response(
    response: axum::http::Response<Incoming>,
) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
    let (parts, body) = response.into_parts();
    let body = body
        .collect()
        .await
        .map_err(|source| {
            HttpRuntimeClientFailure::ResponseDecode(
                atm_error::atm_daemon_unavailable_default(
                    "failed to read opaque peer HTTP response body",
                )
                .with_source(source),
            )
        })?
        .to_bytes();
    Ok(axum::http::Response::from_parts(parts, body.to_vec()))
}

/// Preserve the direct-peer authority when the shared HTTP exchange fails
/// before a response.  A host-qualified recipient never uses the local daemon
/// endpoint, so reporting this as local daemon unavailability is misleading.
pub(crate) fn direct_peer_connection_failure(
    authority: &str,
    failure: HttpRuntimeClientFailure,
) -> HttpRuntimeClientFailure {
    match failure {
        HttpRuntimeClientFailure::Connect(cause) => HttpRuntimeClientFailure::PeerConnect {
            target: authority.to_owned(),
            cause,
        },
        HttpRuntimeClientFailure::RequestWrite(cause) => {
            HttpRuntimeClientFailure::PeerRequestWrite {
                target: authority.to_owned(),
                cause,
            }
        }
        HttpRuntimeClientFailure::Timeout => HttpRuntimeClientFailure::PeerRequestWrite {
            target: authority.to_owned(),
            cause: "direct peer request exceeded its absolute request budget after dispatch"
                .to_owned(),
        },
        other => other,
    }
}

pub(crate) fn direct_peer_authority(host: &HostName, port: NonZeroU16) -> String {
    if host.as_str().contains(':') {
        format!("[{}]:{}", host.as_str(), port)
    } else {
        format!("{}:{}", host.as_str(), port)
    }
}

pub(crate) fn peer_connect_deadline_failure(
    authority: &str,
    connection_target: &str,
) -> HttpRuntimeClientFailure {
    HttpRuntimeClientFailure::PeerConnectTimeout {
        target: authority.to_owned(),
        cause: format!(
            "{connection_target} did not resolve or establish a connection before the configured request deadline"
        ),
    }
}

impl LoopbackTcpConnector {
    pub(crate) fn new(endpoint_record_path: &Path) -> Result<Self, Error> {
        // Build-and-discard once so a client construction error (for
        // example an unsupported TLS backend) still fails fast at connector
        // construction time instead of surfacing from the first `exchange`
        // call. The cached transport starts empty; it is built for real,
        // and bound to a daemon generation, on first use.
        build_loopback_reqwest_client().map_err(HttpRuntimeClientFailure::into_atm_error)?;
        Ok(Self {
            endpoint_record_path: endpoint_record_path.to_path_buf(),
            transport: RwLock::new(None),
        })
    }

    /// Returns the cached transport if it was built for `generation`,
    /// otherwise builds and caches a fresh one, discarding any pooled
    /// connections the previous transport held open.
    ///
    /// This is the proactive half of the stale-connection fix: it guarantees
    /// a request is never issued over a connection pool that may still hold
    /// a socket connected to a since-replaced daemon process.
    fn transport_for_generation(
        &self,
        generation: TransportGeneration,
    ) -> Result<Arc<GenerationalReqwestClient>, HttpRuntimeClientFailure> {
        let mut guard = self
            .transport
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(current) = guard
            .as_ref()
            .filter(|cached| cached.generation == generation)
            .map(Arc::clone)
        {
            return Ok(current);
        }
        let client = build_loopback_reqwest_client()?;
        let fresh = Arc::new(GenerationalReqwestClient { client, generation });
        *guard = Some(Arc::clone(&fresh));
        Ok(fresh)
    }
}

#[async_trait]
impl HttpRuntimeConnector for LoopbackTcpConnector {
    fn connection_target(&self) -> String {
        format!(
            "loopback endpoint record `{}`",
            self.endpoint_record_path.display()
        )
    }

    fn deadline_elapsed(&self) -> HttpRuntimeClientFailure {
        local_request_timeout_failure(&self.connection_target())
    }

    /// Exchanges one request. The shared client owns the one-retry policy;
    /// this connector only refreshes its generation when that policy invokes
    /// [`Self::prepare_pre_send_reconnect`].
    async fn exchange(
        &self,
        request: HttpRequest,
        deadline: RequestDeadline,
    ) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
        self.exchange_once(request, deadline).await
    }

    async fn prepare_pre_send_reconnect(&self) -> Result<bool, HttpRuntimeClientFailure> {
        let daemon_instance_id =
            load_active_loopback_daemon_instance_id(&self.endpoint_record_path).await?;
        self.transport_for_generation(TransportGeneration::Loopback(daemon_instance_id))?;
        Ok(true)
    }
}

impl LoopbackTcpConnector {
    async fn exchange_once(
        &self,
        request: HttpRequest,
        deadline: RequestDeadline,
    ) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
        let (endpoint, capability, daemon_instance_id) =
            load_active_loopback_endpoint(&self.endpoint_record_path).await?;
        let transport =
            self.transport_for_generation(TransportGeneration::Loopback(daemon_instance_id))?;
        let url = reqwest::Url::parse(&format!("http://{endpoint}{}", request.path)).map_err(
            |source| {
                HttpRuntimeClientFailure::RequestWrite(format!(
                    "shared HTTP request has an invalid loopback route `{}`: {source}",
                    request.path
                ))
            },
        )?;
        execute_reqwest_request(
            &transport.client,
            url,
            request,
            deadline,
            Some((LOCAL_CAPABILITY_HEADER, capability.to_base64url())),
        )
        .await
    }
}

async fn load_active_loopback_endpoint(
    endpoint_record_path: &Path,
) -> Result<(std::net::SocketAddr, LocalCapability, Ulid), HttpRuntimeClientFailure> {
    let path = endpoint_record_path.to_path_buf();
    tokio::task::spawn_blocking(move || load_active_loopback_endpoint_blocking(&path))
        .await
        .map_err(|source| {
            HttpRuntimeClientFailure::EndpointRecord(
                atm_error::atm_daemon_unavailable_default(
                    "loopback endpoint lookup task ended unexpectedly",
                )
                .with_source(source),
            )
        })?
}

/// Re-reads only the daemon generation from the local endpoint record.
///
/// Used exclusively by the one pre-send reconnect hook so the forced transport
/// rebuild binds to whatever generation is current at reconnect time, not the
/// generation that just failed.
async fn load_active_loopback_daemon_instance_id(
    endpoint_record_path: &Path,
) -> Result<Ulid, HttpRuntimeClientFailure> {
    load_active_loopback_endpoint(endpoint_record_path)
        .await
        .map(|(_, _, daemon_instance_id)| daemon_instance_id)
}

fn load_active_loopback_endpoint_blocking(
    endpoint_record_path: &Path,
) -> Result<(std::net::SocketAddr, LocalCapability, Ulid), HttpRuntimeClientFailure> {
    let contents = std::fs::read(endpoint_record_path).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            return HttpRuntimeClientFailure::Connect(format!(
                "local HTTP endpoint record {} is absent: {source}",
                endpoint_record_path.display()
            ));
        }
        HttpRuntimeClientFailure::EndpointRecord(
            atm_error::atm_daemon_unavailable_default("failed to read local HTTP endpoint record")
                .with_source(source),
        )
    })?;
    let record: LocalHttpEndpointRecord = serde_json::from_slice(&contents).map_err(|source| {
        HttpRuntimeClientFailure::EndpointRecord(
            atm_error::atm_daemon_unavailable_default("failed to parse local HTTP endpoint record")
                .with_source(source),
        )
    })?;
    let capability = record
        .capability()
        .map_err(HttpRuntimeClientFailure::EndpointRecord)?;
    let owner_instance_id =
        atm_core::local_http::owner_instance_id_for_local_http_record(endpoint_record_path)
            .map_err(HttpRuntimeClientFailure::EndpointRecord)?;
    if record.daemon_instance_id != owner_instance_id {
        return Err(HttpRuntimeClientFailure::EndpointRecord(
            atm_error::atm_daemon_unavailable_default(
                "local HTTP endpoint record belongs to a different daemon instance",
            ),
        ));
    }
    let endpoint = record
        .ipv4_loopback
        .or(record.ipv6_loopback)
        .ok_or_else(|| {
            HttpRuntimeClientFailure::EndpointRecord(atm_error::atm_local_http_endpoint_missing(
                "local HTTP endpoint record has no loopback endpoint",
            ))
        })?;
    if !endpoint.ip().is_loopback() {
        return Err(HttpRuntimeClientFailure::EndpointRecord(
            atm_error::atm_local_http_endpoint_non_loopback(
                "local HTTP endpoint record contains a non-loopback address",
            ),
        ));
    }
    Ok((endpoint, capability, record.daemon_instance_id))
}

/// Physical connection setup for the one shared HTTP client.
///
/// Implementations own only endpoint/DNS resolution, connection, TLS, request
/// write, and response read. They must preserve the supplied absolute deadline
/// and return the existing [`Error`] vocabulary with their concrete cause.
/// This is a connector seam, not a second ATM client boundary.
#[cfg(test)]
mod tests {
    use sc_error::Error;
    use std::collections::VecDeque;
    use std::num::NonZeroU16;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, RwLock};
    use std::time::Duration;

    use async_trait::async_trait;
    use atm_core::api::{ApiRequest, DaemonApiClient, HttpRequest, RequestDeadline};

    use atm_core::protocol::{RequestEnvelope, ResponseEnvelope, SendResponseEnvelope};
    use atm_core::send::{SendCommandOutcome, SendMessageSource, SendRequest};
    use atm_core::test_support::{TEST_RECIPIENT, TEST_SENDER, TEST_TEAM};
    use atm_core::types::{AgentName, CommandAction, TeamName};
    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::post;
    use tokio::net::TcpListener;
    use tokio::sync::watch;
    use ulid::Ulid;

    #[cfg(unix)]
    use super::client_tail::UnixSocketConnector;
    use super::client_tail::with_test_deadline_expired;
    use super::{
        DirectPeerTcpConnector, HttpRuntimeClient, HttpRuntimeClientFailure, HttpRuntimeConnector,
        LoopbackTcpConnector, TransportGeneration, direct_peer_connection_failure,
        execute_peer_write, execute_reqwest_request, load_active_loopback_endpoint_blocking,
        local_request_timeout_failure, selected_write_transport, shared_direct_peer_client,
    };

    enum ReadinessFailure {
        Listener(String),
        Request(String),
    }

    async fn listener_ready_or_request_failure(
        ready_rx: tokio::sync::oneshot::Receiver<Result<(), String>>,
        request_task: &mut tokio::task::JoinHandle<
            Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure>,
        >,
    ) -> Result<(), ReadinessFailure> {
        tokio::select! {
            readiness = ready_rx => match readiness {
                Ok(Ok(())) => Ok(()),
                Ok(Err(reason)) => Err(ReadinessFailure::Listener(format!("listener failed before request readiness: {reason}"))),
                Err(error) => Err(ReadinessFailure::Listener(format!("listener ended without readiness evidence: {error}"))),
            },
            request = request_task => match request {
                Ok(Err(failure)) => Err(ReadinessFailure::Request(format!("request failed before listener readiness: {failure:?}"))),
                Ok(Ok(_)) => Err(ReadinessFailure::Request("request completed before listener readiness".to_owned())),
                Err(error) => Err(ReadinessFailure::Request(format!("request task failed before listener readiness: {error}"))),
            },
        }
    }

    struct LocalOnlyClient;

    impl atm_core::boundary::sealed::Sealed for LocalOnlyClient {}

    #[async_trait]
    impl DaemonApiClient for LocalOnlyClient {
        async fn execute(&self, _request: ApiRequest) -> Result<atm_core::api::ApiResponse, Error> {
            Err(atm_error::atm_daemon_unavailable_default(
                "test local transport is not invoked",
            ))
        }
    }

    #[derive(Default)]
    struct RecordingConnector {
        requests: Mutex<Vec<HttpRequest>>,
        responses: Mutex<VecDeque<Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure>>>,
    }

    #[async_trait]
    impl HttpRuntimeConnector for RecordingConnector {
        fn connection_target(&self) -> String {
            "recording test connector".to_owned()
        }

        async fn exchange(
            &self,
            request: HttpRequest,
            _deadline: RequestDeadline,
        ) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
            self.requests.lock().expect("requests").push(request);
            self.responses
                .lock()
                .expect("responses")
                .pop_front()
                .expect("configured response")
        }
    }

    struct RetryingRecordingConnector {
        requests: Mutex<Vec<HttpRequest>>,
        responses: Mutex<VecDeque<Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure>>>,
        reconnects: AtomicUsize,
        remaining: Mutex<Vec<Duration>>,
    }

    #[async_trait]
    impl HttpRuntimeConnector for RetryingRecordingConnector {
        fn connection_target(&self) -> String {
            "retrying recording test connector".to_owned()
        }

        async fn prepare_pre_send_reconnect(&self) -> Result<bool, HttpRuntimeClientFailure> {
            self.reconnects.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        }

        async fn exchange(
            &self,
            request: HttpRequest,
            deadline: RequestDeadline,
        ) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
            self.requests.lock().expect("requests").push(request);
            if let Some(remaining) = deadline.remaining() {
                self.remaining.lock().expect("remaining").push(remaining);
            }
            self.responses
                .lock()
                .expect("responses")
                .pop_front()
                .expect("configured response")
        }
    }

    fn write_request() -> RequestEnvelope {
        RequestEnvelope::Write(Box::new(
            SendRequest::new(
                ".".into(),
                ".".into(),
                AgentName::from_validated(TEST_SENDER),
                TEST_RECIPIENT,
                TeamName::from_validated(TEST_TEAM),
                SendMessageSource::Inline("shared client".to_owned()),
                None,
                false,
                None,
                false,
            )
            .expect("request"),
        ))
    }

    struct TestPeerClock;
    impl TestPeerClock {
        fn new() -> Self {
            crate::peer_dial::set_test_virtual_time(true);
            Self
        }
    }
    impl Drop for TestPeerClock {
        fn drop(&mut self) {
            crate::peer_dial::set_test_virtual_time(false);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn peer_write_fills_missing_origin_metadata_without_replacing_present_values() {
        let connector = Arc::new(RecordingConnector::default());
        connector
            .responses
            .lock()
            .expect("responses")
            .extend([Ok(sent_response()), Ok(sent_response())]);
        let client = HttpRuntimeClient::new(Arc::clone(&connector), Duration::from_secs(1));

        let original_id = atm_core::schema::AtmMessageId::new();
        let mut request = match write_request() {
            RequestEnvelope::Write(request) => *request,
            _ => unreachable!("fixture is a write"),
        };
        request.origin_message_id = Some(original_id);
        request.origin_timestamp = None;
        execute_peer_write(
            &client,
            ApiRequest::new(RequestEnvelope::Write(Box::new(request))),
        )
        .await
        .expect("peer write completes missing timestamp");

        let original_timestamp = atm_core::types::IsoTimestamp::now();
        let mut request = match write_request() {
            RequestEnvelope::Write(request) => *request,
            _ => unreachable!("fixture is a write"),
        };
        request.origin_message_id = None;
        request.origin_timestamp = Some(original_timestamp);
        execute_peer_write(
            &client,
            ApiRequest::new(RequestEnvelope::Write(Box::new(request))),
        )
        .await
        .expect("peer write completes missing message ID");

        let requests = connector.requests.lock().expect("requests");
        let first: atm_core::send::WriteRequest =
            serde_json::from_slice(&requests[0].body).expect("first peer request");
        assert_eq!(first.origin_message_id, Some(original_id));
        assert!(first.origin_timestamp.is_some());
        let second: atm_core::send::WriteRequest =
            serde_json::from_slice(&requests[1].body).expect("second peer request");
        assert!(second.origin_message_id.is_some());
        assert_eq!(second.origin_timestamp, Some(original_timestamp));
    }

    #[tokio::test(start_paused = true)]
    async fn client_controlled_deadline_preserves_submillisecond_precision() {
        let _clock = TestPeerClock::new();
        let origin = tokio::time::Instant::now().into_std();
        for duration in [
            Duration::from_nanos(1),
            Duration::from_micros(999),
            Duration::from_millis(1),
        ] {
            assert_eq!(
                crate::peer_dial::remaining(crate::peer_dial::test_after_at(origin, duration)),
                Some(duration)
            );
        }
        assert_eq!(
            crate::peer_dial::remaining(crate::peer_dial::test_after_at(origin, Duration::ZERO)),
            None
        );
        assert_eq!(
            crate::peer_dial::remaining(crate::peer_dial::test_after_at(
                origin - Duration::from_nanos(1),
                Duration::ZERO
            )),
            None
        );
    }

    #[tokio::test(start_paused = true)]
    async fn peer_client_controlled_expired_deadline_never_dispatches() {
        let connector = Arc::new(RecordingConnector::default());
        let _clock = TestPeerClock::new();
        let client = HttpRuntimeClient::new(Arc::clone(&connector), Duration::from_secs(1));
        let origin = tokio::time::Instant::now().into_std();
        let request = write_request();
        let error = client
            .execute_envelope_with_deadline(
                request.clone(),
                request,
                crate::peer_dial::test_after_at(origin, Duration::ZERO),
                None,
            )
            .await
            .expect_err("expired budget must refuse before connector dispatch");
        assert_eq!(error.code(), atm_error::ATM_WAIT_TIMEOUT);
        assert!(connector.requests.lock().expect("requests").is_empty());
    }

    #[test]
    fn host_qualified_write_stays_on_the_same_host_daemon_transport() {
        let mut request = match write_request() {
            RequestEnvelope::Write(request) => *request,
            _ => unreachable!("fixture is a write"),
        };
        request.to = Some(
            "recipient@test-team.rand-m5"
                .parse()
                .expect("host-qualified fixture"),
        );
        let same_host: Arc<dyn DaemonApiClient + Send + Sync> = Arc::new(LocalOnlyClient);

        let selected = selected_write_transport(&request, &same_host)
            .expect("host qualification must not make the CLI or graft open a socket");
        assert!(
            Arc::ptr_eq(&selected, &same_host),
            "daemon composition, not the caller, selects the peer-wire transport"
        );
    }

    fn sent_response() -> axum::http::Response<Vec<u8>> {
        let outcome = atm_core::send::SendOutcome {
            action: CommandAction::Send,
            team: TeamName::from_validated(TEST_TEAM),
            agent: AgentName::from_validated(TEST_RECIPIENT),
            sender: AgentName::from_validated(TEST_SENDER),
            outcome: SendCommandOutcome::Sent,
            message_id: atm_core::schema::AtmMessageId::new(),
            requires_ack: false,
            task_id: None,
            task_complete: None,
            already_closed: None,
            summary: None,
            message: None,
            warnings: Vec::new(),
            dry_run: false,
        };
        axum::http::Response::builder()
            .status(201)
            .body(serde_json::to_vec(&outcome).expect("encode outcome"))
            .expect("response")
    }

    async fn start_plaintext_peer_with_connection_counter() -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("plaintext peer listener binds");
        let port = listener.local_addr().expect("listener address").port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_for_task = Arc::clone(&accepted);
        tokio::spawn(async move {
            let router =
                Router::new().route("/v1/atm/messages", post(|| async { StatusCode::CREATED }));
            loop {
                let (stream, _) = listener.accept().await.expect("plaintext peer accepts");
                accepted_for_task.fetch_add(1, Ordering::SeqCst);
                let router = router.clone();
                let (shutdown_tx, shutdown_rx) = watch::channel(());
                tokio::spawn(async move {
                    let _shutdown_tx = shutdown_tx;
                    let _ = crate::http1_server::serve_connection(
                        hyper_util::rt::TokioIo::new(stream),
                        router,
                        Duration::from_secs(30),
                        shutdown_rx,
                    )
                    .await;
                });
            }
        });
        (port, accepted)
    }

    #[tokio::test]
    async fn shared_plaintext_client_reuses_the_daemon_lifetime_connection_pool() {
        let (port, accepted) = start_plaintext_peer_with_connection_counter().await;
        let connector = DirectPeerTcpConnector::new(
            shared_direct_peer_client().expect("shared plaintext client"),
            "127.0.0.1".parse().expect("peer host"),
            NonZeroU16::new(port).expect("non-zero test port"),
        );
        let request = HttpRequest {
            method: "POST".to_owned(),
            path: "/v1/atm/messages".to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        for _ in 0..3 {
            let response = connector
                .exchange(
                    request.clone(),
                    RequestDeadline::after(Duration::from_secs(1)),
                )
                .await
                .expect("shared plaintext connection writes successfully");
            assert_eq!(response.status(), StatusCode::CREATED);
        }
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            1,
            "one reqwest client keeps its established connection for sequential writes"
        );
    }

    #[test]
    fn only_pre_send_failures_allow_reconnect() {
        let reconnect_eligible = [
            HttpRuntimeClientFailure::EndpointRecord(atm_error::atm_daemon_unavailable_default(
                "missing",
            )),
            HttpRuntimeClientFailure::Connect("refused".to_owned()),
        ];
        for failure in reconnect_eligible {
            assert!(failure.is_safe_to_reconnect(), "{failure:?}");
        }

        let never_retried = [
            HttpRuntimeClientFailure::PeerConnect {
                target: "peer:1".to_owned(),
                cause: "refused".to_owned(),
            },
            HttpRuntimeClientFailure::PeerRequestWrite {
                target: "peer:1".to_owned(),
                cause: "reset mid-write".to_owned(),
            },
            HttpRuntimeClientFailure::RequestWrite("reset mid-write".to_owned()),
            HttpRuntimeClientFailure::ResponseDecode(atm_error::atm_daemon_unavailable_default(
                "bad body",
            )),
            HttpRuntimeClientFailure::Cancelled,
            HttpRuntimeClientFailure::Timeout,
            HttpRuntimeClientFailure::PeerConnectTimeout {
                target: "peer:1".to_owned(),
                cause: "slow".to_owned(),
            },
        ];
        for failure in never_retried {
            assert!(
                !failure.is_safe_to_reconnect(),
                "{failure:?} may mean request bytes already left the client and must never be retried"
            );
        }
    }

    #[tokio::test]
    async fn shared_client_retries_one_pre_send_failure_with_one_deadline() {
        let connector = Arc::new(RetryingRecordingConnector {
            requests: Mutex::new(Vec::new()),
            responses: Mutex::new(VecDeque::from([
                Err(HttpRuntimeClientFailure::Connect("refused".to_owned())),
                Ok(sent_response()),
            ])),
            reconnects: AtomicUsize::new(0),
            remaining: Mutex::new(Vec::new()),
        });
        let client = HttpRuntimeClient::new(Arc::clone(&connector), Duration::from_secs(1));

        client
            .execute(ApiRequest::new(write_request()))
            .await
            .expect("a pre-send failure is retried by the shared client");

        let requests = connector.requests.lock().expect("requests");
        assert_eq!(requests.len(), 2, "the shared policy makes one retry");
        assert_eq!(requests[0], requests[1], "retry reuses the encoded request");
        assert_eq!(connector.reconnects.load(Ordering::SeqCst), 1);
        let remaining = connector.remaining.lock().expect("remaining");
        assert_eq!(remaining.len(), 2);
        assert!(
            remaining[1] <= remaining[0],
            "retry keeps the original absolute deadline: {remaining:?}"
        );
    }

    #[tokio::test]
    async fn shared_client_allows_at_most_one_pre_send_retry() {
        let connector = Arc::new(RetryingRecordingConnector {
            requests: Mutex::new(Vec::new()),
            responses: Mutex::new(VecDeque::from([
                Err(HttpRuntimeClientFailure::Connect(
                    "first refusal".to_owned(),
                )),
                Err(HttpRuntimeClientFailure::Connect(
                    "second refusal".to_owned(),
                )),
                Ok(sent_response()),
            ])),
            reconnects: AtomicUsize::new(0),
            remaining: Mutex::new(Vec::new()),
        });
        let client = HttpRuntimeClient::new(Arc::clone(&connector), Duration::from_secs(1));

        let error = client
            .execute(ApiRequest::new(write_request()))
            .await
            .expect_err("a second pre-send failure must not trigger another retry");

        assert_eq!(error.code(), atm_error::ATM_DAEMON_UNAVAILABLE);
        assert_eq!(connector.requests.lock().expect("requests").len(), 2);
        assert_eq!(connector.reconnects.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn concurrent_loopback_transport_builders_share_one_cached_generation() {
        let connector = Arc::new(LoopbackTcpConnector {
            endpoint_record_path: PathBuf::from("unused-test-endpoint-record"),
            transport: RwLock::new(None),
        });
        let generation = TransportGeneration::Loopback(Ulid::generate());
        let transports = std::thread::scope(|scope| {
            (0..8)
                .map(|_| {
                    let connector = Arc::clone(&connector);
                    scope.spawn(move || {
                        connector
                            .transport_for_generation(generation)
                            .expect("transport builds")
                    })
                })
                .map(|task| task.join().expect("transport builder joins"))
                .collect::<Vec<_>>()
        });

        for transport in transports.iter().skip(1) {
            assert!(
                Arc::ptr_eq(&transports[0], transport),
                "matching concurrent generations must converge on one cached transport"
            );
        }
    }

    #[test]
    fn missing_loopback_endpoint_record_is_a_pre_send_connection_miss() {
        let directory = tempfile::tempdir().expect("temporary directory");
        assert!(matches!(
            load_active_loopback_endpoint_blocking(&directory.path().join("endpoint.json")),
            Err(HttpRuntimeClientFailure::Connect(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_generation_rebuilds_the_transport_after_socket_replacement() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let socket_path = directory.path().join("atm.sock");
        let original_listener = std::os::unix::net::UnixListener::bind(&socket_path)
            .expect("original Unix socket binds");
        let connector = UnixSocketConnector::new(&socket_path).expect("Unix connector builds");
        let original_generation = connector.socket_generation().expect("original generation");
        let original_transport = connector
            .transport_for_generation(original_generation)
            .expect("original transport");

        std::fs::remove_file(&socket_path).expect("remove original socket path");
        let replacement_listener = std::os::unix::net::UnixListener::bind(&socket_path)
            .expect("replacement Unix socket binds");
        let replacement_generation = connector
            .socket_generation()
            .expect("replacement generation");
        let replacement_transport = connector
            .transport_for_generation(replacement_generation)
            .expect("replacement transport");

        assert_ne!(original_generation, replacement_generation);
        assert!(!Arc::ptr_eq(&original_transport, &replacement_transport));
        drop(replacement_listener);
        drop(original_listener);
    }

    #[cfg(unix)]
    #[test]
    fn missing_unix_socket_is_a_pre_send_connection_miss() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let connector = UnixSocketConnector::new(&directory.path().join("atm.sock"))
            .expect("Unix connector builds without a serving daemon");
        assert!(matches!(
            connector.socket_generation(),
            Err(HttpRuntimeClientFailure::Connect(_))
        ));
    }

    /// A request against a port nobody listens on must fail during TCP
    /// connect, strictly before any request byte is written -- the one
    /// failure class the loopback connector is allowed to reconnect after
    /// forcing a fresh transport.
    #[tokio::test]
    async fn a_refused_connection_is_classified_as_a_safe_to_reconnect_failure() {
        let client = reqwest::Client::new();
        let url =
            reqwest::Url::parse("http://127.0.0.1:0/v1/atm/messages").expect("valid loopback url");
        let request = HttpRequest {
            method: "POST".to_owned(),
            path: "/v1/atm/messages".to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        };

        let failure = with_test_deadline_expired(
            false,
            execute_reqwest_request(
                &client,
                url,
                request,
                RequestDeadline::after(Duration::ZERO),
                None,
            ),
        )
        .await
        .expect_err("nothing listens on the reserved port");

        assert!(
            matches!(failure, HttpRuntimeClientFailure::Connect(_)),
            "a refused connection must classify as Connect, got {failure:?}"
        );
        assert!(failure.is_safe_to_reconnect());
    }

    /// A peer that accepts the TCP connection and then closes it without
    /// answering must NOT classify as a connect failure. The test releases
    /// the close only after accept, so the result cannot depend on scheduling
    /// a close against a connection that has not completed its handshake.
    #[tokio::test]
    async fn a_connection_closed_after_accept_is_not_classified_as_reconnect_safe() {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind a test listener");
        let port = listener.local_addr().expect("listener address").port();
        let (request_received_tx, request_received_rx) = tokio::sync::oneshot::channel();
        let (close_tx, close_rx) = tokio::sync::oneshot::channel();
        let accept_task = tokio::spawn(async move {
            let mut close_rx = close_rx;
            let result = async {
                let (mut stream, _) = tokio::select! {
                    accepted = listener.accept() => accepted
                        .map_err(|error| format!("listener accept failed: {error}"))?,
                    _ = &mut close_rx => {
                        return Err("test stopped the listener before accept".to_owned());
                    }
                };
                let mut request = Vec::new();
                let mut chunk = [0; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = tokio::select! {
                        read = tokio::io::AsyncReadExt::read(&mut stream, &mut chunk) => read
                            .map_err(|error| format!("request header read failed: {error}"))?,
                        _ = &mut close_rx => {
                            return Err("test stopped the listener before request readiness".to_owned());
                        }
                    };
                    if read == 0 {
                        return Err("client closed before sending request headers".to_owned());
                    }
                    request.extend_from_slice(&chunk[..read]);
                }
                Ok(stream)
            }
            .await;

            match result {
                Ok(stream) => {
                    let _ = request_received_tx.send(Ok(()));
                    let _ = close_rx.await;
                    drop(stream);
                }
                Err(reason) => {
                    let _ = request_received_tx.send(Err(reason));
                }
            }
        });
        let client = reqwest::Client::new();
        let url = reqwest::Url::parse(&format!("http://127.0.0.1:{port}/v1/atm/messages"))
            .expect("valid loopback url");
        let request = HttpRequest {
            method: "POST".to_owned(),
            path: "/v1/atm/messages".to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        };

        let mut request_task = tokio::spawn(async move {
            with_test_deadline_expired(
                false,
                execute_reqwest_request(
                    &client,
                    url,
                    request,
                    RequestDeadline::after(Duration::ZERO),
                    None,
                ),
            )
            .await
        });
        if let Err(failure) =
            listener_ready_or_request_failure(request_received_rx, &mut request_task).await
        {
            let reason = match failure {
                ReadinessFailure::Listener(reason) => {
                    request_task.abort();
                    let _ = request_task.await;
                    reason
                }
                ReadinessFailure::Request(reason) => reason,
            };
            let _ = close_tx.send(());
            if let Err(error) = accept_task.await {
                panic!("{reason}; listener task did not join: {error}");
            }
            panic!("{reason}");
        }
        close_tx
            .send(())
            .expect("accepted connection still awaits close");
        let failure = request_task
            .await
            .expect("request execution task joins")
            .expect_err("the peer closes the connection without responding");

        assert!(
            !matches!(failure, HttpRuntimeClientFailure::Connect(_)),
            "a post-accept closure must not classify as Connect, got {failure:?}"
        );
        assert!(!failure.is_safe_to_reconnect());
        accept_task.await.expect("accepted-then-closed peer joins");
    }

    #[tokio::test]
    async fn a_request_failure_before_listener_readiness_is_reported_and_stops_the_listener() {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind a test listener that will not receive this request");
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let listener_task = tokio::spawn(async move {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _) = accepted.expect("test listener accepts if unexpectedly connected");
                    let _ = ready_tx.send(Ok(()));
                    drop(stream);
                }
                _ = stop_rx => {}
            }
        });
        let client = reqwest::Client::new();
        let url =
            reqwest::Url::parse("http://127.0.0.1:0/v1/atm/messages").expect("valid loopback url");
        let request = HttpRequest {
            method: "POST".to_owned(),
            path: "/v1/atm/messages".to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let mut request_task = tokio::spawn(async move {
            with_test_deadline_expired(
                false,
                execute_reqwest_request(
                    &client,
                    url,
                    request,
                    RequestDeadline::after(Duration::ZERO),
                    None,
                ),
            )
            .await
        });

        let failure = listener_ready_or_request_failure(ready_rx, &mut request_task)
            .await
            .expect_err("request failure wins while listener readiness is still pending");
        let _ = stop_tx.send(());
        listener_task
            .await
            .expect("pending listener accept stops after the request fails");

        match failure {
            ReadinessFailure::Request(reason) => assert!(
                reason.contains("request failed before listener readiness")
                    && reason.contains("Connect"),
                "failure evidence should identify the pre-readiness connection error, got {reason}"
            ),
            ReadinessFailure::Listener(reason) => {
                panic!("listener failure should not mask request failure: {reason}");
            }
        }
    }

    #[tokio::test]
    async fn uds_and_loopback_connectors_share_one_write_translation() {
        for connector_kind in ["uds", "loopback"] {
            let connector = Arc::new(RecordingConnector::default());
            connector
                .responses
                .lock()
                .expect("responses")
                .push_back(Ok(sent_response()));
            let client = HttpRuntimeClient::new(connector.clone(), Duration::from_secs(1));

            let response = client
                .execute(ApiRequest::new(write_request()))
                .await
                .expect("shared client response");

            assert!(matches!(
                response.into_inner(),
                ResponseEnvelope::Send(SendResponseEnvelope::Sent(_))
            ));
            let requests = connector.requests.lock().expect("requests");
            assert_eq!(requests.len(), 1, "{connector_kind} connector");
            assert_eq!(requests[0].method, "POST", "{connector_kind} connector");
            assert_eq!(
                requests[0].path, "/v1/atm/messages",
                "{connector_kind} connector"
            );
            let request_id_header = requests[0]
                .headers
                .iter()
                .find(|header| header.starts_with("X-ATM-Request-Id: "))
                .expect("outbound requests carry their correlation request ID");
            assert!(
                request_id_header
                    .strip_prefix("X-ATM-Request-Id: ")
                    .expect("request ID header prefix")
                    .parse::<u64>()
                    .is_ok(),
                "{connector_kind} connector"
            );
            assert!(
                serde_json::from_slice::<atm_core::send::WriteRequest>(&requests[0].body).is_ok(),
                "{connector_kind} connector"
            );
        }
    }

    #[tokio::test]
    async fn caller_supplied_request_id_is_forwarded_without_reminting() {
        let connector = Arc::new(RecordingConnector::default());
        connector
            .responses
            .lock()
            .expect("responses")
            .push_back(Ok(sent_response()));
        let client = HttpRuntimeClient::new(connector.clone(), Duration::from_secs(1));
        let request = write_request();

        client
            .execute_envelope_with_deadline(
                request.clone(),
                request,
                RequestDeadline::after(Duration::from_secs(1)),
                Some(atm_core::protocol::RequestId::new(73).expect("non-zero request ID")),
            )
            .await
            .expect("caller-provided request ID is accepted");

        let requests = connector.requests.lock().expect("requests");
        assert!(
            requests[0]
                .headers
                .iter()
                .any(|header| header == "X-ATM-Request-Id: 73")
        );
    }

    #[tokio::test]
    async fn response_status_preserves_the_adr_032_error_body() {
        let connector = Arc::new(RecordingConnector::default());
        let expected = atm_error::atm_message_validation_failed_default("rejected by server");
        connector.responses.lock().expect("responses").push_back(Ok(
            axum::http::Response::builder()
                .status(400)
                .body(
                    serde_json::to_vec(&atm_error::ErrorWire::of(&expected)).expect("encode error"),
                )
                .expect("response"),
        ));
        let client = HttpRuntimeClient::new(connector, Duration::from_secs(1));

        let response = client
            .execute(ApiRequest::new(write_request()))
            .await
            .expect("typed error is a response");

        assert!(
            matches!(response.into_inner(), ResponseEnvelope::Error(error) if atm_error::ErrorWire::of(&error) == atm_error::ErrorWire::of(&expected))
        );
    }

    #[tokio::test]
    async fn malformed_response_body_uses_the_existing_protocol_error() {
        let connector = Arc::new(RecordingConnector::default());
        connector.responses.lock().expect("responses").push_back(Ok(
            axum::http::Response::builder()
                .status(201)
                .body(b"not a response envelope".to_vec())
                .expect("response"),
        ));
        let client = HttpRuntimeClient::new(connector, Duration::from_secs(1));

        let error = client
            .execute(ApiRequest::new(write_request()))
            .await
            .expect_err("malformed response must not be accepted");

        assert_eq!(error.code(), atm_error::ATM_MESSAGE_VALIDATION_FAILED);
    }

    #[tokio::test]
    async fn every_named_client_failure_has_stable_code_and_recovery_context() {
        for (cause, failure, code, recovery_fragment) in [
            (
                "connect/refusal/network reachability",
                HttpRuntimeClientFailure::Connect("connection refused".to_owned()),
                atm_error::ATM_DAEMON_UNAVAILABLE,
                "connect",
            ),
            (
                "request write",
                HttpRuntimeClientFailure::RequestWrite("broken pipe".to_owned()),
                atm_error::ATM_DAEMON_MAY_HAVE_EXECUTED,
                "confirm",
            ),
            (
                "direct peer connect",
                HttpRuntimeClientFailure::PeerConnect {
                    target: "peer.example.test:43101".to_owned(),
                    cause: "DNS lookup failed".to_owned(),
                },
                atm_error::REMOTE_DELIVERY_UNCONFIRMED,
                "direct peer",
            ),
            (
                "cancellation",
                HttpRuntimeClientFailure::Cancelled,
                atm_error::ATM_WAIT_TIMEOUT,
                "cancelled",
            ),
            (
                "direct peer connect timeout",
                HttpRuntimeClientFailure::PeerConnectTimeout {
                    target: "peer.example.test:43101".to_owned(),
                    cause: "request budget elapsed".to_owned(),
                },
                atm_error::REMOTE_DELIVERY_UNCONFIRMED,
                "direct peer",
            ),
        ] {
            let connector = Arc::new(RecordingConnector::default());
            connector
                .responses
                .lock()
                .expect("responses")
                .push_back(Err(failure));
            let client = HttpRuntimeClient::new(connector, Duration::from_secs(1));

            let error = client
                .execute(ApiRequest::new(write_request()))
                .await
                .expect_err(cause);

            assert_eq!(error.code(), code, "{cause}");
            assert!(
                atm_error::render(&error).contains(recovery_fragment),
                "{cause}: {error}"
            );
        }
    }

    #[tokio::test]
    async fn direct_connector_failure_performs_exactly_one_exchange_without_follow_up() {
        let connector = Arc::new(RecordingConnector::default());
        connector
            .responses
            .lock()
            .expect("responses")
            .push_back(Err(HttpRuntimeClientFailure::Connect(
                "connection refused".to_owned(),
            )));
        let client = HttpRuntimeClient::new(Arc::clone(&connector), Duration::from_secs(1));

        let error = client
            .execute(ApiRequest::new(write_request()))
            .await
            .expect_err("a direct connection failure must reach the caller");

        assert_eq!(error.code(), atm_error::ATM_DAEMON_UNAVAILABLE);
        assert_eq!(
            connector.requests.lock().expect("requests").len(),
            1,
            "a failed direct delivery performs exactly one exchange and starts no follow-up work"
        );
    }

    #[test]
    fn direct_peer_connection_failure_names_the_remote_authority() {
        let error = direct_peer_connection_failure(
            "rand-m5:43101",
            HttpRuntimeClientFailure::Connect("DNS lookup failed".to_owned()),
        )
        .into_atm_error();

        assert_eq!(error.code(), atm_error::REMOTE_DELIVERY_UNCONFIRMED);
        assert!(
            atm_error::render(&error)
                .starts_with("HTTP client could not connect to direct peer `rand-m5:43101`"),
            "the direct peer authority is shown before recovery guidance"
        );
        assert!(
            !atm_error::render(&error).contains("configured daemon endpoint"),
            "a host-qualified send must not claim the local daemon failed"
        );
        assert!(
            !atm_error::render(&error).contains("restore the single local daemon"),
            "the recovery action must not direct the caller to repair a healthy local daemon"
        );
        assert_eq!(
            atm_error::ErrorWire::of(&error).cause.as_deref(),
            Some("DNS lookup failed")
        );
        assert!(
            atm_error::render(&error).contains("`rand-m5:43101`: DNS lookup failed"),
            "the connect diagnosis survives HTTP cause redaction via the message: {}",
            atm_error::render(&error)
        );
    }

    #[test]
    fn direct_peer_write_failure_is_remote_uncertainty_not_local_daemon_failure() {
        let error = direct_peer_connection_failure(
            "rand-m5:43101",
            HttpRuntimeClientFailure::RequestWrite("connection reset after write".to_owned()),
        )
        .into_atm_error();

        assert_eq!(error.code(), atm_error::REMOTE_DELIVERY_UNCONFIRMED);
        assert!(atm_error::render(&error).contains("confirm acceptance"));
        assert_eq!(
            atm_error::ErrorWire::of(&error).cause.as_deref(),
            Some("connection reset after write")
        );
    }

    #[test]
    fn direct_peer_post_send_timeout_is_remote_uncertainty() {
        let error =
            direct_peer_connection_failure("rand-m5:43101", HttpRuntimeClientFailure::Timeout)
                .into_atm_error();

        assert_eq!(error.code(), atm_error::REMOTE_DELIVERY_UNCONFIRMED);
        assert!(atm_error::render(&error).contains("rand-m5:43101"));
        assert!(atm_error::render(&error).contains("confirm acceptance"));
    }

    #[test]
    fn local_post_send_timeout_is_daemon_uncertainty() {
        let error = local_request_timeout_failure("loopback endpoint").into_atm_error();

        assert_eq!(error.code(), atm_error::ATM_DAEMON_MAY_HAVE_EXECUTED);
        assert!(atm_error::render(&error).contains("could not confirm"));
    }

    #[tokio::test(start_paused = true)]
    async fn request_deadline_bounds_the_connector_once() {
        struct WaitingConnector;
        #[async_trait]
        impl HttpRuntimeConnector for WaitingConnector {
            fn connection_target(&self) -> String {
                "deliberately waiting test connector".to_owned()
            }

            async fn exchange(
                &self,
                _request: HttpRequest,
                _deadline: RequestDeadline,
            ) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
                std::future::pending::<()>().await;
                unreachable!("deadline must cancel the connector")
            }
        }

        let client = HttpRuntimeClient::new(Arc::new(WaitingConnector), Duration::from_millis(1));
        let task =
            tokio::spawn(async move { client.execute(ApiRequest::new(write_request())).await });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(1)).await;
        let error = task
            .await
            .expect("timeout task completes")
            .expect_err("request must time out");
        assert_eq!(error.code(), atm_error::ATM_WAIT_TIMEOUT);
        assert!(atm_error::render(&error).contains("request budget"));
    }

    #[test]
    fn direct_peer_deadline_is_reported_as_a_connect_failure() {
        let connector = DirectPeerTcpConnector::new(
            shared_direct_peer_client().expect("shared peer client"),
            "unresolvable.example".parse().expect("valid host syntax"),
            NonZeroU16::new(43_101).expect("non-zero port"),
        );
        let error = connector.deadline_elapsed().into_atm_error();

        assert_eq!(error.code(), atm_error::REMOTE_DELIVERY_UNCONFIRMED);
        assert!(
            atm_error::render(&error)
                .starts_with("HTTP client could not connect to direct peer `unresolvable.example:43101` before its request budget elapsed")
        );
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .as_deref()
                .is_some_and(|cause| cause.contains("unresolvable.example")),
            "the configured peer authority is retained for recovery"
        );
    }
}
