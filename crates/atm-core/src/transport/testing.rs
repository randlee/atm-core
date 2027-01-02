use std::sync::Arc;
use std::{future::Future, pin::Pin};

use crate::api::{ApiRequest, ApiResponse, DaemonApiClient};
use crate::boundary;
use crate::clear;
use crate::doctor;
use crate::list;
use crate::observability::{
    AtmLogQuery, AtmLogSnapshot, AtmObservabilityHealth, AtmObservabilityHealthState, CommandEvent,
    LogTailSession, ObservabilityPort,
};
use crate::protocol::{RequestEnvelope, ResponseEnvelope, SendResponseEnvelope};
use crate::read;
use crate::send;
use async_trait::async_trait;
use sc_error::Error;

#[derive(Clone)]
pub struct FakeClientTransport {
    handler: Arc<dyn Fn(RequestEnvelope) -> Result<ResponseEnvelope, Error> + Send + Sync>,
}

impl std::fmt::Debug for FakeClientTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeClientTransport")
            .finish_non_exhaustive()
    }
}

impl FakeClientTransport {
    pub fn new<F>(handler: F) -> Self
    where
        F: Fn(RequestEnvelope) -> Result<ResponseEnvelope, Error> + Send + Sync + 'static,
    {
        Self {
            handler: Arc::new(handler),
        }
    }

    /// Synchronous deterministic dispatch for legacy synchronous test façades.
    ///
    /// Production callers use the async [`DaemonApiClient`] operation. This
    /// exists only while AL.4 preserves the public synchronous CLI and graft
    /// façades pending their separately scoped end-to-end activation.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn execute_for_test(&self, request: ApiRequest) -> Result<ApiResponse, Error> {
        (self.handler)(request.into_inner()).map(ApiResponse::new)
    }
}

impl boundary::sealed::Sealed for FakeClientTransport {}

#[async_trait]
impl DaemonApiClient for FakeClientTransport {
    async fn execute(&self, request: ApiRequest) -> Result<ApiResponse, Error> {
        (self.handler)(request.into_inner()).map(ApiResponse::new)
    }
}

pub struct LoopbackClientTransport {
    observability: Arc<dyn ObservabilityPort + Send + Sync>,
    async_handler: Option<Arc<AsyncLoopbackHandler>>,
}

type AsyncLoopbackHandler = dyn Fn(ApiRequest) -> Pin<Box<dyn Future<Output = Result<ApiResponse, Error>> + Send>>
    + Send
    + Sync;

impl std::fmt::Debug for LoopbackClientTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopbackClientTransport")
            .finish_non_exhaustive()
    }
}

impl LoopbackClientTransport {
    pub fn new(observability: Arc<dyn ObservabilityPort + Send + Sync>) -> Self {
        Self {
            observability,
            async_handler: None,
        }
    }

    #[doc(hidden)]
    pub fn with_async_handler<F>(
        observability: Arc<dyn ObservabilityPort + Send + Sync>,
        handler: F,
    ) -> Self
    where
        F: Fn(ApiRequest) -> Pin<Box<dyn Future<Output = Result<ApiResponse, Error>> + Send>>
            + Send
            + Sync
            + 'static,
    {
        Self {
            observability,
            async_handler: Some(Arc::new(handler)),
        }
    }

    /// Synchronous deterministic dispatch for legacy synchronous test façades.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn execute_for_test(&self, request: ApiRequest) -> Result<ApiResponse, Error> {
        self.execute_inner(request)
    }

    fn execute_inner(&self, request: ApiRequest) -> Result<ApiResponse, Error> {
        let response = match request.into_inner() {
            RequestEnvelope::Write(request) => {
                send::write_mail(*request, self.observability.as_ref()).map(|outcome| match outcome
                {
                    send::WriteOutcome::Sent(outcome) => {
                        ResponseEnvelope::Send(SendResponseEnvelope::Sent(outcome))
                    }
                    send::WriteOutcome::Acknowledged(outcome) => {
                        ResponseEnvelope::Send(SendResponseEnvelope::Acknowledged(outcome))
                    }
                })
            }
            RequestEnvelope::CompatibilityPreflight(_) => {
                Err(atm_error::atm_daemon_unavailable_default(
                    "loopback compatibility preflight is not wired outside the daemon runtime",
                ))
            }
            RequestEnvelope::SessionResolve(_) => return Err(atm_error::atm_identity_unavailable()),
            RequestEnvelope::SessionRegister(_) => Err(atm_error::atm_daemon_unavailable_default(
                "test transport does not implement session registration",
            )),
            RequestEnvelope::Heartbeat(_) => Err(atm_error::atm_daemon_unavailable_default(
                "loopback heartbeat transport is not wired outside the daemon runtime",
            )),
            RequestEnvelope::QueueGetNext(_) => Err(atm_error::atm_daemon_unavailable_default(
                "loopback queue pull transport is not wired outside the daemon runtime",
            )),
            RequestEnvelope::TaskMove(_) => Err(atm_error::atm_daemon_unavailable_default(
                "loopback task move transport is not wired outside the daemon runtime",
            )),
            RequestEnvelope::GraftReceiverRegister(_)
            | RequestEnvelope::GraftReceiverRefresh(_)
            | RequestEnvelope::GraftReceiverUnregister(_)
            | RequestEnvelope::GraftReceiverLookup { .. } => {
                Err(atm_error::atm_daemon_unavailable_default(
                    "loopback graft receiver transport is not wired outside the daemon runtime",
                ))
            }
            RequestEnvelope::List(query) => {
                list::list_mail(query, self.observability.as_ref()).map(ResponseEnvelope::List)
            }
            RequestEnvelope::Peek(query) => read::peek_mail(query, self.observability.as_ref())
                .map(|outcome| ResponseEnvelope::Peek(Box::new(outcome))),
            RequestEnvelope::Receive(query) => read::read_mail(query, self.observability.as_ref())
                .map(|outcome| ResponseEnvelope::Receive(Box::new(outcome))),
            RequestEnvelope::Clear(query) => {
                clear::clear_mail(query, self.observability.as_ref()).map(ResponseEnvelope::Clear)
            }
            RequestEnvelope::Doctor(query) => crate::service_runtime_store::default_runtime()
                .and_then(|runtime| {
                    doctor::run_doctor_with_runtime_ports(
                        query,
                        self.observability.as_ref(),
                        &runtime,
                        &doctor::testing::runtime_doctor_ports(),
                        None,
                    )
                })
                .map(|report| ResponseEnvelope::Doctor(Box::new(report))),
            RequestEnvelope::Search(_) => Err(atm_error::atm_daemon_unavailable_default(
                "loopback search transport is not wired outside the replacement daemon runtime",
            )),
            RequestEnvelope::ReloadRuntimeView => Err(atm_error::atm_daemon_unavailable_default(
                "runtime reload requires the running daemon control plane",
            )),
            RequestEnvelope::HookRegister(_)
            | RequestEnvelope::HookDisable(_)
            | RequestEnvelope::HookList(_)
            | RequestEnvelope::CronStart(_)
            | RequestEnvelope::CronTrigger(_)
            | RequestEnvelope::CronEnd(_)
            | RequestEnvelope::CronList(_) => Err(atm_error::atm_daemon_unavailable_default(
                "loopback hook and cron transport is not wired outside the daemon runtime",
            )),
        };
        response.map(ApiResponse::new)
    }
}

impl boundary::sealed::Sealed for LoopbackClientTransport {}

#[async_trait]
impl DaemonApiClient for LoopbackClientTransport {
    async fn execute(&self, request: ApiRequest) -> Result<ApiResponse, Error> {
        if let Some(handler) = &self.async_handler {
            return handler(request).await;
        }
        self.execute_inner(request)
    }
}

#[derive(Debug, Default)]
pub struct HealthyObservability;

impl boundary::sealed::Sealed for HealthyObservability {}

impl ObservabilityPort for HealthyObservability {
    fn emit(&self, _event: CommandEvent) -> Result<(), Error> {
        Ok(())
    }

    fn query(&self, _req: AtmLogQuery) -> Result<AtmLogSnapshot, Error> {
        Ok(AtmLogSnapshot::default())
    }

    fn follow(&self, _req: AtmLogQuery) -> Result<LogTailSession, Error> {
        Ok(LogTailSession::empty())
    }

    fn health(&self) -> Result<AtmObservabilityHealth, Error> {
        Ok(AtmObservabilityHealth {
            active_log_path: None,
            logging_state: AtmObservabilityHealthState::Healthy,
            query_state: Some(AtmObservabilityHealthState::Healthy),
            maintenance: None,
            diagnostic: None,
            jsonl: Default::default(),
            timeline: Default::default(),
            degraded: Vec::new(),
            export: None,
            detail: None,
        })
    }
}
