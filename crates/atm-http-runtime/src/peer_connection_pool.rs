//! Daemon-owned reuse for authenticated outbound peer HTTP/1 connections.
//!
//! This module is deliberately TLS-opaque. It accepts only the established
//! stream supplied by [`crate::PeerStreamAdapter`] and retains completed
//! HTTP/1 handshakes, never raw pre-handshake streams.

use std::collections::HashMap;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use atm_core::api::{HttpRequest, RequestDeadline};
use atm_core::types::HostName;
use axum::body::Body;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::PeerStreamAdapter;
use crate::client::{
    HttpRuntimeClientFailure, direct_peer_authority, direct_peer_connection_failure,
    execute_opaque_peer_request_with_sender, peer_connect_deadline_failure,
};
use crate::peer_dial::{DIAL_REPORT_GRACE, PeerAddressCache, resolve_peer_addresses};

const DRIVER_ABORT_GRACE: Duration = Duration::from_millis(100);

/// Fixed operational bounds for daemon-owned authenticated peer connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerPoolConfig {
    pub max_per_peer: usize,
    pub max_pooled_total: usize,
    pub idle_timeout: Duration,
    /// How long one resolved address set is reused before the peer name is
    /// looked up again. This bounds only how long a *working* address is
    /// trusted without re-asking the resolver; an address change is followed
    /// immediately regardless, because an entry that fails to dial is dropped
    /// and the name is resolved again inside the same request.
    pub address_cache_ttl: Duration,
}

impl Default for PeerPoolConfig {
    fn default() -> Self {
        Self {
            max_per_peer: 4,
            max_pooled_total: 32,
            idle_timeout: Duration::from_secs(60),
            address_cache_ttl: Duration::from_secs(5 * 60),
        }
    }
}

/// Bounded pool keyed by configured peer authority, never a resolved IP.
#[derive(Clone)]
pub struct PeerConnectionPool {
    shared: Arc<PoolShared>,
}

struct PoolShared {
    config: PeerPoolConfig,
    adapter: Arc<dyn PeerStreamAdapter>,
    state: Mutex<PoolState>,
    addresses: PeerAddressCache,
    eviction_task: Mutex<Option<JoinHandle<()>>>,
    eviction_wake: Arc<tokio::sync::Notify>,
    eviction_shutdown: tokio::sync::watch::Sender<bool>,
    #[cfg(test)]
    completed_drivers: Arc<AtomicUsize>,
    #[cfg(test)]
    driver_signal: Arc<tokio::sync::Notify>,
    #[cfg(test)]
    eviction_signal: tokio::sync::Notify,
    #[cfg(test)]
    eviction_armed: tokio::sync::Notify,
}

#[derive(Default)]
struct PoolState {
    idle: HashMap<HostName, Vec<IdlePeerConnection>>,
    reservations_by_peer: HashMap<HostName, usize>,
    pooled_total: usize,
}

struct IdlePeerConnection {
    sender: http1::SendRequest<Body>,
    driver: JoinHandle<()>,
    idle_since: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectionOrigin {
    Pooled,
    Overflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuardHealth {
    Unused,
    Healthy,
    Failed,
}

/// RAII lease. Callers can issue one request through the lease but never gain
/// direct access to the sender, so a failed exchange cannot return to idle.
pub(crate) struct PooledPeerConnection {
    peer: HostName,
    authority: String,
    origin: ConnectionOrigin,
    sender: Option<http1::SendRequest<Body>>,
    driver: Option<JoinHandle<()>>,
    health: GuardHealth,
    pool: Weak<PoolShared>,
}

impl PeerConnectionPool {
    #[must_use]
    pub fn new(config: PeerPoolConfig, adapter: Arc<dyn PeerStreamAdapter>) -> Self {
        let mut config = config;
        let defaults = PeerPoolConfig::default();
        if config.max_per_peer == 0 {
            tracing::warn!(
                field = "max_per_peer",
                "zero peer pool setting; using default"
            );
            config.max_per_peer = defaults.max_per_peer;
        }
        if config.max_pooled_total == 0 {
            tracing::warn!(
                field = "max_pooled_total",
                "zero peer pool setting; using default"
            );
            config.max_pooled_total = defaults.max_pooled_total;
        }
        if config.idle_timeout.is_zero() {
            tracing::warn!(
                field = "idle_timeout",
                "zero peer pool setting; using default"
            );
            config.idle_timeout = defaults.idle_timeout;
        }
        if config.address_cache_ttl.is_zero() {
            tracing::warn!(
                field = "address_cache_ttl",
                "zero peer pool setting; using default"
            );
            config.address_cache_ttl = defaults.address_cache_ttl;
        }
        let (eviction_shutdown, _) = tokio::sync::watch::channel(false);
        let shared = Arc::new(PoolShared {
            config,
            adapter,
            state: Mutex::new(PoolState::default()),
            addresses: PeerAddressCache::new(config.address_cache_ttl),
            eviction_task: Mutex::new(None),
            eviction_wake: Arc::new(tokio::sync::Notify::new()),
            eviction_shutdown,
            #[cfg(test)]
            completed_drivers: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            driver_signal: Arc::new(tokio::sync::Notify::new()),
            #[cfg(test)]
            eviction_signal: tokio::sync::Notify::new(),
            #[cfg(test)]
            eviction_armed: tokio::sync::Notify::new(),
        });
        spawn_idle_eviction_task(&shared);
        Self { shared }
    }

    pub(crate) async fn acquire(
        &self,
        peer: &HostName,
        port: NonZeroU16,
        deadline: RequestDeadline,
    ) -> Result<PooledPeerConnection, HttpRuntimeClientFailure> {
        let authority = direct_peer_authority(peer, port);
        let (idle, expired) = {
            let mut state = self.shared.state.lock().expect("peer pool state");
            let expired = take_expired_idle(&mut state, peer, self.shared.config.idle_timeout);
            let idle = state.idle.get_mut(peer).and_then(Vec::pop);
            (idle, expired)
        };
        drop(expired);

        if let Some(mut idle) = idle {
            let connection_target = format!("direct peer `{authority}`");
            let ready = if idle.sender.is_closed() {
                false
            } else {
                let remaining = crate::peer_dial::remaining(deadline);
                let remaining = remaining.ok_or_else(|| {
                    self.shared.release_reservation(peer);
                    peer_connect_deadline_failure(&authority, &connection_target)
                })?;
                match tokio::time::timeout(remaining, idle.sender.ready()).await {
                    Ok(Ok(())) => true,
                    Ok(Err(_)) => false,
                    Err(_) => {
                        self.shared.release_reservation(peer);
                        return Err(peer_connect_deadline_failure(
                            &authority,
                            &connection_target,
                        ));
                    }
                }
            };
            if ready {
                tracing::debug!(%peer, %authority, "reusing pooled opaque peer connection");
                return Ok(PooledPeerConnection {
                    peer: peer.clone(),
                    authority,
                    origin: ConnectionOrigin::Pooled,
                    sender: Some(idle.sender),
                    driver: Some(idle.driver),
                    health: GuardHealth::Unused,
                    pool: Arc::downgrade(&self.shared),
                });
            }
            drop(idle);
            // A stale entry keeps its reservation while being replaced. A
            // failed replacement releases it before surfacing the error.
            return self
                .acquire_fresh(peer, port, deadline, authority, ConnectionOrigin::Pooled)
                .await;
        }

        let origin = self.shared.reserve_or_overflow(peer);
        tracing::debug!(%peer, %authority, ?origin, "opening opaque peer connection");
        self.acquire_fresh(peer, port, deadline, authority, origin)
            .await
    }

    async fn acquire_fresh(
        &self,
        peer: &HostName,
        port: NonZeroU16,
        deadline: RequestDeadline,
        authority: String,
        origin: ConnectionOrigin,
    ) -> Result<PooledPeerConnection, HttpRuntimeClientFailure> {
        match self.open(peer, port, deadline, &authority).await {
            Ok((sender, driver)) => Ok(PooledPeerConnection {
                peer: peer.clone(),
                authority,
                origin,
                sender: Some(sender),
                driver: Some(driver),
                health: GuardHealth::Unused,
                pool: Arc::downgrade(&self.shared),
            }),
            Err(error) => {
                if origin == ConnectionOrigin::Pooled {
                    self.shared.release_reservation(peer);
                }
                Err(error)
            }
        }
    }

    async fn open(
        &self,
        peer: &HostName,
        port: NonZeroU16,
        deadline: RequestDeadline,
        authority: &str,
    ) -> Result<(http1::SendRequest<Body>, JoinHandle<()>), HttpRuntimeClientFailure> {
        let target = format!("direct peer `{authority}`");
        let connect_timeout = || peer_connect_deadline_failure(authority, &target);
        let stream = self
            .dial_transport(peer, port, deadline, authority, &connect_timeout)
            .await?;
        let remaining = crate::peer_dial::remaining(deadline);
        let remaining = remaining.ok_or_else(connect_timeout)?;
        let stream = tokio::time::timeout(remaining, self.shared.adapter.connect(stream, peer))
            .await
            .map_err(|_| connect_timeout())?
            .map_err(|error| {
                let cause = error.to_string();
                tracing::warn!(
                    %peer,
                    %authority,
                    %cause,
                    "direct peer stream adapter rejected the connection"
                );
                HttpRuntimeClientFailure::PeerConnect {
                    target: authority.to_owned(),
                    cause,
                }
            })?;
        let remaining = crate::peer_dial::remaining(deadline);
        let remaining = remaining.ok_or_else(connect_timeout)?;
        let (sender, connection) = tokio::time::timeout(
            remaining,
            http1::handshake(TokioIo::new(stream)),
        )
        .await
        .map_err(|_| connect_timeout())?
        .map_err(|source| {
            let cause = source.to_string();
            tracing::warn!(%peer, %authority, %cause, "direct peer HTTP/1 handshake failed");
            HttpRuntimeClientFailure::Connect(cause)
        })?;
        #[cfg(test)]
        let completed_drivers = Arc::clone(&self.shared.completed_drivers);
        #[cfg(test)]
        let driver_signal = Arc::clone(&self.shared.driver_signal);
        let driver = tokio::spawn(async move {
            if let Err(error) = connection.await {
                tracing::debug!(%error, "pooled opaque peer HTTP client connection ended");
            }
            #[cfg(test)]
            {
                completed_drivers.fetch_add(1, Ordering::SeqCst);
                driver_signal.notify_one();
            }
        });
        Ok((sender, driver))
    }

    /// Resolves and dials the peer through the ADR-060 seam (`peer_dial`).
    async fn dial_transport(
        &self,
        peer: &HostName,
        port: NonZeroU16,
        deadline: RequestDeadline,
        authority: &str,
        connect_timeout: &(dyn Fn() -> HttpRuntimeClientFailure + Sync),
    ) -> Result<TcpStream, HttpRuntimeClientFailure> {
        let remaining = crate::peer_dial::remaining(deadline);
        let remaining = remaining.ok_or_else(connect_timeout)?;
        // The caller's own request timeout fires exactly at `deadline`, so the
        // dial loop is bounded slightly *inside* the budget: it finishes, and
        // reports its per-address diagnosis, before any bare timeout can win
        // the race. The outer guard here is only a backstop at the budget.
        let dial_budget = remaining
            .checked_sub(DIAL_REPORT_GRACE)
            .filter(|reserved| !reserved.is_zero())
            .unwrap_or(remaining);
        let dial_deadline = crate::peer_dial::after(dial_budget);
        let result = async {
            #[cfg(test)]
            if crate::peer_dial::SCRIPTED_PEER_DIAL
                .try_with(|()| ())
                .is_ok()
            {
                return self
                    .scripted_stalled_dial(peer, port, dial_deadline, remaining)
                    .await;
            }
            tokio::time::timeout(
                remaining,
                self.shared.addresses.connect(
                    peer,
                    port,
                    dial_deadline,
                    resolve_peer_addresses,
                    TcpStream::connect,
                ),
            )
            .await
        }
        .await;
        result
            .map_err(|_| {
                tracing::warn!(
                    %peer,
                    %authority,
                    "direct peer TCP connect exhausted the request budget"
                );
                connect_timeout()
            })?
            .map_err(|cause| {
                tracing::warn!(%peer, %authority, %cause, "direct peer TCP connect failed");
                HttpRuntimeClientFailure::PeerConnect {
                    target: authority.to_owned(),
                    cause,
                }
            })
    }

    #[cfg(test)]
    async fn scripted_stalled_dial(
        &self,
        peer: &HostName,
        port: NonZeroU16,
        deadline: RequestDeadline,
        remaining: std::time::Duration,
    ) -> Result<Result<TcpStream, String>, tokio::time::error::Elapsed> {
        tokio::time::timeout(
            remaining,
            self.shared.addresses.connect(
                peer,
                port,
                deadline,
                |_peer, port| async move {
                    Ok(vec![std::net::SocketAddr::from((
                        [192, 0, 2, 1],
                        port.get(),
                    ))])
                },
                |_address| std::future::pending::<std::io::Result<TcpStream>>(),
            ),
        )
        .await
    }

    #[cfg(test)]
    pub(crate) fn pooled_count(&self) -> usize {
        self.shared
            .state
            .lock()
            .expect("peer pool state")
            .pooled_total
    }

    #[cfg(test)]
    pub(crate) fn evict_idle_now(&self) {
        self.shared.evict_expired();
    }

    /// Closes retained senders and waits only a bounded interval for their
    /// connection drivers. Daemon shutdown invokes this after request drain;
    /// guard `Drop` stays synchronous and never waits for a task.
    pub(crate) async fn shutdown(&self, deadline: Duration) {
        let (idle, eviction_task) = {
            let mut state = self.shared.state.lock().expect("peer pool state");
            let idle = std::mem::take(&mut state.idle)
                .into_values()
                .flatten()
                .collect::<Vec<_>>();
            state.reservations_by_peer.clear();
            state.pooled_total = 0;
            let eviction_task = self
                .shared
                .eviction_task
                .lock()
                .expect("peer pool eviction task")
                .take();
            (idle, eviction_task)
        };
        let shutdown_deadline = Instant::now() + deadline;
        if let Some(task) = eviction_task {
            self.shared.eviction_shutdown.send_replace(true);
            drain_driver(task, shutdown_deadline).await;
        }
        for connection in idle {
            drop(connection.sender);
            drain_driver(connection.driver, shutdown_deadline).await;
        }
    }

    #[cfg(test)]
    pub(crate) fn completed_driver_count(&self) -> usize {
        self.shared.completed_drivers.load(Ordering::SeqCst)
    }
}

impl PooledPeerConnection {
    pub(crate) async fn exchange(
        &mut self,
        request: HttpRequest,
        deadline: RequestDeadline,
    ) -> Result<axum::http::Response<Vec<u8>>, HttpRuntimeClientFailure> {
        let sender = self.sender.as_mut().expect("pool guard owns sender");
        let result = execute_opaque_peer_request_with_sender(sender, request, deadline)
            .await
            .map_err(|failure| direct_peer_connection_failure(&self.authority, failure));
        self.health = if result.is_ok() {
            GuardHealth::Healthy
        } else {
            GuardHealth::Failed
        };
        result
    }
}

impl Drop for PooledPeerConnection {
    fn drop(&mut self) {
        let Some(sender) = self.sender.take() else {
            return;
        };
        let Some(driver) = self.driver.take() else {
            return;
        };
        let Some(pool) = self.pool.upgrade() else {
            drop((sender, driver));
            return;
        };
        if self.origin == ConnectionOrigin::Pooled && self.health == GuardHealth::Healthy {
            let mut state = pool.state.lock().expect("peer pool state");
            let was_empty = state.idle.values().all(Vec::is_empty);
            state
                .idle
                .entry(self.peer.clone())
                .or_default()
                .push(IdlePeerConnection {
                    sender,
                    driver,
                    idle_since: Instant::now(),
                });
            drop(state);
            if was_empty {
                pool.eviction_wake.notify_one();
            }
            return;
        }
        if self.origin == ConnectionOrigin::Pooled {
            pool.release_reservation(&self.peer);
        }
        drop((sender, driver));
    }
}

impl PoolShared {
    fn reserve_or_overflow(&self, peer: &HostName) -> ConnectionOrigin {
        let mut state = self.state.lock().expect("peer pool state");
        let per_peer = state
            .reservations_by_peer
            .get(peer)
            .copied()
            .unwrap_or_default();
        if per_peer >= self.config.max_per_peer
            || state.pooled_total >= self.config.max_pooled_total
        {
            return ConnectionOrigin::Overflow;
        }
        state.pooled_total += 1;
        state
            .reservations_by_peer
            .insert(peer.clone(), per_peer + 1);
        ConnectionOrigin::Pooled
    }

    fn release_reservation(&self, peer: &HostName) {
        let mut state = self.state.lock().expect("peer pool state");
        release_reservations(&mut state, peer, 1);
    }

    fn evict_expired(&self) {
        let mut expired = Vec::new();
        {
            let mut state = self.state.lock().expect("peer pool state");
            let peers = state.idle.keys().cloned().collect::<Vec<_>>();
            for peer in peers {
                expired.extend(take_expired_idle(
                    &mut state,
                    &peer,
                    self.config.idle_timeout,
                ));
            }
        }
        drop(expired);
    }
}

fn release_reservations(state: &mut PoolState, peer: &HostName, count: usize) {
    let per_peer = state
        .reservations_by_peer
        .get_mut(peer)
        .expect("pooled reservation exists before release");
    *per_peer -= count;
    if *per_peer == 0 {
        state.reservations_by_peer.remove(peer);
    }
    state.pooled_total -= count;
}

fn take_expired_idle(
    state: &mut PoolState,
    peer: &HostName,
    idle_timeout: Duration,
) -> Vec<IdlePeerConnection> {
    let now = Instant::now();
    let mut expired = Vec::new();
    if let Some(entries) = state.idle.get_mut(peer) {
        let mut retained = Vec::with_capacity(entries.len());
        for entry in entries.drain(..) {
            if now.duration_since(entry.idle_since) >= idle_timeout {
                expired.push(entry);
            } else {
                retained.push(entry);
            }
        }
        *entries = retained;
    }
    if state.idle.get(peer).is_some_and(Vec::is_empty) {
        state.idle.remove(peer);
    }
    if !expired.is_empty() {
        release_reservations(state, peer, expired.len());
    }
    expired
}

#[sc_lint_attributes::sc_lint(allow(SCB-RUNTIME-005), reason = "Idle expiry uses an awaited Tokio timer and a shutdown signal as allowed by ADR-070.")]
fn spawn_idle_eviction_task(shared: &Arc<PoolShared>) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let weak = Arc::downgrade(shared);
    let wake = Arc::clone(&shared.eviction_wake);
    let mut shutdown = shared.eviction_shutdown.subscribe();
    let task = handle.spawn(async move {
        loop {
            let Some(pool) = weak.upgrade() else {
                return;
            };
            let expiry = {
                let state = pool.state.lock().expect("peer pool state");
                state
                    .idle
                    .values()
                    .flatten()
                    .map(|entry| entry.idle_since + pool.config.idle_timeout)
                    .min()
            };
            #[cfg(test)]
            if expiry.is_some() {
                pool.eviction_armed.notify_one();
            }
            drop(pool);
            tokio::select! {
                _ = shutdown.changed() => return,
                _ = wake.notified() => {},
                _ = async {
                    match expiry {
                        Some(expiry) => tokio::time::sleep_until(expiry).await,
                        None => std::future::pending().await,
                    }
                } => {
                    let Some(pool) = weak.upgrade() else { return; };
                    pool.evict_expired();
                    #[cfg(test)]
                    pool.eviction_signal.notify_one();
                }
            }
        }
    });
    *shared
        .eviction_task
        .lock()
        .expect("peer pool eviction task") = Some(task);
}

async fn drain_driver(mut driver: JoinHandle<()>, shutdown_deadline: Instant) {
    let completed = match shutdown_deadline.checked_duration_since(Instant::now()) {
        Some(remaining) => tokio::time::timeout(remaining, &mut driver).await.is_ok(),
        None => false,
    };
    if !completed {
        driver.abort();
        let _ = tokio::time::timeout(DRIVER_ABORT_GRACE, &mut driver).await;
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use axum::Router;
    use axum::http::{StatusCode, header};
    use axum::routing::post;
    use tokio::net::TcpListener;
    use tokio::sync::watch;

    use super::{PeerConnectionPool, PeerPoolConfig};
    use crate::http1_server::serve_connection;
    use crate::{AcceptedPeerStream, EstablishedPeerStream, PeerStreamAdapter, PeerStreamFuture};

    #[derive(Default)]
    struct CountingPassthroughAdapter {
        connects: AtomicUsize,
    }

    impl PeerStreamAdapter for CountingPassthroughAdapter {
        fn connect<'a>(
            &'a self,
            stream: tokio::net::TcpStream,
            _peer: &'a atm_core::types::HostName,
        ) -> PeerStreamFuture<'a, EstablishedPeerStream> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(Box::new(stream) as EstablishedPeerStream) })
        }

        fn accept<'a>(
            &'a self,
            _stream: tokio::net::TcpStream,
        ) -> PeerStreamFuture<'a, AcceptedPeerStream> {
            Box::pin(async { Err(atm_error::atm_config_parse_failed("test accepts no peers")) })
        }
    }

    async fn start_keep_alive_peer() -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("test listener binds");
        let port = listener.local_addr().expect("listener address").port();
        tokio::spawn(async move {
            let router = Router::new().route(
                "/v1/atm/messages",
                post(|| async { Result::<_, Infallible>::Ok(StatusCode::CREATED) }),
            );
            loop {
                let (stream, _) = listener.accept().await.expect("peer accepts connection");
                let router = router.clone();
                let (shutdown_tx, shutdown_rx) = watch::channel(());
                tokio::spawn(async move {
                    let _shutdown_tx = shutdown_tx;
                    let _ = serve_connection(
                        hyper_util::rt::TokioIo::new(stream),
                        router,
                        std::time::Duration::from_secs(30),
                        shutdown_rx,
                    )
                    .await;
                });
            }
        });
        port
    }

    async fn start_close_after_response_peer() -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("test listener binds");
        let port = listener.local_addr().expect("listener address").port();
        tokio::spawn(async move {
            let router = Router::new().route(
                "/v1/atm/messages",
                post(|| async { ([(header::CONNECTION, "close")], StatusCode::CREATED) }),
            );
            loop {
                let (stream, _) = listener.accept().await.expect("peer accepts connection");
                let router = router.clone();
                let (shutdown_tx, shutdown_rx) = watch::channel(());
                tokio::spawn(async move {
                    let _shutdown_tx = shutdown_tx;
                    let _ = serve_connection(
                        hyper_util::rt::TokioIo::new(stream),
                        router,
                        std::time::Duration::from_secs(30),
                        shutdown_rx,
                    )
                    .await;
                });
            }
        });
        port
    }

    async fn start_drop_peer() -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("test listener binds");
        let port = listener.local_addr().expect("listener address").port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_for_task = Arc::clone(&accepted);
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.expect("peer accepts connection");
                accepted_for_task.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        (port, accepted)
    }

    async fn start_close_peer_with_listener_shutdown() -> (
        u16,
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    ) {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("test listener binds");
        let port = listener.local_addr().expect("listener address").port();
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel();
        let (stopped_tx, stopped_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let router = Router::new().route(
                "/v1/atm/messages",
                post(|| async { ([(header::CONNECTION, "close")], StatusCode::CREATED) }),
            );
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let (stream, _) = accepted.expect("peer accepts connection");
                        let router = router.clone();
                        let (connection_shutdown_tx, connection_shutdown_rx) = watch::channel(());
                        tokio::spawn(async move {
                            let _connection_shutdown_tx = connection_shutdown_tx;
                            let _ = serve_connection(
                                hyper_util::rt::TokioIo::new(stream),
                                router,
                                std::time::Duration::from_secs(30),
                                connection_shutdown_rx,
                            )
                            .await;
                        });
                    }
                }
            }
            let _ = stopped_tx.send(());
        });
        (port, shutdown_tx, stopped_rx)
    }

    fn request() -> atm_core::api::HttpRequest {
        atm_core::api::HttpRequest {
            method: "POST".to_owned(),
            path: "/v1/atm/messages".to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    struct PausedClockGuard(Option<tokio::sync::oneshot::Sender<()>>);
    impl Drop for PausedClockGuard {
        fn drop(&mut self) {
            crate::peer_dial::set_test_virtual_time(false);
            self.0.take();
        }
    }
    async fn hold_paused_clock() -> PausedClockGuard {
        crate::peer_dial::set_test_virtual_time(true);
        let (release, hold) = tokio::sync::oneshot::channel::<()>();
        let (started, ready) = tokio::sync::oneshot::channel();
        tokio::task::spawn_blocking(move || {
            started.send(()).expect("clock guard started");
            let _ = hold.blocking_recv();
        });
        ready.await.expect("clock guard ready");
        PausedClockGuard(Some(release))
    }
    fn test_deadline(duration: std::time::Duration) -> atm_core::api::RequestDeadline {
        crate::peer_dial::test_after_at(tokio::time::Instant::now().into_std(), duration)
    }

    async fn insert_idle_connection(pool: &PeerConnectionPool) -> tokio::io::DuplexStream {
        let peer: atm_core::types::HostName = "127.0.0.1".parse().expect("peer authority");
        let (client, server) = tokio::io::duplex(1024);
        let (sender, connection) = tokio::time::timeout(
            Duration::from_secs(1),
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(client)),
        )
        .await
        .expect("handshake deadline")
        .expect("handshake");
        let driver = tokio::spawn(async move { drop(connection) });
        {
            let mut state = pool.shared.state.lock().expect("peer pool state");
            state.pooled_total = 1;
            state.reservations_by_peer.insert(peer.clone(), 1);
        }
        drop(super::PooledPeerConnection {
            peer,
            authority: "127.0.0.1".into(),
            origin: super::ConnectionOrigin::Pooled,
            sender: Some(sender),
            driver: Some(driver),
            health: super::GuardHealth::Healthy,
            pool: Arc::downgrade(&pool.shared),
        });
        server
    }

    #[tokio::test(start_paused = true)]
    async fn eviction_wakes_for_new_idle_connection_at_its_expiry() {
        let pool = PeerConnectionPool::new(
            PeerPoolConfig {
                idle_timeout: Duration::from_secs(10),
                ..PeerPoolConfig::default()
            },
            Arc::new(CountingPassthroughAdapter::default()),
        );
        let _server = tokio::time::timeout(Duration::from_secs(1), insert_idle_connection(&pool))
            .await
            .expect("idle connection setup");
        tokio::time::timeout(
            Duration::from_secs(1),
            pool.shared.eviction_armed.notified(),
        )
        .await
        .expect("eviction timer armed");
        let mut evicted = Box::pin(pool.shared.eviction_signal.notified());
        evicted.as_mut().enable();
        tokio::time::timeout(
            Duration::from_secs(20),
            tokio::time::advance(Duration::from_secs(9)),
        )
        .await
        .expect("advance before expiry");
        assert_eq!(pool.pooled_count(), 1);
        tokio::time::timeout(
            Duration::from_secs(20),
            tokio::time::advance(Duration::from_secs(1)),
        )
        .await
        .expect("advance to expiry");
        tokio::time::timeout(Duration::from_secs(1), &mut evicted)
            .await
            .expect("idle connection evicted");
        assert_eq!(pool.pooled_count(), 0);
        tokio::time::timeout(
            Duration::from_secs(1),
            pool.shutdown(Duration::from_secs(1)),
        )
        .await
        .expect("shutdown");
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_wakes_eviction_without_advancing_to_expiry() {
        let pool = PeerConnectionPool::new(
            PeerPoolConfig {
                idle_timeout: Duration::from_secs(60),
                ..PeerPoolConfig::default()
            },
            Arc::new(CountingPassthroughAdapter::default()),
        );
        let server = tokio::time::timeout(Duration::from_secs(1), insert_idle_connection(&pool))
            .await
            .expect("idle connection setup");
        tokio::time::timeout(
            Duration::from_secs(1),
            pool.shared.eviction_armed.notified(),
        )
        .await
        .expect("eviction timer armed");
        drop(server);
        let before = tokio::time::Instant::now();
        tokio::time::timeout(
            Duration::from_secs(1),
            pool.shutdown(Duration::from_secs(1)),
        )
        .await
        .expect("shutdown");
        assert_eq!(tokio::time::Instant::now(), before);
    }

    async fn complete_one_request(connection: &mut super::PooledPeerConnection) {
        let response = connection
            .exchange(request(), test_deadline(std::time::Duration::from_secs(1)))
            .await
            .expect("peer request succeeds");
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    async fn assert_driver_completions(pool: &PeerConnectionPool, minimum: usize) {
        loop {
            let mut notified = Box::pin(pool.shared.driver_signal.notified());
            notified.as_mut().enable();
            if pool.completed_driver_count() >= minimum {
                return;
            }
            notified.await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn sequential_writes_reuse_one_authenticated_http1_connection() {
        let _clock_guard = hold_paused_clock().await;
        let port = start_keep_alive_peer().await;
        let adapter = std::sync::Arc::new(CountingPassthroughAdapter::default());
        let pool = PeerConnectionPool::new(PeerPoolConfig::default(), adapter.clone());
        let peer = "127.0.0.1".parse().expect("peer authority");

        for _ in 0..3 {
            let mut connection = pool
                .acquire(
                    &peer,
                    std::num::NonZeroU16::new(port).expect("non-zero test port"),
                    test_deadline(std::time::Duration::from_secs(1)),
                )
                .await
                .expect("pool acquires peer connection");
            complete_one_request(&mut connection).await;
        }

        assert_eq!(adapter.connects.load(Ordering::SeqCst), 1);
        assert_eq!(pool.pooled_count(), 1);
        let completed_before_shutdown = pool.completed_driver_count();
        pool.shutdown(std::time::Duration::from_secs(1)).await;
        assert_eq!(pool.pooled_count(), 0);
        assert_driver_completions(&pool, completed_before_shutdown + 1).await;
    }

    #[tokio::test(start_paused = true)]
    async fn pool_never_reuses_a_connection_across_configured_authorities() {
        let _clock_guard = hold_paused_clock().await;
        let port = start_keep_alive_peer().await;
        let adapter = std::sync::Arc::new(CountingPassthroughAdapter::default());
        let pool = PeerConnectionPool::new(PeerPoolConfig::default(), adapter.clone());
        let localhost = "localhost".parse().expect("peer authority");
        pool.shared.addresses.store(
            &localhost,
            std::num::NonZeroU16::new(port).expect("non-zero test port"),
            crate::peer_dial::order_connect_candidates([std::net::SocketAddr::from((
                [127, 0, 0, 1],
                port,
            ))]),
        );
        for peer in ["127.0.0.1", "localhost"] {
            let peer = peer.parse().expect("peer authority");
            let mut connection = pool
                .acquire(
                    &peer,
                    std::num::NonZeroU16::new(port).expect("non-zero test port"),
                    test_deadline(std::time::Duration::from_secs(1)),
                )
                .await
                .expect("pool acquires peer connection");
            complete_one_request(&mut connection).await;
        }

        assert_eq!(adapter.connects.load(Ordering::SeqCst), 2);
        assert_eq!(pool.pooled_count(), 2);
        let completed_before_shutdown = pool.completed_driver_count();
        pool.shutdown(std::time::Duration::from_secs(1)).await;
        assert_driver_completions(&pool, completed_before_shutdown + 2).await;
    }

    #[tokio::test(start_paused = true)]
    async fn overflow_connection_is_closed_instead_of_becoming_a_retained_entry() {
        let _clock_guard = hold_paused_clock().await;
        let port = start_keep_alive_peer().await;
        let adapter = std::sync::Arc::new(CountingPassthroughAdapter::default());
        let pool = PeerConnectionPool::new(
            PeerPoolConfig {
                max_per_peer: 1,
                max_pooled_total: 1,
                ..PeerPoolConfig::default()
            },
            adapter,
        );
        let peer = "127.0.0.1".parse().expect("peer authority");
        let mut retained = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("first connection reserves pooled slot");
        let mut overflow = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("overflow falls back without queueing");
        assert_eq!(pool.pooled_count(), 1);
        complete_one_request(&mut retained).await;
        complete_one_request(&mut overflow).await;
        let completed_before_drop = pool.completed_driver_count();
        drop(overflow);
        assert_eq!(pool.pooled_count(), 1);
        assert_driver_completions(&pool, completed_before_drop + 1).await;
        drop(retained);
        assert_eq!(pool.pooled_count(), 1);
        pool.shutdown(std::time::Duration::from_secs(1)).await;
        assert_driver_completions(&pool, completed_before_drop + 2).await;
    }

    #[tokio::test(start_paused = true)]
    async fn overflow_drop_after_failed_exchange_closes_its_driver() {
        let _clock_guard = hold_paused_clock().await;
        let port = start_keep_alive_peer().await;
        let pool = PeerConnectionPool::new(
            PeerPoolConfig {
                max_per_peer: 1,
                max_pooled_total: 1,
                ..PeerPoolConfig::default()
            },
            Arc::new(CountingPassthroughAdapter::default()),
        );
        let peer = "127.0.0.1".parse().expect("peer authority");
        let retained = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("first borrow reserves the only retained slot");
        let mut overflow = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("second borrow dials overflow connection");

        let failure = overflow
            .exchange(
                atm_core::api::HttpRequest {
                    method: "POST".to_owned(),
                    path: "/v1/atm/messages".to_owned(),
                    headers: vec!["malformed-header".to_owned()],
                    body: Vec::new(),
                },
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect_err("malformed request marks the overflow guard failed before write");
        assert!(matches!(
            failure,
            super::HttpRuntimeClientFailure::PeerRequestWrite { .. }
        ));

        let completed_before_drop = pool.completed_driver_count();
        drop(overflow);
        assert_eq!(
            pool.pooled_count(),
            1,
            "a failed overflow borrow never consumes the retained reservation"
        );
        assert_driver_completions(&pool, completed_before_drop + 1).await;
        drop(retained);
        pool.shutdown(std::time::Duration::from_secs(1)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn overflow_drop_without_exchange_closes_its_driver() {
        let _clock_guard = hold_paused_clock().await;
        let port = start_keep_alive_peer().await;
        let pool = PeerConnectionPool::new(
            PeerPoolConfig {
                max_per_peer: 1,
                max_pooled_total: 1,
                ..PeerPoolConfig::default()
            },
            Arc::new(CountingPassthroughAdapter::default()),
        );
        let peer = "127.0.0.1".parse().expect("peer authority");
        let retained = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("first borrow reserves the only retained slot");
        let overflow = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("second borrow dials overflow connection");

        let completed_before_drop = pool.completed_driver_count();
        drop(overflow);
        assert_eq!(
            pool.pooled_count(),
            1,
            "an unused overflow borrow never enters the retained pool"
        );
        assert_driver_completions(&pool, completed_before_drop + 1).await;
        drop(retained);
        pool.shutdown(std::time::Duration::from_secs(1)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn expired_idle_connection_is_evicted_and_redialed() {
        let _clock_guard = hold_paused_clock().await;
        let port = start_keep_alive_peer().await;
        let adapter = std::sync::Arc::new(CountingPassthroughAdapter::default());
        let pool = PeerConnectionPool::new(
            PeerPoolConfig {
                idle_timeout: std::time::Duration::from_millis(5),
                ..PeerPoolConfig::default()
            },
            adapter.clone(),
        );
        let peer = "127.0.0.1".parse().expect("peer authority");
        let mut connection = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("initial connection");
        complete_one_request(&mut connection).await;
        drop(connection);
        let completed_before_eviction = pool.completed_driver_count();
        tokio::time::advance(std::time::Duration::from_millis(15)).await;
        pool.evict_idle_now();
        assert_eq!(pool.pooled_count(), 0);
        assert_driver_completions(&pool, completed_before_eviction + 1).await;
        let mut redial = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("post-eviction redial");
        complete_one_request(&mut redial).await;
        assert_eq!(adapter.connects.load(Ordering::SeqCst), 2);
        let completed_before_shutdown = pool.completed_driver_count();
        drop(redial);
        pool.shutdown(std::time::Duration::from_secs(1)).await;
        assert_driver_completions(&pool, completed_before_shutdown + 1).await;
    }

    #[tokio::test(start_paused = true)]
    async fn unused_pooled_borrow_closes_its_driver_and_releases_its_reservation() {
        let _clock_guard = hold_paused_clock().await;
        let port = start_keep_alive_peer().await;
        let pool = PeerConnectionPool::new(
            PeerPoolConfig {
                max_per_peer: 1,
                max_pooled_total: 1,
                ..PeerPoolConfig::default()
            },
            std::sync::Arc::new(CountingPassthroughAdapter::default()),
        );
        let peer = "127.0.0.1".parse().expect("peer authority");
        let connection = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("pooled connection is acquired");
        let completed_before_drop = pool.completed_driver_count();
        drop(connection);
        assert_eq!(pool.pooled_count(), 0);
        assert_driver_completions(&pool, completed_before_drop + 1).await;
    }

    #[tokio::test(start_paused = true)]
    async fn stale_idle_sender_redials_once_before_the_next_request() {
        let _clock_guard = hold_paused_clock().await;
        let port = start_close_after_response_peer().await;
        let adapter = Arc::new(CountingPassthroughAdapter::default());
        let pool = PeerConnectionPool::new(PeerPoolConfig::default(), adapter.clone());
        let peer = "127.0.0.1".parse().expect("peer authority");

        let mut first = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("first connection opens");
        complete_one_request(&mut first).await;
        drop(first);
        assert_driver_completions(&pool, 1).await;

        let mut redialed = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("stale idle entry redials before a new exchange");
        complete_one_request(&mut redialed).await;
        assert_eq!(adapter.connects.load(Ordering::SeqCst), 2);
        drop(redialed);
        pool.shutdown(std::time::Duration::from_secs(1)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn expired_deadline_releases_idle_reservation_without_probe_or_redial() {
        let _clock_guard = hold_paused_clock().await;
        let port = start_keep_alive_peer().await;
        let adapter = Arc::new(CountingPassthroughAdapter::default());
        let pool = PeerConnectionPool::new(PeerPoolConfig::default(), adapter.clone());
        let peer = "127.0.0.1".parse().expect("peer authority");
        let mut initial = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("initial connection is pooled");
        complete_one_request(&mut initial).await;
        drop(initial);

        let result = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::ZERO),
            )
            .await;
        let failure = match result {
            Ok(_) => panic!("expired budget rejects liveness probing before a redial"),
            Err(failure) => failure,
        };
        assert!(matches!(
            failure,
            super::HttpRuntimeClientFailure::PeerConnectTimeout { .. }
        ));
        assert_eq!(
            adapter.connects.load(Ordering::SeqCst),
            1,
            "expired acquire neither probes into a replacement dial nor connects again"
        );
        assert_eq!(
            pool.pooled_count(),
            0,
            "the popped idle reservation is released when no request budget remains"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn failed_exchange_is_not_retried_after_the_request_is_handed_to_the_sender() {
        let _clock_guard = hold_paused_clock().await;
        let (port, accepted) = start_drop_peer().await;
        let adapter = Arc::new(CountingPassthroughAdapter::default());
        let pool = PeerConnectionPool::new(PeerPoolConfig::default(), adapter.clone());
        let peer = "127.0.0.1".parse().expect("peer authority");
        let mut connection = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("TCP and HTTP/1 setup completes before the peer drop is observed");

        let failure = connection
            .exchange(request(), test_deadline(std::time::Duration::from_secs(1)))
            .await
            .expect_err("peer close during request is surfaced");
        assert!(matches!(
            failure,
            super::HttpRuntimeClientFailure::PeerConnect { .. }
        ));
        drop(connection);
        assert_driver_completions(&pool, 1).await;
        assert_eq!(adapter.connects.load(Ordering::SeqCst), 1);
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
        assert_eq!(pool.pooled_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn stale_redial_failure_releases_the_existing_reservation() {
        let _clock_guard = hold_paused_clock().await;
        let (port, shutdown_listener, listener_stopped) =
            start_close_peer_with_listener_shutdown().await;
        let adapter = Arc::new(CountingPassthroughAdapter::default());
        let pool = PeerConnectionPool::new(PeerPoolConfig::default(), adapter.clone());
        let peer = "127.0.0.1".parse().expect("peer authority");
        let mut first = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await
            .expect("initial pooled connection opens");
        complete_one_request(&mut first).await;
        drop(first);
        assert_driver_completions(&pool, 1).await;
        shutdown_listener
            .send(())
            .expect("listener shutdown requested");
        listener_stopped
            .await
            .expect("listener closed before redial");

        let result = pool
            .acquire(
                &peer,
                std::num::NonZeroU16::new(port).expect("non-zero test port"),
                test_deadline(std::time::Duration::from_secs(1)),
            )
            .await;
        let failure = match result {
            Ok(_) => panic!("replacement dial fails after listener shutdown"),
            Err(error) => error,
        };
        assert!(
            matches!(failure, super::HttpRuntimeClientFailure::PeerConnect { .. }),
            "a refused redial is reported with its per-address cause: {failure:?}"
        );
        assert_eq!(
            adapter.connects.load(Ordering::SeqCst),
            1,
            "the replacement TCP dial failed before it could invoke the stream adapter"
        );
        assert_eq!(
            pool.pooled_count(),
            0,
            "redial failure releases the seed reservation"
        );
    }

    #[test]
    fn pool_config_replaces_zero_fields_with_defaults() {
        let adapter = Arc::new(CountingPassthroughAdapter::default());
        let pool = PeerConnectionPool::new(
            PeerPoolConfig {
                max_per_peer: 0,
                max_pooled_total: 0,
                idle_timeout: std::time::Duration::ZERO,
                address_cache_ttl: std::time::Duration::ZERO,
            },
            adapter,
        );
        assert_eq!(pool.shared.config, PeerPoolConfig::default());
    }

    /// ADR-060 §7: a stalled dial reports its address before the outer timeout.
    #[tokio::test(start_paused = true)]
    async fn unresponsive_peer_reports_per_address_diagnosis_not_a_bare_timeout() {
        let _clock_guard = hold_paused_clock().await;
        crate::peer_dial::SCRIPTED_PEER_DIAL
            .scope((), async {
                let adapter = Arc::new(CountingPassthroughAdapter::default());
                let pool = PeerConnectionPool::new(PeerPoolConfig::default(), adapter.clone());
                let peer = "192.0.2.1".parse().expect("peer authority");
                let budget = Duration::from_secs(60);
                let deadline =
                    crate::peer_dial::test_after_at(tokio::time::Instant::now().into_std(), budget);
                let request =
                    pool.acquire(&peer, std::num::NonZeroU16::new(43_101).unwrap(), deadline);
                let mut request = std::pin::pin!(request);
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(std::future::Future::poll(request.as_mut(), &mut cx).is_pending());
                tokio::time::advance(budget - super::DIAL_REPORT_GRACE - Duration::from_millis(1))
                    .await;
                assert!(std::future::Future::poll(request.as_mut(), &mut cx).is_pending());
                tokio::time::advance(Duration::from_millis(1)).await;
                let result = match std::future::Future::poll(request.as_mut(), &mut cx) {
                    std::task::Poll::Ready(result) => result,
                    std::task::Poll::Pending => panic!("dial must report at its reserved deadline"),
                };
                let cause = match result {
                    Ok(_) => panic!("a stalled dial must not connect"),
                    Err(super::HttpRuntimeClientFailure::PeerConnect { cause, .. }) => cause,
                    Err(other) => panic!("per-address diagnosis expected, got {other:?}"),
                };
                assert!(
                    cause.contains("192.0.2.1:43101: no response"),
                    "cause identifies the stalled address: {cause}"
                );
                assert_eq!(adapter.connects.load(Ordering::SeqCst), 0);
                assert_eq!(pool.pooled_count(), 0);
            })
            .await;
    }
}
