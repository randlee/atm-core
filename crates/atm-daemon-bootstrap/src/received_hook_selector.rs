//! Composition-owned receiver-hook implementations for the replacement daemon.
//!
//! This module is deliberately outside `atm-http-runtime`: the runtime sees
//! only the sealed selector/emitter boundary. Graft remains an independently
//! running receiver reached through its already-published endpoint; no daemon
//! crate imports `atm-graft`.

mod direct_session_emitters;

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;

#[cfg(feature = "benchmark-harness")]
use atm_core::HerdrSession;
use atm_core::RequestDeadline;
use atm_core::boundary::{
    self, AsyncMessageReceivedHookEmitter, BuiltInPostSendDispatch, CronLifecycleNudge,
    CronLifecycleNudgeEmitter, CronLifecycleNudgeTarget, DirectSessionTarget,
    MailboxConsumptionObserver, MessageReceivedHookSelector, NudgeKind, PostSendBuiltInTarget,
    PostSendEmissionPath, TMUX_DOUBLE_ENTER_DELAY, TMUX_NUDGE_CONFIRM_KEY,
};
use atm_core::{DirectSessionConfig, LocalServiceRuntime};

#[cfg(feature = "benchmark-harness")]
use atm_herdr::{AgentSnapshot, HerdrAgentStatus, HerdrError};
use atm_herdr::{HerdrProcessAdapter, HerdrPromptOutcome};
use atm_http_runtime::{
    BareCliFifo, BareCliQueueFullDrops, BoundedBlockingBridge, HERDR_MAX_PROMPTS_PER_TICK,
    RuntimeHealth, append_bare_cli_message,
};

use direct_session_emitters::{DirectAttempt, DirectSessionReceivedHook};

/// The two sealed ports backed by one receiver-selector instance.
///
/// Cron lifecycle prompts deliberately share the daemon's selected local
/// transport rather than being translated into a post-send event.
pub(crate) struct ReceivedHookTransports {
    pub(crate) selector: Arc<dyn MessageReceivedHookSelector>,
    pub(crate) lifecycle_nudge_emitter: Arc<dyn CronLifecycleNudgeEmitter>,
}

impl ReceivedHookTransports {
    fn from_replacement(selector: Arc<ReplacementReceivedHookSelector>) -> Self {
        Self {
            selector: selector.clone(),
            lifecycle_nudge_emitter: selector,
        }
    }

    #[cfg(test)]
    pub(crate) fn disabled_for_test() -> Self {
        let selector = Arc::new(TestNoopReceivedHookSelector);
        Self {
            selector: selector.clone(),
            lifecycle_nudge_emitter: selector,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_selector_for_test(selector: Arc<dyn MessageReceivedHookSelector>) -> Self {
        Self {
            selector,
            lifecycle_nudge_emitter: Arc::new(TestNoopReceivedHookSelector),
        }
    }
}

#[cfg(test)]
struct TestNoopReceivedHookSelector;

#[cfg(test)]
impl boundary::sealed::Sealed for TestNoopReceivedHookSelector {}

#[cfg(test)]
impl MessageReceivedHookSelector for TestNoopReceivedHookSelector {
    fn select_emitter(
        &self,
        _dispatch: &BuiltInPostSendDispatch,
    ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
        None
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl CronLifecycleNudgeEmitter for TestNoopReceivedHookSelector {
    async fn emit(
        &self,
        _nudge: &CronLifecycleNudge,
        target: &CronLifecycleNudgeTarget,
        _direct: Option<&atm_core::boundary::DirectSessionTarget>,
    ) -> Result<atm_storage::DeliveryReceipt, sc_error::Error> {
        Ok(match target {
            CronLifecycleNudgeTarget::Unconfigured => {
                atm_storage::DeliveryReceipt::RecipientUnavailable
            }
            _ => atm_storage::DeliveryReceipt::Suppressed,
        })
    }
}

pub(crate) fn active_received_hook_transports_with_health_and_fifo(
    service_runtime: LocalServiceRuntime,
    herdr_process: Arc<dyn HerdrProcessAdapter>,
    runtime_health: RuntimeHealth,
    bare_cli_fifo: BareCliFifo,
    bare_cli_queue_full_drops: BareCliQueueFullDrops,
    direct_session: DirectSessionConfig,
) -> ReceivedHookTransports {
    ReceivedHookTransports::from_replacement(Arc::new(
        ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
            service_runtime,
            herdr_process,
            runtime_health,
            bare_cli_fifo,
            bare_cli_queue_full_drops,
            direct_session,
        ),
    ))
}

#[cfg(feature = "test-support")]
pub(crate) fn fixture_received_hook_transports(
    runtime: LocalServiceRuntime,
    herdr: Arc<dyn HerdrProcessAdapter>,
    health: RuntimeHealth,
    bare_cli: crate::bare_cli_runtime::BareCliRuntime,
    config: DirectSessionConfig,
    env: Vec<(OsString, OsString)>,
) -> ReceivedHookTransports {
    let mut selector = ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
        runtime,
        herdr,
        health,
        bare_cli.fifo(),
        bare_cli.queue_full_drops(),
        config,
    );
    selector.direct.set_child_env(env);
    ReceivedHookTransports::from_replacement(Arc::new(selector))
}

/// Mode accepted exclusively by the separately compiled benchmark binary.
#[cfg(feature = "benchmark-harness")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkHookMode {
    Active,
    Disabled,
}

#[cfg(feature = "benchmark-harness")]
impl BenchmarkHookMode {
    /// Parses only the benchmark binary's explicit `--hook-mode` argument.
    pub fn parse(value: &str) -> Result<Self, sc_error::Error> {
        match value {
            "active" => Ok(Self::Active),
            "disabled" => Ok(Self::Disabled),
            _ => Err(atm_error::atm_config_parse_failed(
                "benchmark hook mode must be `active` or `disabled`",
            )),
        }
    }
}

#[cfg(feature = "benchmark-harness")]
pub fn benchmark_received_hook_selector_with_health_and_fifo(
    service_runtime: LocalServiceRuntime,
    mode: BenchmarkHookMode,
    herdr_process: Arc<dyn HerdrProcessAdapter>,
    runtime_health: RuntimeHealth,
    bare_cli_fifo: BareCliFifo,
    bare_cli_queue_full_drops: BareCliQueueFullDrops,
    direct_session: DirectSessionConfig,
) -> ReceivedHookTransports {
    match mode {
        BenchmarkHookMode::Active => ReceivedHookTransports::from_replacement(Arc::new(
            ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
                service_runtime,
                herdr_process,
                runtime_health,
                bare_cli_fifo,
                bare_cli_queue_full_drops,
                direct_session,
            ),
        )),
        BenchmarkHookMode::Disabled => {
            let selector = Arc::new(DisabledReceivedHookSelector);
            ReceivedHookTransports {
                selector: selector.clone(),
                lifecycle_nudge_emitter: selector,
            }
        }
    }
}

/// Benchmark-only adapter: active-hook capacity runs must not invoke Herdr or
/// construct the real process invoker. It accepts the wake locally so the
/// benchmark measures ATM admission and routing rather than an external CLI.
#[cfg(feature = "benchmark-harness")]
pub struct BenchmarkNoopHerdrProcessAdapter;

#[cfg(feature = "benchmark-harness")]
impl HerdrProcessAdapter for BenchmarkNoopHerdrProcessAdapter {
    fn prompt<'a>(
        &'a self,
        agent: &'a atm_core::HerdrAgentName,
        _session: Option<&'a HerdrSession>,
        _text: &'a str,
        _deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<HerdrPromptOutcome, HerdrError>> + Send + 'a>> {
        let snapshot = AgentSnapshot {
            name: Some(agent.to_string()),
            pane_id: None,
            status: HerdrAgentStatus::Idle,
            workspace_id: None,
        };
        Box::pin(async move { Ok(HerdrPromptOutcome::Accepted(snapshot)) })
    }

    fn wait<'a>(
        &'a self,
        agent: &'a atm_core::HerdrAgentName,
        _session: Option<&'a HerdrSession>,
        _until: &'a [HerdrAgentStatus],
        _timeout: std::time::Duration,
        _deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<atm_herdr::HerdrWaitOutcome, HerdrError>> + Send + 'a>>
    {
        let snapshot = AgentSnapshot {
            name: Some(agent.to_string()),
            pane_id: None,
            status: HerdrAgentStatus::Idle,
            workspace_id: None,
        };
        Box::pin(async move { Ok(atm_herdr::HerdrWaitOutcome { snapshot }) })
    }

    fn get<'a>(
        &'a self,
        agent: &'a atm_core::HerdrAgentName,
        _session: Option<&'a HerdrSession>,
        _deadline: RequestDeadline,
        _breaker_policy: atm_herdr::BreakerPolicy,
    ) -> Pin<Box<dyn Future<Output = Result<atm_herdr::HerdrGetOutcome, HerdrError>> + Send + 'a>>
    {
        let snapshot = AgentSnapshot {
            name: Some(agent.to_string()),
            pane_id: None,
            status: HerdrAgentStatus::Idle,
            workspace_id: None,
        };
        Box::pin(async move { Ok(atm_herdr::HerdrGetOutcome { snapshot }) })
    }

    fn list<'a>(
        &'a self,
        _session: Option<&'a HerdrSession>,
        _deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<atm_herdr::HerdrListOutcome, HerdrError>> + Send + 'a>>
    {
        Box::pin(async { Ok(atm_herdr::HerdrListOutcome { agents: Vec::new() }) })
    }
}

/// Selects the receiver implementation from the post-persistence dispatch
/// target already planned by core. It owns no application routing or storage.
#[derive(Clone)]
struct ReplacementReceivedHookSelector {
    direct: DirectSessionReceivedHook,
}

impl ReplacementReceivedHookSelector {
    #[cfg(test)]
    #[must_use]
    fn new(service_runtime: LocalServiceRuntime) -> Self {
        Self::with_herdr_process_and_fifo(
            service_runtime,
            Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default()),
            RuntimeHealth::default(),
            Default::default(),
            Default::default(),
            DirectSessionConfig::parse("").unwrap(),
        )
    }

    #[must_use]
    fn with_herdr_process_and_fifo(
        service_runtime: LocalServiceRuntime,
        herdr_process: Arc<dyn HerdrProcessAdapter>,
        runtime_health: RuntimeHealth,
        bare_cli_fifo: BareCliFifo,
        bare_cli_queue_full_drops: BareCliQueueFullDrops,
        direct_session: DirectSessionConfig,
    ) -> Self {
        let blocking_bridge = BoundedBlockingBridge::new(
            NonZeroUsize::new(HERDR_MAX_PROMPTS_PER_TICK)
                .expect("receiver-hook blocking capacity is non-zero"),
            runtime_health.clone(),
        );
        Self {
            direct: DirectSessionReceivedHook::new(
                direct_session,
                TokioTmuxReceivedHook,
                HerdrReceivedHook {
                    process: herdr_process,
                },
                PublishedGraftReceivedHook {
                    service_runtime: service_runtime.clone(),
                    runtime_health: runtime_health.clone(),
                    blocking_bridge: blocking_bridge.clone(),
                    delivery: atm_core::graft::deliver_published_receiver_hook_from_local_runtime,
                },
                PullPendingReceivedHook {
                    service_runtime,
                    runtime_health,
                    blocking_bridge,
                    bare_cli_fifo,
                    bare_cli_queue_full_drops,
                },
            ),
        }
    }
}

impl boundary::sealed::Sealed for ReplacementReceivedHookSelector {}

impl MessageReceivedHookSelector for ReplacementReceivedHookSelector {
    fn select_emitter(
        &self,
        dispatch: &BuiltInPostSendDispatch,
    ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
        if dispatch
            .direct
            .as_ref()
            .is_some_and(|target| self.direct.enabled(target))
        {
            Some(&self.direct)
        } else {
            Some(self.direct.existing_emitter(&dispatch.target))
        }
    }

    fn mailbox_consumption_observer(&self) -> Option<&dyn MailboxConsumptionObserver> {
        Some(&self.direct)
    }
}

impl DirectSessionReceivedHook {
    fn existing_emitter(
        &self,
        target: &PostSendBuiltInTarget,
    ) -> &dyn AsyncMessageReceivedHookEmitter {
        match target {
            PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Tmux(_)) => &self.tmux,
            PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Herdr(_)) => &self.herdr,
            PostSendBuiltInTarget::Graft(_) => &self.graft,
            PostSendBuiltInTarget::QueuePull(_) => &self.queue_pull,
        }
    }
}

impl AsyncMessageReceivedHookEmitter for DirectSessionReceivedHook {
    fn emit_received_message(
        &self,
        dispatch: BuiltInPostSendDispatch,
        deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
    {
        use boundary::LocalSteerTarget;
        Box::pin(async move {
            if let Some(direct) = dispatch
                .direct
                .as_ref()
                .filter(|target| self.enabled(target))
            {
                let text = match &dispatch.target {
                    PostSendBuiltInTarget::LocalSteer(LocalSteerTarget::Tmux(target)) => {
                        &target.rendered_nudge
                    }
                    PostSendBuiltInTarget::LocalSteer(LocalSteerTarget::Herdr(target)) => {
                        &target.rendered_nudge
                    }
                    PostSendBuiltInTarget::Graft(target) => &target.rendered_nudge,
                    PostSendBuiltInTarget::QueuePull(target) => &target.body,
                };
                match self
                    .attempt(
                        direct,
                        &dispatch.event.recipient_team,
                        &dispatch.event.recipient,
                        text,
                        deadline,
                    )
                    .await
                {
                    DirectAttempt::Delivered(path) => return Ok(path),
                    // Replay releases this typed uncertain handoff without enqueueing again.
                    DirectAttempt::Unknown(error) => return Err(error),
                    DirectAttempt::Fallback => {}
                }
            }
            self.existing_emitter(&dispatch.target)
                .emit_received_message(dispatch, deadline)
                .await
        })
    }
}

#[async_trait::async_trait]
impl CronLifecycleNudgeEmitter for ReplacementReceivedHookSelector {
    async fn emit(
        &self,
        nudge: &CronLifecycleNudge,
        target: &CronLifecycleNudgeTarget,
        direct: Option<&DirectSessionTarget>,
    ) -> Result<atm_storage::DeliveryReceipt, sc_error::Error> {
        let receipt_id = format!(
            "cron-lifecycle:{}:{}:{}",
            nudge.key.schedule_id,
            nudge.key.generation.get(),
            nudge.key.transition_seq
        );
        let deadline = RequestDeadline::after(std::time::Duration::from_secs(30));
        if let Some(direct) = direct.filter(|target| self.direct.enabled(target)) {
            match self
                .direct
                .attempt(
                    direct,
                    &nudge.team,
                    &nudge.recipient,
                    &nudge.rendered_nudge,
                    deadline,
                )
                .await
            {
                DirectAttempt::Delivered(_) => {
                    return Ok(atm_storage::DeliveryReceipt::Accepted { receipt_id });
                }
                DirectAttempt::Unknown(_) => {
                    return Ok(unknown_lifecycle_receipt(
                        "direct session handoff result is unknown",
                    ));
                }
                DirectAttempt::Fallback => {}
            }
        }
        self.emit_configured_lifecycle(nudge, target, deadline, receipt_id)
            .await
    }
}

impl ReplacementReceivedHookSelector {
    async fn emit_configured_lifecycle(
        &self,
        nudge: &CronLifecycleNudge,
        target: &CronLifecycleNudgeTarget,
        deadline: RequestDeadline,
        receipt_id: String,
    ) -> Result<atm_storage::DeliveryReceipt, sc_error::Error> {
        match target {
            CronLifecycleNudgeTarget::Unconfigured => {
                Ok(atm_storage::DeliveryReceipt::RecipientUnavailable)
            }
            CronLifecycleNudgeTarget::Tmux(target) => {
                TokioTmuxReceivedHook::emit_nudge(target, deadline)
                    .await
                    .map(|()| atm_storage::DeliveryReceipt::Accepted { receipt_id })
                    .or_else(|_| {
                        Ok(unknown_lifecycle_receipt(
                            "tmux lifecycle handoff result is unknown",
                        ))
                    })
            }
            CronLifecycleNudgeTarget::Herdr(target) => self
                .direct
                .herdr
                .emit_nudge(target, deadline)
                .await
                .map(|()| atm_storage::DeliveryReceipt::Accepted { receipt_id })
                .or_else(|_| {
                    Ok(unknown_lifecycle_receipt(
                        "herdr lifecycle handoff result is unknown",
                    ))
                }),
            CronLifecycleNudgeTarget::Graft(target) => {
                let runtime = self.direct.graft.service_runtime.clone();
                let key = nudge.key;
                let target = target.clone();
                match self
                    .direct
                    .graft
                    .blocking_bridge
                    .run(deadline, move || {
                        Ok::<_, sc_error::Error>(
                            atm_core::graft::deliver_published_cron_lifecycle_from_local_runtime(
                                &runtime, key, &target, deadline,
                            ),
                        )
                    })
                    .await
                {
                    Ok(receipt) => Ok(receipt),
                    Err(_) => Ok(unknown_lifecycle_receipt(
                        "graft lifecycle handoff result is unknown",
                    )),
                }
            }
        }
    }
}

fn unknown_lifecycle_receipt(reason: &str) -> atm_storage::DeliveryReceipt {
    atm_storage::DeliveryReceipt::Unknown {
        retry_cause: atm_storage::DeliveryRetryCause::parse(reason.to_owned())
            .expect("static lifecycle retry cause is valid"),
    }
}

/// Benchmark-only selector which leaves post-commit hook dispatch empty.
/// It is compiled only into the dedicated benchmark executable, never the
/// normal replacement daemon binary.
#[cfg(feature = "benchmark-harness")]
#[derive(Clone, Copy)]
struct DisabledReceivedHookSelector;

#[cfg(feature = "benchmark-harness")]
impl boundary::sealed::Sealed for DisabledReceivedHookSelector {}

#[cfg(feature = "benchmark-harness")]
impl MessageReceivedHookSelector for DisabledReceivedHookSelector {
    fn select_emitter(
        &self,
        _dispatch: &BuiltInPostSendDispatch,
    ) -> Option<&dyn AsyncMessageReceivedHookEmitter> {
        None
    }
}

#[cfg(feature = "benchmark-harness")]
#[async_trait::async_trait]
impl CronLifecycleNudgeEmitter for DisabledReceivedHookSelector {
    async fn emit(
        &self,
        _nudge: &CronLifecycleNudge,
        target: &CronLifecycleNudgeTarget,
        _direct: Option<&atm_core::boundary::DirectSessionTarget>,
    ) -> Result<atm_storage::DeliveryReceipt, sc_error::Error> {
        Ok(match target {
            CronLifecycleNudgeTarget::Unconfigured => {
                atm_storage::DeliveryReceipt::RecipientUnavailable
            }
            _ => atm_storage::DeliveryReceipt::Suppressed,
        })
    }
}

/// Tokio-native tmux receiver emitter. It never polls a child or blocks a
/// runtime worker: each command and the retained inter-key delay are awaited.
#[derive(Clone, Copy)]
struct TokioTmuxReceivedHook;

impl boundary::sealed::Sealed for TokioTmuxReceivedHook {}

impl AsyncMessageReceivedHookEmitter for TokioTmuxReceivedHook {
    fn emit_received_message(
        &self,
        dispatch: BuiltInPostSendDispatch,
        deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
    {
        Box::pin(async move {
            let PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Tmux(target)) =
                dispatch.target
            else {
                return Err(atm_error::atm_message_validation_failed_default(
                    "tmux receiver hook received a non-tmux dispatch",
                ));
            };
            Self::emit_nudge(&target, deadline).await?;
            Ok(PostSendEmissionPath::LocalTmux)
        })
    }
}

impl TokioTmuxReceivedHook {
    #[sc_lint_attributes::sc_lint(allow(SCB-RUNTIME-005), reason = "The delay preserves the required tmux double-Enter spacing within the request deadline. See https://github.com/randlee/atm-core/issues/2511.")]
    async fn emit_nudge(
        target: &boundary::LocalTmuxNudgeTarget,
        deadline: RequestDeadline,
    ) -> Result<(), sc_error::Error> {
        run_tmux(
            [
                "send-keys",
                "-t",
                target.pane_id.as_str(),
                "-l",
                &target.rendered_nudge,
            ],
            deadline,
        )
        .await?;
        run_tmux(
            [
                "send-keys",
                "-t",
                target.pane_id.as_str(),
                TMUX_NUDGE_CONFIRM_KEY,
            ],
            deadline,
        )
        .await?;
        let delay = deadline
            .remaining()
            .ok_or_else(|| hook_deadline_error("before tmux's second Enter"))?
            .min(TMUX_DOUBLE_ENTER_DELAY);
        tokio::time::sleep(delay).await;
        run_tmux(
            [
                "send-keys",
                "-t",
                target.pane_id.as_str(),
                TMUX_NUDGE_CONFIRM_KEY,
            ],
            deadline,
        )
        .await
    }
}

/// Tokio-native Herdr receiver. Herdr performs live agent resolution and its
/// own pre-input blocked-dialog guard; this emitter never falls back to tmux.
#[derive(Clone)]
struct HerdrReceivedHook {
    process: Arc<dyn HerdrProcessAdapter>,
}

impl boundary::sealed::Sealed for HerdrReceivedHook {}

impl AsyncMessageReceivedHookEmitter for HerdrReceivedHook {
    fn emit_received_message(
        &self,
        dispatch: BuiltInPostSendDispatch,
        deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
    {
        Box::pin(async move {
            let PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Herdr(target)) =
                dispatch.target
            else {
                return Err(atm_error::atm_message_validation_failed_default(
                    "Herdr receiver hook received a non-Herdr dispatch",
                ));
            };
            self.emit_nudge(&target, deadline).await?;
            tracing::info!(backend = "herdr", member = %dispatch.event.recipient, outcome = "accepted", "Herdr wake-up submitted");
            Ok(PostSendEmissionPath::LocalHerdr)
        })
    }
}

impl HerdrReceivedHook {
    async fn emit_nudge(
        &self,
        target: &boundary::HerdrNudgeTarget,
        deadline: RequestDeadline,
    ) -> Result<(), sc_error::Error> {
        self.process
            .prompt(
                &target.agent,
                target.session.as_ref(),
                &target.rendered_nudge,
                deadline,
            )
            .await
            .map(|HerdrPromptOutcome::Accepted(_)| ())
            .map_err(Into::into)
    }
}

async fn run_tmux<const N: usize>(
    arguments: [&str; N],
    deadline: RequestDeadline,
) -> Result<(), sc_error::Error> {
    let args = arguments.map(OsStr::new);
    match run_bounded_process(OsStr::new("tmux"), &args, &[], deadline).await {
        Ok(exit) if exit.status.success() => Ok(()),
        Err(ProcessError::Expired(_)) | Err(ProcessError::BeforeStart) => {
            Err(hook_deadline_error("while executing tmux"))
        }
        Err(ProcessError::Spawn(source) | ProcessError::Wait(source)) => {
            Err(atm_error::from_code_with_defaults(
                atm_error::ATM_POST_SEND_TMUX_SEND_FAILED,
                "tmux received-message hook command failed",
            )
            .with_source(source))
        }
        Ok(_) => Err(atm_error::from_code_with_defaults(
            atm_error::ATM_POST_SEND_TMUX_SEND_FAILED,
            "tmux received-message hook command exited unsuccessfully",
        )),
    }
}

#[derive(Debug)]
pub(crate) struct ProcessExit {
    pub status: ExitStatus,
    pub stderr: String,
}

#[derive(Debug)]
enum ProcessError {
    BeforeStart,
    Spawn(io::Error),
    Wait(io::Error),
    Expired(ExitStatus),
}

async fn run_bounded_process(
    program: &OsStr,
    args: &[&OsStr],
    env: &[(OsString, OsString)],
    deadline: RequestDeadline,
) -> Result<ProcessExit, ProcessError> {
    let remaining = deadline.remaining().ok_or(ProcessError::BeforeStart)?;
    let expires_at = tokio::time::Instant::now() + remaining;
    let mut child = spawn_receiver_process(program, args, env)?;
    // Child::wait closes any stdin handle still attached to Child.
    let _stdin = child.stdin.take();
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ProcessError::Wait(io::Error::other("missing child stderr")))?;
    collect_process(&mut child, read_process_stderr(stderr), async {
        let _ = tokio::time::timeout_at(expires_at, std::future::pending::<()>()).await;
    })
    .await
}

fn spawn_receiver_process(
    program: &OsStr,
    args: &[&OsStr],
    env: &[(OsString, OsString)],
) -> Result<tokio::process::Child, ProcessError> {
    tokio::process::Command::new(program)
        .args(args)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(ProcessError::Spawn)
}

async fn collect_process(
    child: &mut tokio::process::Child,
    stderr: impl Future<Output = io::Result<String>>,
    expiry: impl Future<Output = ()>,
) -> Result<ProcessExit, ProcessError> {
    let result = tokio::select! {
        biased;
        output = async { tokio::try_join!(child.wait(), stderr) } => output,
        () = expiry => {
            let _ = child.start_kill();
            let status = child.wait().await.map_err(ProcessError::Wait)?;
            return Err(ProcessError::Expired(status));
        }
    };
    let (status, stderr) = result.map_err(ProcessError::Wait)?;
    Ok(ProcessExit { status, stderr })
}

async fn read_process_stderr(reader: impl tokio::io::AsyncRead + Unpin) -> io::Result<String> {
    use tokio::io::AsyncReadExt;
    let mut reader = reader.take(crate::process_deadline::STDERR_CAP);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).await?;
    // Keep draining after the capture cap so a verbose child can still exit.
    tokio::io::copy(&mut reader.into_inner(), &mut tokio::io::sink()).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn hook_deadline_error(stage: &'static str) -> sc_error::Error {
    atm_error::from_code_with_defaults(
        atm_error::ATM_POST_SEND_TMUX_SEND_FAILED,
        format!("received-message hook deadline expired {stage}"),
    )
}

/// Graft remains receiver-owned. The existing endpoint operation has bounded
/// socket timeouts derived from the inherited absolute deadline, so the only
/// blocking seam is awaited rather than detached.
#[derive(Clone)]
struct PublishedGraftReceivedHook {
    service_runtime: LocalServiceRuntime,
    runtime_health: RuntimeHealth,
    blocking_bridge: BoundedBlockingBridge,
    delivery: fn(
        &LocalServiceRuntime,
        &BuiltInPostSendDispatch,
        RequestDeadline,
    ) -> Result<PostSendEmissionPath, sc_error::Error>,
}

#[cfg(test)]
impl PublishedGraftReceivedHook {
    fn failing_for_test(
        service_runtime: LocalServiceRuntime,
        runtime_health: RuntimeHealth,
    ) -> Self {
        let blocking_bridge = BoundedBlockingBridge::new(
            NonZeroUsize::new(HERDR_MAX_PROMPTS_PER_TICK)
                .expect("test receiver-hook blocking capacity is non-zero"),
            runtime_health.clone(),
        );
        Self {
            service_runtime,
            runtime_health,
            blocking_bridge,
            delivery: |_, _, _| {
                Err(atm_error::from_code_with_defaults(
                    atm_error::ATM_POST_SEND_GRAFT_UNAVAILABLE,
                    "injected graft handoff failure",
                ))
            },
        }
    }
}

impl boundary::sealed::Sealed for PublishedGraftReceivedHook {}

impl AsyncMessageReceivedHookEmitter for PublishedGraftReceivedHook {
    fn emit_received_message(
        &self,
        dispatch: BuiltInPostSendDispatch,
        deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
    {
        let service_runtime = self.service_runtime.clone();
        let runtime_health = self.runtime_health.clone();
        let blocking_bridge = self.blocking_bridge.clone();
        let kind = dispatch.kind;
        let member = atm_core::boundary::MemberKey::new(
            dispatch.event.recipient_team.clone(),
            dispatch.event.recipient.clone(),
        );
        let message_id = dispatch.event.message_id;
        let runtime_health_for_clear = runtime_health.clone();
        let delivery = self.delivery;
        Box::pin(async move {
            let result = deliver_published_graft_hook(
                blocking_bridge,
                service_runtime,
                dispatch,
                deadline,
                runtime_health_for_clear,
                delivery,
            )
            .await;
            if let Err(error) = &result
                && kind == NudgeKind::Queue
            {
                runtime_health.record_graft_queue_handoff_failure();
                tracing::warn!(
                    subsystem = "atm_graft.queue",
                    action = "handoff",
                    outcome = "failed",
                    member = %member,
                    msg_id = %message_id,
                    error_code = %error.code(),
                    error_message = %atm_error::render(error),
                    "queue-kind graft handoff failed"
                );
            }
            result
        })
    }
}

async fn deliver_published_graft_hook(
    blocking_bridge: BoundedBlockingBridge,
    service_runtime: LocalServiceRuntime,
    dispatch: BuiltInPostSendDispatch,
    deadline: RequestDeadline,
    runtime_health: RuntimeHealth,
    delivery: fn(
        &LocalServiceRuntime,
        &BuiltInPostSendDispatch,
        RequestDeadline,
    ) -> Result<PostSendEmissionPath, sc_error::Error>,
) -> Result<PostSendEmissionPath, sc_error::Error> {
    let work = move || {
        let kind = dispatch.kind;
        let member = atm_core::boundary::MemberKey::new(
            dispatch.event.recipient_team.clone(),
            dispatch.event.recipient.clone(),
        );
        let message_id = dispatch.event.message_id;
        let result = delivery(&service_runtime, &dispatch, deadline);
        if result.is_ok() && kind == NudgeKind::Queue {
            let next_due = atm_storage::next_reminder_due(atm_core::types::IsoTimestamp::now());
            atm_core::nudge_dispatch::rearm_queue_marker_after_handoff(
                &service_runtime,
                &member,
                &message_id,
                next_due,
                || runtime_health.record_graft_queue_marker_clear_failure(),
            );
        }
        result
    };
    blocking_bridge.run(deadline, work).await
}

/// Hands a bare-CLI delivery to the daemon-lifetime FIFO and immediately
/// clears only the exact durable pending marker that was handed off.
///
/// Bare-CLI members are never swept (AQ3 schedules only `TmuxSteer`/`Graft`
/// members), so the FIFO append is this channel's *only* handoff moment: a
/// marker left set after a successful append would be permanently orphaned,
/// with no scheduler ever revisiting it. A marker-clear failure must
/// therefore never turn an already-successful append into a reported
/// delivery failure; it is routed through the same
/// `rearm_queue_marker_after_handoff` retry-once-and-count helper AQ2's
/// graft channel uses, so a clear failure is logged and counted (and
/// retried once) while `emit_received_message` still returns `Success`.
#[derive(Clone)]
struct PullPendingReceivedHook {
    service_runtime: LocalServiceRuntime,
    runtime_health: RuntimeHealth,
    blocking_bridge: BoundedBlockingBridge,
    bare_cli_fifo: BareCliFifo,
    bare_cli_queue_full_drops: BareCliQueueFullDrops,
}

impl boundary::sealed::Sealed for PullPendingReceivedHook {}

impl AsyncMessageReceivedHookEmitter for PullPendingReceivedHook {
    fn emit_received_message(
        &self,
        dispatch: BuiltInPostSendDispatch,
        deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
    {
        let service_runtime = self.service_runtime.clone();
        let runtime_health = self.runtime_health.clone();
        let blocking_bridge = self.blocking_bridge.clone();
        let bare_cli_fifo = self.bare_cli_fifo.clone();
        let bare_cli_queue_full_drops = self.bare_cli_queue_full_drops.clone();
        let target = match dispatch.target {
            PostSendBuiltInTarget::QueuePull(target) => target,
            _ => {
                return Box::pin(async {
                    Err(atm_error::from_code_with_defaults(
                        atm_error::ATM_INTERNAL_ERROR,
                        "queue-pull emitter received a non-queue-pull target",
                    ))
                });
            }
        };
        Box::pin(async move {
            let member =
                atm_core::boundary::MemberKey::new(target.team.clone(), target.agent.clone());
            let message = atm_core::protocol::QueuedNudgeMessage {
                kind: target.kind,
                msg_id: target.msg_id,
                body: target.body,
            };
            blocking_bridge
                .run(deadline, move || {
                    append_bare_cli_message(
                        &bare_cli_fifo,
                        &bare_cli_queue_full_drops,
                        member.clone(),
                        message,
                    )?;
                    // The append above IS the handoff (AQ2 handoff semantics).
                    // Immediate writes never set a deferred marker, so clearing
                    // one here would add an unrelated control-path transaction to
                    // every bare-CLI local admission.
                    if target.kind == NudgeKind::Queue {
                        // A marker-clear failure is never allowed to fail an
                        // already-successful FIFO append; see the struct doc.
                        atm_core::nudge_dispatch::rearm_queue_marker_after_handoff(
                            &service_runtime,
                            &member,
                            &target.msg_id,
                            atm_storage::next_reminder_due(atm_core::types::IsoTimestamp::now()),
                            || runtime_health.record_graft_queue_marker_clear_failure(),
                        );
                    }
                    Ok(PostSendEmissionPath::QueuePull)
                })
                .await
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use atm_core::RequestDeadline;
    use atm_core::boundary::MessageReceivedHookSelector;
    use atm_core::boundary::{
        AsyncMessageReceivedHookEmitter, BuiltInPostSendDispatch, HerdrNudgeTarget,
        LocalSteerTarget, LocalTmuxNudgeTarget, MemberKey, NudgeKind, PostSendBuiltInTarget,
        PostSendEmissionPath, PostSendHookEvent, QueuePullTarget, RosterEntry, RosterHarness,
        RosterMemberKind,
    };

    use atm_core::nudge_dispatch::{
        load_received_hook_dispatch_message, rebuild_received_hook_dispatch,
    };
    use atm_core::observability::NullObservability;
    use atm_core::protocol::{GraftReceiverRegistration, OwnerGeneration};
    use atm_core::schema::{AgentType, AtmMessageId};
    use atm_core::send::{
        NudgeMode, SendMessageSource, WriteRequest, prepare_write_with_runtime,
        write_mail_with_runtime,
    };
    use atm_core::test_support::testing::DummyPendingNudgeStore;
    use atm_core::types::{AgentName, PaneId, TeamName};
    use atm_http_runtime::RuntimeHealth;
    use atm_runtime_test_support::{
        open_graft_receiver_endpoint_store, open_isolated_sqlite_boundary,
    };
    use atm_storage::RosterSnapshot;
    use std::fs;
    use std::sync::Arc;

    #[cfg(feature = "benchmark-harness")]
    use super::{BenchmarkHookMode, DisabledReceivedHookSelector};
    use super::{
        PublishedGraftReceivedHook, ReplacementReceivedHookSelector, TokioTmuxReceivedHook,
    };

    fn tmux_dispatch() -> BuiltInPostSendDispatch {
        BuiltInPostSendDispatch {
            direct: None,
            event: PostSendHookEvent {
                sender: "sender".parse::<AgentName>().expect("agent"),
                sender_chat_id: None,
                sender_team: "team".parse::<TeamName>().expect("team"),
                sender_host: None,
                recipient: "receiver".parse::<AgentName>().expect("agent"),
                recipient_team: "team".parse::<TeamName>().expect("team"),
                message_id: "01KZ0000000000000000000000".parse().expect("message"),
                description: "test".to_owned(),
                requires_ack: false,
                is_ack: false,
                task_id: None,
                task_transition: None,
                recipient_pane_id: Some(PaneId::from_cli("%1").expect("pane")),
            },
            target: PostSendBuiltInTarget::LocalSteer(LocalSteerTarget::Tmux(
                LocalTmuxNudgeTarget {
                    pane_id: PaneId::from_cli("%1").expect("pane"),
                    rendered_nudge: "test".to_owned(),
                },
            )),
            kind: NudgeKind::Steer,
        }
    }

    fn queue_dispatch() -> BuiltInPostSendDispatch {
        let mut dispatch = tmux_dispatch();
        dispatch.kind = NudgeKind::Queue;
        dispatch
    }

    pub(super) fn herdr_dispatch(kind: NudgeKind) -> BuiltInPostSendDispatch {
        let mut dispatch = tmux_dispatch();
        dispatch.kind = kind;
        dispatch.target =
            PostSendBuiltInTarget::LocalSteer(LocalSteerTarget::Herdr(HerdrNudgeTarget {
                agent: atm_core::HerdrAgentName::new(atm_core::roles::ROLE_TEAM_LEAD)
                    .expect("agent"),
                session: Some(atm_core::HerdrSession::new("team-a").expect("session")),
                rendered_nudge: "test".to_owned(),
            }));
        dispatch
    }

    #[tokio::test]
    async fn cron_lifecycle_without_a_configured_fallback_reports_unavailable() {
        use atm_core::boundary::{
            CronLifecycleNudge, CronLifecycleNudgeEmitter, CronLifecycleNudgeTarget, CronNoticeKey,
            DirectSessionTarget,
        };
        use atm_storage::{CronGeneration, CronScheduleId, DeliveryReceipt};

        let root = tempfile::tempdir().unwrap();
        let (runtime, _, team, recipient) = queue_graft_runtime(root.path());
        let mut emitter = ReplacementReceivedHookSelector::new(runtime);
        emitter.direct.config.codex_queue_enabled = false;
        let notice = CronLifecycleNudge {
            key: CronNoticeKey {
                schedule_id: CronScheduleId::new(7),
                generation: CronGeneration::FIRST,
                transition_seq: 1,
            },
            team,
            recipient,
            rendered_nudge: "cron stopped".to_owned(),
        };
        let direct = DirectSessionTarget::CodexQueue {
            thread: atm_storage::contract::CodexThreadId::parse(
                "12345678-1234-1234-1234-123456789abc",
            )
            .unwrap(),
        };
        let receipt = tokio::time::timeout(
            Duration::from_secs(5),
            emitter.emit(
                &notice,
                &CronLifecycleNudgeTarget::Unconfigured,
                Some(&direct),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(receipt, DeliveryReceipt::RecipientUnavailable);
    }

    #[test]
    fn selector_routes_tmux_for_steer_and_queue_replay() {
        let temporary_root = tempfile::tempdir().expect("temporary selector runtime root");
        let assembly =
            atm_runtime_test_support::open_isolated_sqlite_boundary(temporary_root.path())
                .expect("assemble isolated selector runtime");
        let selector = ReplacementReceivedHookSelector::new(assembly.service_runtime);

        assert!(selector.select_emitter(&tmux_dispatch()).is_some());
        assert!(selector.select_emitter(&queue_dispatch()).is_some());
    }

    #[test]
    fn selector_routes_queue_kind_graft_to_the_graft_emitter() {
        let temporary_root = tempfile::tempdir().expect("temporary selector runtime root");
        let assembly =
            atm_runtime_test_support::open_isolated_sqlite_boundary(temporary_root.path())
                .expect("assemble isolated selector runtime");
        let selector = ReplacementReceivedHookSelector::new(assembly.service_runtime);
        let mut dispatch = queue_dispatch();
        dispatch.target = PostSendBuiltInTarget::Graft(atm_core::boundary::GraftNudgeTarget {
            recipient: dispatch.event.recipient.clone(),
            recipient_team: dispatch.event.recipient_team.clone(),
            rendered_nudge: "<atm>queue</atm>".to_owned(),
        });
        let selected = selector.select_emitter(&dispatch).expect("graft emitter");
        let graft: &dyn AsyncMessageReceivedHookEmitter = &selector.direct.graft;
        assert!(
            std::ptr::addr_eq(selected, graft),
            "queue graft must use the graft emitter"
        );
    }

    fn graft_roster_entry(team: &TeamName, agent: &str, root: &std::path::Path) -> RosterEntry {
        RosterEntry {
            harness_session: None,
            team_name: team.clone(),
            agent_name: agent.parse().expect("agent"),
            member_kind: RosterMemberKind::Permanent,
            harness: RosterHarness::PythonGraft,
            agent_type: AgentType::default(),
            model: atm_core::types::ModelName::default(),
            recipient_pane_id: None,
            metadata_json: {
                let mut metadata = serde_json::Map::new();
                metadata.insert(
                    "workspace_root".to_owned(),
                    serde_json::Value::String(root.display().to_string()),
                );
                metadata
            },
        }
    }

    fn queue_graft_runtime(
        root: &std::path::Path,
    ) -> (
        atm_core::LocalServiceRuntime,
        std::sync::Arc<dyn atm_core::GraftReceiverEndpointStore + Send + Sync>,
        TeamName,
        AgentName,
    ) {
        let assembly = open_isolated_sqlite_boundary(root).expect("assemble isolated runtime");
        let team: TeamName = "test-team".parse().expect("team");
        let recipient: AgentName = "recipient".parse().expect("recipient");
        assembly
            .service_runtime
            .shared_roster_store_arc()
            .save_roster(&RosterSnapshot {
                team_name: team.clone(),
                members: vec![
                    graft_roster_entry(&team, "sender", root),
                    graft_roster_entry(&team, "recipient", root),
                ],
                refreshed_at: None,
            })
            .expect("seed roster");
        let endpoint_store =
            open_graft_receiver_endpoint_store(root.join("runtime").join("mail.sqlite3"))
                .expect("open endpoint store");
        let runtime = assembly
            .service_runtime
            .with_graft_receiver_endpoint_store(endpoint_store.clone());
        (runtime, endpoint_store, team, recipient)
    }

    fn queue_write(
        root: &std::path::Path,
        runtime: &atm_core::LocalServiceRuntime,
        team: &TeamName,
    ) -> atm_core::schema::AtmMessageId {
        let home = root.join("home");
        fs::create_dir_all(&home).expect("home");
        let request = WriteRequest::new(
            home.clone(),
            home,
            "sender".parse().expect("sender"),
            "recipient@test-team",
            team.clone(),
            SendMessageSource::Inline("queued graft body".to_owned()),
            None,
            false,
            None,
            false,
        )
        .expect("write request")
        .with_nudge_mode(NudgeMode::Deferred);
        write_mail_with_runtime(request, &NullObservability, runtime)
            .expect("queue write")
            .persisted_message_id()
    }

    fn rebuilt_queue_dispatch(
        runtime: &atm_core::LocalServiceRuntime,
        member: &MemberKey,
        message_id: AtmMessageId,
    ) -> BuiltInPostSendDispatch {
        let message = load_received_hook_dispatch_message(runtime, member, message_id)
            .expect("load queued message")
            .expect("queued message belongs to member");
        rebuild_received_hook_dispatch(runtime, member, message_id, NudgeKind::Queue, &message)
            .expect("rebuild dispatch")
            .expect("graft dispatch")
    }

    #[tokio::test]
    async fn bare_cli_queue_pull_appends_and_clears_the_exact_pending_marker() {
        let root = tempfile::tempdir().expect("temporary runtime root");
        let (runtime, _endpoint_store, team, recipient) = queue_graft_runtime(root.path());
        let message_id = queue_write(root.path(), &runtime, &team);
        let member = MemberKey::new(team.clone(), recipient.clone());
        let mut dispatch = tmux_dispatch();
        dispatch.kind = NudgeKind::Queue;
        dispatch.target = PostSendBuiltInTarget::QueuePull(QueuePullTarget {
            team: team.clone(),
            agent: recipient.clone(),
            kind: NudgeKind::Queue,
            msg_id: message_id,
            body: "<atm><action>queue</action></atm>".to_owned(),
        });
        let fifo: atm_http_runtime::BareCliFifo = Default::default();
        let drops: atm_http_runtime::BareCliQueueFullDrops = Default::default();
        let selector = ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
            runtime.clone(),
            Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default()),
            RuntimeHealth::default(),
            fifo.clone(),
            drops,
            atm_core::DirectSessionConfig::parse("").unwrap(),
        );

        let path = selector
            .select_emitter(&dispatch)
            .expect("bare-CLI queue-pull emitter")
            .emit_received_message(dispatch, RequestDeadline::after(Duration::from_secs(1)))
            .await
            .expect("queue-pull handoff");
        assert_eq!(path, PostSendEmissionPath::QueuePull);
        let drained =
            atm_http_runtime::drain_bare_cli_messages(&fifo, &member).expect("drain FIFO");
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].msg_id, message_id);
        assert_eq!(drained[0].body, "<atm><action>queue</action></atm>");
        assert!(
            runtime
                .pending_nudge_store()
                .expect("pending store")
                .claim_next_pending(&member)
                .expect("claim query")
                .is_none()
        );
    }

    #[tokio::test]
    async fn bare_cli_steer_queue_pull_appends_and_drains_all_steer_items() {
        let root = tempfile::tempdir().expect("temporary runtime root");
        let (runtime, _endpoint_store, team, recipient) = queue_graft_runtime(root.path());
        let member = MemberKey::new(team.clone(), recipient.clone());
        let fifo: atm_http_runtime::BareCliFifo = Default::default();
        let drops: atm_http_runtime::BareCliQueueFullDrops = Default::default();
        let selector = ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
            runtime,
            Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default()),
            RuntimeHealth::default(),
            fifo.clone(),
            drops,
            atm_core::DirectSessionConfig::parse("").unwrap(),
        );

        for (message_id, body) in [
            (
                "01KZ0000000000000000000001",
                "<atm><action>steer-one</action></atm>",
            ),
            (
                "01KZ0000000000000000000002",
                "<atm><action>steer-two</action></atm>",
            ),
        ] {
            let mut dispatch = tmux_dispatch();
            dispatch.kind = NudgeKind::Steer;
            dispatch.target = PostSendBuiltInTarget::QueuePull(QueuePullTarget {
                team: team.clone(),
                agent: recipient.clone(),
                kind: NudgeKind::Steer,
                msg_id: message_id.parse().expect("message id"),
                body: body.to_owned(),
            });
            selector
                .select_emitter(&dispatch)
                .expect("bare-CLI steer queue-pull emitter")
                .emit_received_message(dispatch, RequestDeadline::after(Duration::from_secs(1)))
                .await
                .expect("steer queue-pull handoff");
        }

        let drained =
            atm_http_runtime::drain_bare_cli_messages(&fifo, &member).expect("drain steer FIFO");
        assert_eq!(drained.len(), 2, "all steer-kind items drain together");
        assert_eq!(drained[0].body, "<atm><action>steer-one</action></atm>");
        assert_eq!(drained[1].body, "<atm><action>steer-two</action></atm>");
        assert!(
            drained
                .iter()
                .all(|message| message.kind == NudgeKind::Steer)
        );
    }

    /// ARCH-QA7-001: the dispatch handed to the emitter is the one
    /// `PreparedWrite::build_received_hook_dispatches` produced, exactly as
    /// `StorageAndNudgeRouter::commit_write` builds it, rather than a
    /// hand-written `QueuePullTarget`. A hand-built dispatch would keep
    /// asserting zero control-path work even if the write pipeline stopped
    /// routing local Immediate bare-CLI writes down the queue-pull channel,
    /// so the borrow count is only meaningful when the whole prepared write
    /// to emitter path is exercised end to end.
    #[tokio::test]
    async fn local_immediate_bare_cli_write_avoids_control_path_marker_work() {
        let root = tempfile::tempdir().expect("temporary runtime root");
        let (base_runtime, _endpoint_store, team, recipient) = queue_graft_runtime(root.path());
        let counting_store = Arc::new(DummyPendingNudgeStore::delegating(
            base_runtime.pending_nudge_store().expect("pending store"),
        ));
        let runtime = base_runtime.with_pending_nudge_store(counting_store.clone());
        let home = root.path().join("home");
        fs::create_dir_all(&home).expect("home");
        let request = WriteRequest::new(
            home.clone(),
            home,
            "sender".parse().expect("sender"),
            "recipient@test-team",
            team.clone(),
            SendMessageSource::Inline("immediate bare CLI body".to_owned()),
            None,
            false,
            None,
            false,
        )
        .expect("immediate write request");

        // Mirrors `StorageAndNudgeRouter::commit_write`: prepare the durable
        // write, build its receiver-hook dispatches from the retained
        // planning data, then finish it. `NudgeMode::Immediate` is the
        // default, so this is the ordinary local `atm send` route.
        let mut prepared = prepare_write_with_runtime(request, &NullObservability, &runtime)
            .expect("prepare local immediate write");
        assert!(prepared.is_newly_persisted());
        let mut dispatches = prepared
            .build_received_hook_dispatches(&runtime)
            .expect("receiver hook dispatches");
        prepared
            .finish(&runtime, &NullObservability)
            .expect("finish local immediate write");
        assert_eq!(
            dispatches.len(),
            1,
            "a local bare-CLI write plans exactly one receiver handoff"
        );
        let dispatch = dispatches.remove(0);
        assert_eq!(
            dispatch.kind,
            NudgeKind::Steer,
            "an Immediate write keeps steer kind; only a Queue-kind handoff clears a marker"
        );
        let queue_pull = match &dispatch.target {
            PostSendBuiltInTarget::QueuePull(target) => target.clone(),
            other => panic!("a bare-CLI recipient must plan a queue-pull handoff, got {other:?}"),
        };
        assert_eq!(queue_pull.agent, recipient);
        assert_eq!(queue_pull.team, team);
        assert!(queue_pull.body.starts_with("<atm"));
        assert!(!queue_pull.body.contains("full immutable body"));

        let fifo: atm_http_runtime::BareCliFifo = Default::default();
        let selector = ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
            runtime,
            Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default()),
            RuntimeHealth::default(),
            fifo.clone(),
            Default::default(),
            atm_core::DirectSessionConfig::parse("").unwrap(),
        );

        selector
            .select_emitter(&dispatch)
            .expect("bare-CLI immediate emitter")
            .emit_received_message(dispatch, RequestDeadline::after(Duration::from_secs(1)))
            .await
            .expect("bare-CLI immediate handoff");

        let member = MemberKey::new(team, recipient);
        let drained =
            atm_http_runtime::drain_bare_cli_messages(&fifo, &member).expect("drain FIFO");
        assert_eq!(
            drained.len(),
            1,
            "the pipeline-built dispatch reached the FIFO, so the borrow counts below \
             describe a delivery that actually happened"
        );
        assert_eq!(drained[0].msg_id, queue_pull.msg_id);

        assert_eq!(
            counting_store.operation_call_count(),
            0,
            "an Immediate bare-CLI write never borrows the pending-marker control path"
        );
        assert_eq!(
            counting_store.operation_call_count(),
            0,
            "an Immediate bare-CLI write never opens an extra marker SQLite transaction"
        );
    }

    #[tokio::test]
    async fn aq25_crit_001_bare_cli_marker_clear_failure_does_not_fail_delivery() {
        let root = tempfile::tempdir().expect("temporary runtime root");
        let (base_runtime, _endpoint_store, team, recipient) = queue_graft_runtime(root.path());
        let base_pending_store = base_runtime.pending_nudge_store().expect("pending store");
        let failing_store = Arc::new(
            DummyPendingNudgeStore::delegating(base_pending_store).with_rearm_failure(
                atm_error::atm_mailbox_write_failed("rearm marker test failure"),
            ),
        );
        let runtime = base_runtime.with_pending_nudge_store(failing_store.clone());
        let message_id = queue_write(root.path(), &runtime, &team);
        let member = MemberKey::new(team.clone(), recipient.clone());
        let mut dispatch = tmux_dispatch();
        dispatch.kind = NudgeKind::Queue;
        dispatch.target = PostSendBuiltInTarget::QueuePull(QueuePullTarget {
            team: team.clone(),
            agent: recipient.clone(),
            kind: NudgeKind::Queue,
            msg_id: message_id,
            body: "<atm><action>queue</action></atm>".to_owned(),
        });
        let fifo: atm_http_runtime::BareCliFifo = Default::default();
        let drops: atm_http_runtime::BareCliQueueFullDrops = Default::default();
        let health = RuntimeHealth::default();
        let selector = ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
            runtime.clone(),
            Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default()),
            health.clone(),
            fifo.clone(),
            drops,
            atm_core::DirectSessionConfig::parse("").unwrap(),
        );

        let path = selector
            .select_emitter(&dispatch)
            .expect("bare-CLI queue-pull emitter")
            .emit_received_message(dispatch, RequestDeadline::after(Duration::from_secs(1)))
            .await
            .expect("a marker-clear failure must not fail an already-successful FIFO handoff");
        assert_eq!(path, PostSendEmissionPath::QueuePull);

        let drained =
            atm_http_runtime::drain_bare_cli_messages(&fifo, &member).expect("drain FIFO");
        assert_eq!(
            drained.len(),
            1,
            "the FIFO append succeeded and must still be observable"
        );
        assert_eq!(drained[0].msg_id, message_id);
        assert_eq!(drained[0].body, "<atm><action>queue</action></atm>");
        assert_eq!(
            failing_store.rearm_call_count(),
            2,
            "the shared helper retries the marker clear exactly once"
        );
        assert_eq!(health.snapshot().graft_queue_handoff_failures_total, 0);
        assert_eq!(health.snapshot().graft_queue_marker_clear_failures_total, 2);
        let claim = runtime
            .pending_nudge_store()
            .expect("pending store")
            .claim_next_pending(&member)
            .expect("claim query")
            .expect(
                "a failed marker clear leaves the durable marker set; bare-CLI members are \
                 never swept, so this is disclosed as an orphaned-marker residual in the \
                 ADR-054 addendum rather than silently retried indefinitely",
            );
        assert_eq!(claim.msg, message_id);
    }

    fn register_test_graft(
        endpoint_store: &Arc<dyn atm_core::GraftReceiverEndpointStore + Send + Sync>,
        team: &TeamName,
        recipient: &AgentName,
    ) {
        endpoint_store
            .register(
                &GraftReceiverRegistration {
                    team: team.clone(),
                    agent: recipient.clone(),
                    endpoint: "127.0.0.1:9".parse().expect("test endpoint"),
                    capability: atm_core::local_http::LocalCapability::generate()
                        .expect("capability"),
                    owner_generation: OwnerGeneration::new("01J00000000000000000000000")
                        .expect("generation"),
                },
                "2020-01-01T00:00:00Z"
                    .parse()
                    .expect("fixed registration time"),
            )
            .expect("register receiver");
    }

    static GRAFT_CALLS: std::sync::Mutex<Vec<BuiltInPostSendDispatch>> =
        std::sync::Mutex::new(Vec::new());

    fn record_graft_delivery(
        _: &atm_core::LocalServiceRuntime,
        dispatch: &BuiltInPostSendDispatch,
        _: RequestDeadline,
    ) -> Result<PostSendEmissionPath, sc_error::Error> {
        GRAFT_CALLS
            .lock()
            .expect("transport capture")
            .push(dispatch.clone());
        Ok(PostSendEmissionPath::GraftPort)
    }

    fn selector_with_test_graft(
        runtime: atm_core::LocalServiceRuntime,
        health: RuntimeHealth,
    ) -> ReplacementReceivedHookSelector {
        let mut selector = ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
            runtime,
            Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default()),
            health,
            Default::default(),
            Default::default(),
            atm_core::DirectSessionConfig::parse("").unwrap(),
        );
        selector.direct.graft.delivery = record_graft_delivery;
        selector
    }

    fn take_graft_calls(
        message_id: atm_core::schema::AtmMessageId,
    ) -> Vec<BuiltInPostSendDispatch> {
        let mut calls = GRAFT_CALLS.lock().expect("transport capture");
        let mut matching = Vec::new();
        calls.retain(|call| {
            if call.event.message_id == message_id {
                matching.push(call.clone());
                false
            } else {
                true
            }
        });
        matching
    }

    #[test]
    fn queue_graft_dispatch_has_expected_target_and_payload() {
        let root = tempfile::tempdir().expect("temporary runtime root");
        let (runtime, endpoint_store, team, recipient) = queue_graft_runtime(root.path());
        register_test_graft(&endpoint_store, &team, &recipient);
        let message_id = queue_write(root.path(), &runtime, &team);
        let member = MemberKey::new(team.clone(), recipient.clone());
        let dispatch = rebuilt_queue_dispatch(&runtime, &member, message_id);
        let selector = ReplacementReceivedHookSelector::new(runtime);
        assert!(
            matches!(&dispatch.target, PostSendBuiltInTarget::Graft(_)),
            "unexpected target: {:?}",
            dispatch.target
        );
        let selected = selector.select_emitter(&dispatch).expect("graft emitter");
        let graft: &dyn AsyncMessageReceivedHookEmitter = &selector.direct.graft;
        assert!(std::ptr::addr_eq(selected, graft));
        assert_eq!(dispatch.kind, NudgeKind::Queue);
        assert_eq!(dispatch.event.message_id, message_id);
        assert_eq!(dispatch.event.description, "queued graft body");
        let PostSendBuiltInTarget::Graft(target) = &dispatch.target else {
            panic!("expected graft target");
        };
        assert_eq!(target.recipient_team, team);
        assert_eq!(target.recipient, recipient);
        assert!(target.rendered_nudge.contains(&message_id.to_string()));
        assert!(target.rendered_nudge.contains("queued graft body"));
    }

    #[tokio::test]
    async fn successful_graft_emitter_rearms_only_the_handed_message() {
        let root = tempfile::tempdir().expect("temporary runtime root");
        let (runtime, endpoint_store, team, recipient) = queue_graft_runtime(root.path());
        register_test_graft(&endpoint_store, &team, &recipient);
        let pending = Arc::new(DummyPendingNudgeStore::delegating(
            runtime.pending_nudge_store().expect("pending store"),
        ));
        let runtime = runtime.with_pending_nudge_store(pending.clone());
        let message_id = queue_write(root.path(), &runtime, &team);
        let other_message_id = queue_write(root.path(), &runtime, &team);
        let member = MemberKey::new(team.clone(), recipient.clone());
        let database = root.path().join("runtime/mail.sqlite3");
        let marker = |id: AtmMessageId| {
            atm_storage_rusqlite::inspect_pending_marker_state_for_test(
                &database,
                team.as_str(),
                recipient.as_str(),
                atm_storage::MessageKey::from(id).as_str(),
            )
            .expect("pending marker")
        };
        let before_other = marker(other_message_id);
        let dispatch = rebuilt_queue_dispatch(&runtime, &member, message_id);
        let health = RuntimeHealth::default();
        let selector = selector_with_test_graft(runtime.clone(), health.clone());
        let result = selector
            .select_emitter(&dispatch)
            .expect("graft emitter")
            .emit_received_message(
                dispatch,
                RequestDeadline::after(atm_storage::testing::HANG_GUARD),
            )
            .await;
        assert_eq!(
            result.expect("successful delivery"),
            PostSendEmissionPath::GraftPort
        );
        let calls = take_graft_calls(message_id);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].event.message_id, message_id);
        let PostSendBuiltInTarget::Graft(target) = &calls[0].target else {
            panic!("expected graft target")
        };
        assert_eq!(target.recipient_team, team);
        assert_eq!(target.recipient, recipient);
        assert!(target.rendered_nudge.contains(&message_id.to_string()));
        assert!(target.rendered_nudge.contains("queued graft body"));
        assert_eq!(health.snapshot().graft_queue_handoff_failures_total, 0);
        assert_eq!(health.snapshot().graft_queue_marker_clear_failures_total, 0);
        let calls = pending.rearm_arguments();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, member);
        assert_eq!(calls[0].1, message_id);
        assert_eq!(marker(message_id).0, Some(calls[0].2.to_string()));
        assert_eq!(
            marker(other_message_id),
            before_other,
            "the other marker is unchanged"
        );
    }

    #[tokio::test]
    async fn successful_graft_emitter_retries_marker_failure_without_failing_delivery() {
        let root = tempfile::tempdir().expect("temporary runtime root");
        let (base_runtime, endpoint_store, team, recipient) = queue_graft_runtime(root.path());
        register_test_graft(&endpoint_store, &team, &recipient);
        let base_pending_store = base_runtime.pending_nudge_store().expect("pending store");
        let failing_store = Arc::new(
            DummyPendingNudgeStore::delegating(base_pending_store).with_rearm_failure(
                atm_error::atm_mailbox_write_failed("rearm marker test failure"),
            ),
        );
        let runtime = base_runtime.with_pending_nudge_store(failing_store.clone());
        let message_id = queue_write(root.path(), &runtime, &team);
        let member = MemberKey::new(team, recipient);
        let dispatch = rebuilt_queue_dispatch(&runtime, &member, message_id);
        let health = RuntimeHealth::default();
        let selector = selector_with_test_graft(runtime.clone(), health.clone());
        let result = selector
            .select_emitter(&dispatch)
            .expect("graft emitter")
            .emit_received_message(
                dispatch,
                RequestDeadline::after(atm_storage::testing::HANG_GUARD),
            )
            .await;
        assert_eq!(
            result.expect("marker failure does not fail delivery"),
            PostSendEmissionPath::GraftPort
        );
        let calls = take_graft_calls(message_id);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].event.message_id, message_id);
        assert_eq!(failing_store.rearm_call_count(), 2);
        assert_eq!(health.snapshot().graft_queue_handoff_failures_total, 0);
        assert_eq!(health.snapshot().graft_queue_marker_clear_failures_total, 2);
        let claim = runtime
            .pending_nudge_store()
            .expect("pending store")
            .claim_next_pending(&member)
            .expect("claim query")
            .expect("failed marker clear leaves marker set");
        assert_eq!(claim.msg, message_id);
    }

    #[tokio::test]
    async fn failed_queue_graft_handoff_retains_marker_at_attempt_zero() {
        let root = tempfile::tempdir().expect("temporary runtime root");
        let (runtime, endpoint_store, team, recipient) = queue_graft_runtime(root.path());
        let endpoint = "127.0.0.1:9".parse().expect("test endpoint");
        endpoint_store
            .register(
                &GraftReceiverRegistration {
                    team: team.clone(),
                    agent: recipient.clone(),
                    endpoint,
                    capability: atm_core::local_http::LocalCapability::generate()
                        .expect("capability"),
                    owner_generation: OwnerGeneration::new("01J00000000000000000000000")
                        .expect("generation"),
                },
                atm_core::types::IsoTimestamp::now().into_inner(),
            )
            .expect("register unavailable receiver");

        let message_id = queue_write(root.path(), &runtime, &team);
        let member = MemberKey::new(team.clone(), recipient.clone());
        let dispatch = rebuilt_queue_dispatch(&runtime, &member, message_id);
        let health = RuntimeHealth::default();
        let emitter = PublishedGraftReceivedHook::failing_for_test(runtime.clone(), health.clone());
        let error = emitter
            .emit_received_message(
                dispatch,
                RequestDeadline::after(std::time::Duration::from_secs(1)),
            )
            .await
            .expect_err("unavailable graft must fail");
        assert_eq!(error.code(), atm_error::ATM_POST_SEND_GRAFT_UNAVAILABLE);
        assert_eq!(health.snapshot().graft_queue_handoff_failures_total, 1);
        let store = runtime.pending_nudge_store().expect("pending store");
        assert!(
            store
                .list_pending_members()
                .expect("pending members")
                .contains(&member)
        );
        let claim = store
            .claim_next_pending(&member)
            .expect("claim query")
            .expect("failed handoff remains claimable");
        assert_eq!(claim.msg, message_id);
        assert_eq!(
            claim.attempt, 0,
            "write-time failure does not increment attempts"
        );
        store
            .release_pending(&member, &claim)
            .expect("restore test claim");
    }

    #[tokio::test]
    async fn sweep_dispatched_queue_graft_failure_reports_for_caller_requeue() {
        let root = tempfile::tempdir().expect("temporary runtime root");
        let (runtime, endpoint_store, team, recipient) = queue_graft_runtime(root.path());
        let endpoint = "127.0.0.1:9".parse().expect("test endpoint");
        endpoint_store
            .register(
                &GraftReceiverRegistration {
                    team: team.clone(),
                    agent: recipient.clone(),
                    endpoint,
                    capability: atm_core::local_http::LocalCapability::generate()
                        .expect("capability"),
                    owner_generation: OwnerGeneration::new("01J00000000000000000000000")
                        .expect("generation"),
                },
                atm_core::types::IsoTimestamp::now().into_inner(),
            )
            .expect("register unavailable receiver");

        let message_id = queue_write(root.path(), &runtime, &team);
        let member = MemberKey::new(team.clone(), recipient.clone());
        let dispatch = rebuilt_queue_dispatch(&runtime, &member, message_id);
        let claim = runtime
            .pending_nudge_store()
            .expect("pending store")
            .claim_next_pending(&member)
            .expect("claim query")
            .expect("sweep claim");
        let health = RuntimeHealth::default();
        let emitter = PublishedGraftReceivedHook::failing_for_test(runtime.clone(), health.clone());
        let error = emitter
            .emit_received_message(dispatch, RequestDeadline::after(Duration::from_secs(1)))
            .await
            .expect_err("unavailable graft must be reported to sweep caller");
        assert_eq!(error.code(), atm_error::ATM_POST_SEND_GRAFT_UNAVAILABLE);
        assert_eq!(health.snapshot().graft_queue_handoff_failures_total, 1);
        runtime
            .pending_nudge_store()
            .expect("pending store")
            .requeue_pending(&member, &claim)
            .expect("AQ3 caller owns requeue");
    }

    #[tokio::test]
    async fn selector_routes_both_herdr_kinds_through_the_injected_adapter() {
        let temporary_root = tempfile::tempdir().expect("temporary selector runtime root");
        let assembly =
            atm_runtime_test_support::open_isolated_sqlite_boundary(temporary_root.path())
                .expect("assemble isolated selector runtime");
        let fake = std::sync::Arc::new(atm_herdr::testing::FakeHerdrProcessAdapter::default());
        let selector = ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
            assembly.service_runtime,
            fake.clone(),
            RuntimeHealth::default(),
            Default::default(),
            Default::default(),
            atm_core::DirectSessionConfig::parse("").unwrap(),
        );
        for kind in [NudgeKind::Steer, NudgeKind::Queue] {
            let emitter = selector
                .select_emitter(&herdr_dispatch(kind))
                .expect("Herdr local steer must be selected");
            assert_eq!(
                emitter
                    .emit_received_message(
                        herdr_dispatch(kind),
                        RequestDeadline::after(Duration::from_secs(1))
                    )
                    .await
                    .expect("fake Herdr accepts prompt"),
                atm_core::boundary::PostSendEmissionPath::LocalHerdr
            );
        }
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|call| matches!(
            call,
            atm_herdr::testing::FakeHerdrCall::Prompt {
                session: Some(_),
                text,
                ..
            }
                if text == "test"
        )));
    }

    #[test]
    fn structured_herdr_outcomes_preserve_each_d8_condition() {
        use atm_herdr::HerdrError;
        assert_eq!(
            HerdrError::AgentBlocked.emission_outcome(),
            "blocked_before_input"
        );
        assert_eq!(
            HerdrError::AgentNotFound.emission_outcome(),
            "target_not_present"
        );
        assert_eq!(HerdrError::AgentNotReady.emission_outcome(), "not_ready");
        assert_ne!(
            HerdrError::ProtocolMismatch {
                message: String::new(),
            }
            .emission_outcome(),
            "advisory_failure"
        );
        assert_eq!(HerdrError::TimedOut.emission_outcome(), "timed_out");
        assert_eq!(
            HerdrError::Unavailable {
                retry_after: Duration::from_secs(1),
            }
            .emission_outcome(),
            "breaker_unavailable"
        );
    }

    #[tokio::test]
    async fn expired_hook_budget_does_not_start_a_tmux_process() {
        let error = TokioTmuxReceivedHook
            .emit_received_message(tmux_dispatch(), RequestDeadline::after(Duration::ZERO))
            .await
            .expect_err("expired deadline must fail before command spawn");

        assert!(error.message().contains("deadline expired"));
    }

    #[cfg(feature = "benchmark-harness")]
    #[test]
    fn benchmark_mode_is_explicit_and_disabled_selector_is_empty() {
        assert_eq!(
            BenchmarkHookMode::parse("active").expect("active mode"),
            BenchmarkHookMode::Active
        );
        assert_eq!(
            BenchmarkHookMode::parse("disabled").expect("disabled mode"),
            BenchmarkHookMode::Disabled
        );
        assert!(BenchmarkHookMode::parse("unexpected").is_err());
        assert!(
            DisabledReceivedHookSelector
                .select_emitter(&tmux_dispatch())
                .is_none()
        );
    }
}
