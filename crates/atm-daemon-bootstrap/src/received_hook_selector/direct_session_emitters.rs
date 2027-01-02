use super::*;

use std::collections::{HashMap, hash_map::Entry};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use atm_core::DirectSessionConfig;
use atm_core::boundary::{DirectSessionTarget, MailboxConsumptionObserver, MemberKey};
use atm_core::types::{AgentName, TeamName};
use atm_storage::contract::CodexThreadId;
use sc_error::Error;

#[derive(Debug)]
enum DirectSessionError {
    #[cfg(unix)]
    SocketMissing(String),
    #[cfg(unix)]
    SessionProcessDead,
    #[cfg(not(unix))]
    SocketUnsupported,
    #[cfg(unix)]
    SocketIo {
        source: io::Error,
        wrote_bytes: bool,
    },
    CodexBinaryNotFound(String, io::Error),
    CodexStaleSession,
    CodexFailed(ExitStatus),
    Process(io::Error),
    Deadline {
        possible_handoff: bool,
    },
}

impl DirectSessionError {
    fn report(self) -> (Error, bool) {
        use atm_error::*;
        match self {
            #[cfg(unix)]
            Self::SocketMissing(detail) => (atm_claude_socket_unavailable(detail), false),
            #[cfg(unix)]
            Self::SessionProcessDead => (
                atm_claude_pid_not_alive("socket stem does not name a live pid"),
                false,
            ),
            #[cfg(not(unix))]
            Self::SocketUnsupported => (atm_claude_socket_unsupported_platform(), false),
            #[cfg(unix)]
            Self::SocketIo {
                source,
                wrote_bytes: true,
            } => (
                atm_claude_socket_write_failed(source.to_string()).with_source(source),
                true,
            ),
            #[cfg(unix)]
            Self::SocketIo {
                source,
                wrote_bytes: false,
            } => (
                atm_claude_socket_unavailable(source.to_string()).with_source(source),
                false,
            ),
            Self::CodexBinaryNotFound(searched, source) => (
                atm_codex_binary_not_found(searched).with_source(source),
                false,
            ),
            Self::CodexStaleSession => (atm_codex_stale_session("no rollout found"), false),
            Self::CodexFailed(status) => (
                atm_daemon_may_have_executed(format!("codex queue ended with {status}")),
                true,
            ),
            Self::Process(source) => (
                atm_daemon_may_have_executed("codex queue child result unavailable")
                    .with_source(source),
                true,
            ),
            Self::Deadline {
                possible_handoff: true,
            } => (
                atm_daemon_may_have_executed("direct session handoff deadline expired"),
                true,
            ),
            Self::Deadline {
                possible_handoff: false,
            } => (
                atm_wait_timeout("direct session deadline expired before handoff"),
                false,
            ),
        }
    }
}

#[cfg(unix)]
use claude_socket::{SocketWrite, daemon_uid, post_claude_socket};

#[cfg(unix)]
mod claude_socket {
    use super::DirectSessionError;
    use atm_core::RequestDeadline;
    use std::{io, path::Path};

    pub(super) fn daemon_uid() -> u32 {
        rustix::process::geteuid().as_raw()
    }

    pub(super) type SocketWrite = fn(&tokio::net::UnixStream, &[u8]) -> io::Result<usize>;

    pub(super) async fn post_claude_socket(
        socket_path: &Path,
        pid: Option<u32>,
        text: &str,
        deadline: RequestDeadline,
        probe: &dyn atm_core::process::ProcessProbe,
        daemon_uid: fn() -> u32,
        write_socket: SocketWrite,
    ) -> Result<(), DirectSessionError> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};

        let mut written = 0;
        let remaining = deadline.remaining().ok_or(DirectSessionError::Deadline {
            possible_handoff: false,
        })?;
        let write = tokio::time::timeout(remaining, async {
            let metadata = tokio::fs::symlink_metadata(socket_path)
                .await
                .map_err(|source| DirectSessionError::SocketMissing(source.to_string()))?;
            if !metadata.file_type().is_socket() || metadata.uid() != daemon_uid() {
                return Err(DirectSessionError::SocketMissing(
                    "expected a socket owned by the daemon user".to_owned(),
                ));
            }
            if pid.is_some_and(|pid| {
                probe.pid_presence(pid) == atm_storage::contract::HarnessProcessStatus::Gone
            }) {
                return Err(DirectSessionError::SessionProcessDead);
            }
            let stream = tokio::net::UnixStream::connect(socket_path)
                .await
                .map_err(|source| DirectSessionError::SocketIo {
                    source,
                    wrote_bytes: false,
                })?;
            let mut line = serde_json::to_string(&serde_json::json!({
                "type": "user",
                "message": { "role": "user", "content": text },
            }))
            .map_err(|error| DirectSessionError::SocketIo {
                source: error.into(),
                wrote_bytes: false,
            })?;
            line.push('\n');
            write_line_with(stream, line.as_bytes(), &mut written, write_socket)
                .await
                .map_err(|source| DirectSessionError::SocketIo {
                    source,
                    wrote_bytes: written != 0,
                })
        })
        .await;
        write.unwrap_or(Err(DirectSessionError::Deadline {
            possible_handoff: written != 0,
        }))
    }

    async fn write_line_with(
        mut stream: tokio::net::UnixStream,
        line: &[u8],
        written: &mut usize,
        mut write: impl FnMut(&tokio::net::UnixStream, &[u8]) -> io::Result<usize>,
    ) -> io::Result<()> {
        use tokio::io::AsyncWriteExt;
        while *written < line.len() {
            stream.writable().await?;
            match write(&stream, &line[*written..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => *written += count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        stream.shutdown().await
    }
}

#[cfg(not(unix))]
mod claude_socket {
    use super::DirectSessionError;

    pub(super) fn post_claude_socket(_path: &std::path::Path) -> Result<(), DirectSessionError> {
        Err(DirectSessionError::SocketUnsupported)
    }
}

pub(super) enum DirectAttempt {
    Delivered(PostSendEmissionPath),
    Fallback,
    Unknown(Error),
}

#[derive(Clone)]
pub(crate) struct DirectSessionReceivedHook {
    pub(super) config: DirectSessionConfig,
    pub(super) tmux: TokioTmuxReceivedHook,
    pub(super) herdr: HerdrReceivedHook,
    pub(super) graft: PublishedGraftReceivedHook,
    pub(super) queue_pull: PullPendingReceivedHook,
    #[cfg(unix)]
    daemon_uid: fn() -> u32,
    #[cfg(unix)]
    write_socket: SocketWrite,
    child_env: Vec<(OsString, OsString)>,
    #[cfg(test)]
    process_gate: Option<Arc<tests::ProcessGate>>,
    codex_pending: Arc<Mutex<HashMap<String, PendingEnqueue>>>,
}

struct PendingEnqueue {
    member: MemberKey,
    in_flight: bool,
    coalesced_logged: bool,
}

struct EnqueueReservation<'a> {
    pending: &'a Mutex<HashMap<String, PendingEnqueue>>,
    thread: &'a str,
    proven_no_handoff: bool,
}

impl Drop for EnqueueReservation<'_> {
    fn drop(&mut self) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if self.proven_no_handoff {
            pending.remove(self.thread);
        } else if let Some(entry) = pending.get_mut(self.thread) {
            entry.in_flight = false;
        }
    }
}

impl boundary::sealed::Sealed for DirectSessionReceivedHook {}

impl MailboxConsumptionObserver for DirectSessionReceivedHook {
    fn member_consumed(&self, team: &TeamName, member: &AgentName) {
        self.codex_pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, entry| {
                entry.in_flight || entry.member.team() != team || entry.member.agent() != member
            });
    }
}

impl DirectSessionReceivedHook {
    pub(super) fn new(
        config: DirectSessionConfig,
        tmux: TokioTmuxReceivedHook,
        herdr: HerdrReceivedHook,
        graft: PublishedGraftReceivedHook,
        queue_pull: PullPendingReceivedHook,
    ) -> Self {
        Self {
            config,
            tmux,
            herdr,
            graft,
            queue_pull,
            #[cfg(unix)]
            daemon_uid,
            #[cfg(unix)]
            write_socket: tokio::net::UnixStream::try_write,
            child_env: Vec::new(),
            #[cfg(test)]
            process_gate: None,
            codex_pending: Default::default(),
        }
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn set_child_env(&mut self, env: Vec<(OsString, OsString)>) {
        self.child_env = env;
    }

    pub(super) fn enabled(&self, target: &DirectSessionTarget) -> bool {
        match target {
            DirectSessionTarget::ClaudeSocket { .. } => self.config.claude_socket_enabled,
            DirectSessionTarget::CodexQueue { .. } => self.config.codex_queue_enabled,
        }
    }

    fn reserve_codex<'a>(
        &'a self,
        thread: &'a str,
        team: &TeamName,
        member: &AgentName,
    ) -> Option<EnqueueReservation<'a>> {
        let mut pending = self
            .codex_pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match pending.entry(thread.to_owned()) {
            Entry::Vacant(slot) => {
                slot.insert(PendingEnqueue {
                    member: MemberKey::new(team.clone(), member.clone()),
                    in_flight: true,
                    coalesced_logged: false,
                });
                Some(EnqueueReservation {
                    pending: &self.codex_pending,
                    thread,
                    proven_no_handoff: false,
                })
            }
            Entry::Occupied(mut slot) => {
                if !slot.get().coalesced_logged {
                    slot.get_mut().coalesced_logged = true;
                    tracing::info!(%member, harness = "codex", outcome = "coalesced", "Codex queue handoff is outstanding");
                }
                None
            }
        }
    }

    async fn run_codex_queue(
        &self,
        thread: &CodexThreadId,
        text: &str,
        deadline: RequestDeadline,
    ) -> Result<(), DirectSessionError> {
        let binary = self.config.codex_binary.as_deref();
        let message = format!("--message={text}");
        let args = ["queue", "--thread", thread.as_str(), &message].map(OsStr::new);
        let program = binary.map_or(OsStr::new("codex"), Path::as_os_str);
        let run = || run_bounded_process(program, &args, &self.child_env, deadline);
        #[cfg(test)]
        let result = match &self.process_gate {
            Some(gate) => gate.run(program, &args, &self.child_env).await,
            None => run().await,
        };
        #[cfg(not(test))]
        let result = run().await;
        let exit = result.map_err(|error| match error {
            ProcessError::BeforeStart => DirectSessionError::Deadline {
                possible_handoff: false,
            },
            ProcessError::Spawn(source) => DirectSessionError::CodexBinaryNotFound(
                binary.map_or_else(|| "PATH".to_owned(), |path| path.display().to_string()),
                source,
            ),
            ProcessError::Wait(source) => DirectSessionError::Process(source),
            ProcessError::Expired(status) => DirectSessionError::CodexFailed(status),
        })?;
        if exit.status.success() {
            Ok(())
        } else if exit.status.code() == Some(1) && exit.stderr.contains("no rollout found") {
            Err(DirectSessionError::CodexStaleSession)
        } else {
            Err(DirectSessionError::CodexFailed(exit.status))
        }
    }

    pub(super) async fn attempt(
        &self,
        target: &DirectSessionTarget,
        team: &TeamName,
        member: &AgentName,
        text: &str,
        deadline: RequestDeadline,
    ) -> DirectAttempt {
        let Some(remaining) = deadline.remaining() else {
            return DirectAttempt::Fallback;
        };
        let budget = (remaining / 2).min(Duration::from_secs(5));
        let deadline = deadline.minus(remaining - budget);
        let (harness, path, result, mut reservation) = match target {
            DirectSessionTarget::ClaudeSocket { socket_path, pid } => {
                #[cfg(unix)]
                let result = post_claude_socket(
                    socket_path,
                    *pid,
                    text,
                    deadline,
                    self.queue_pull.service_runtime.process_probe(),
                    self.daemon_uid,
                    self.write_socket,
                )
                .await;
                #[cfg(not(unix))]
                let result = {
                    let _ = pid;
                    claude_socket::post_claude_socket(socket_path)
                };
                ("claude", PostSendEmissionPath::ClaudeSocket, result, None)
            }
            DirectSessionTarget::CodexQueue { thread } => {
                let Some(reservation) = self.reserve_codex(thread.as_str(), team, member) else {
                    return DirectAttempt::Delivered(PostSendEmissionPath::CodexQueue);
                };
                let result = self.run_codex_queue(thread, text, deadline).await;
                (
                    "codex",
                    PostSendEmissionPath::CodexQueue,
                    result,
                    Some(reservation),
                )
            }
        };
        match result {
            Ok(()) => DirectAttempt::Delivered(path),
            Err(failure) => {
                let (error, possible_handoff) = failure.report();
                let outcome = if possible_handoff {
                    "unknown"
                } else {
                    "fallback"
                };
                tracing::warn!(%member, harness, outcome, error_code = %error.code(), "direct session handoff failed");
                if possible_handoff {
                    DirectAttempt::Unknown(error)
                } else {
                    if let Some(reservation) = reservation.as_mut() {
                        reservation.proven_no_handoff = true;
                    }
                    DirectAttempt::Fallback
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::fake_codex_binary;
    use atm_core::boundary::{CronNoticeKey, QueuePullTarget};
    use atm_core::test_support::HANG_GUARD;
    use atm_herdr::testing::FakeHerdrProcessAdapter;
    use atm_storage::{CronGeneration, CronScheduleId, DeliveryReceipt};
    use std::path::PathBuf;
    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::sync::Notify;

    #[derive(Default)]
    pub(super) struct ProcessGate {
        ready: Notify,
        expire: Notify,
        reaped: Mutex<Option<ExitStatus>>,
    }

    impl ProcessGate {
        pub(super) async fn run(
            &self,
            program: &OsStr,
            args: &[&OsStr],
            env: &[(OsString, OsString)],
        ) -> Result<ProcessExit, ProcessError> {
            let mut child = spawn_receiver_process(program, args, env)?;
            let _stdin = child.stdin.take();
            let mut stderr = BufReader::new(child.stderr.take().unwrap());
            let output = collect_process(
                &mut child,
                async {
                    let mut line = String::new();
                    bounded(stderr.read_line(&mut line)).await?;
                    assert_eq!(line.trim(), "fake-codex-ready");
                    self.ready.notify_one();
                    read_process_stderr(stderr).await
                },
                self.expire.notified(),
            )
            .await;
            if let Err(ProcessError::Expired(status)) = &output {
                assert_eq!(child.try_wait().unwrap(), Some(*status));
                *self.reaped.lock().unwrap() = Some(*status);
            }
            output
        }
    }

    async fn bounded<T>(operation: impl Future<Output = T>) -> T {
        tokio::time::timeout(HANG_GUARD, operation).await.unwrap()
    }

    fn deadline() -> RequestDeadline {
        RequestDeadline::after(HANG_GUARD)
    }

    fn fixture(
        root: &TempDir,
        mode: &str,
    ) -> (
        ReplacementReceivedHookSelector,
        Arc<FakeHerdrProcessAdapter>,
        PathBuf,
    ) {
        let runtime = atm_runtime_test_support::open_isolated_sqlite_boundary(root.path())
            .unwrap()
            .service_runtime;
        let fake = Arc::new(FakeHerdrProcessAdapter::default());
        let binary = fake_codex_binary().unwrap();
        let path = root.path().join("argv.jsonl");
        let config_path = root.path().join(".atm.toml");
        std::fs::write(
            &config_path,
            format!(
                "[codex]\nbinary_path = {}\n",
                serde_json::to_string(&binary).unwrap()
            ),
        )
        .unwrap();
        let home = root.path().to_str().unwrap();
        let env = atm_core::test_support::FakeEnvSource::new([
            ("HOME", Some(home)),
            ("USERPROFILE", Some(home)),
        ]);
        let mut selector = ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
            runtime,
            fake.clone(),
            RuntimeHealth::default(),
            Default::default(),
            Default::default(),
            crate::direct_session_config::daemon_direct_session_config(&env).unwrap(),
        );
        selector.direct.child_env = vec![
            ("FAKE_CODEX_MODE".into(), mode.into()),
            ("FAKE_CODEX_RECORD".into(), path.clone().into_os_string()),
        ];
        (selector, fake, path)
    }

    #[cfg(unix)]
    fn set_presence(
        selector: &mut ReplacementReceivedHookSelector,
        presence: atm_storage::contract::HarnessProcessStatus,
    ) {
        let runtime = &mut selector.direct.queue_pull.service_runtime;
        *runtime = runtime.clone().with_process_probe(Arc::new(
            atm_core::test_support::FixedProcessProbe {
                presence,
                identity: None,
            },
        ));
    }

    fn codex_target() -> DirectSessionTarget {
        DirectSessionTarget::CodexQueue {
            thread: CodexThreadId::parse("12345678-1234-1234-1234-123456789abc").unwrap(),
        }
    }

    fn dispatch(kind: NudgeKind, target: DirectSessionTarget) -> BuiltInPostSendDispatch {
        let mut dispatch = super::super::tests::herdr_dispatch(kind);
        dispatch.direct = Some(target);
        dispatch
    }

    async fn send(
        selector: &ReplacementReceivedHookSelector,
        dispatch: BuiltInPostSendDispatch,
    ) -> Result<PostSendEmissionPath, Error> {
        let emitter = selector.select_emitter(&dispatch).unwrap();
        bounded(emitter.emit_received_message(dispatch, deadline())).await
    }

    fn records(path: &Path) -> Vec<Vec<String>> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn codex_argument_is_single_item_and_concurrent_enqueues_coalesce_until_consumption() {
        let root = tempfile::tempdir().unwrap();
        let (selector, fake, record) = fixture(&root, "ok");
        let mut dispatch = dispatch(NudgeKind::Queue, codex_target());
        let PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Herdr(target)) =
            &mut dispatch.target
        else {
            panic!("expected Herdr fallback");
        };
        target.rendered_nudge = "--resume x".to_owned();
        let barrier = tokio::sync::Barrier::new(2);
        let send_at_barrier = || async {
            bounded(barrier.wait()).await;
            send(&selector, dispatch.clone()).await.unwrap()
        };
        assert_eq!(
            tokio::join!(send_at_barrier(), send_at_barrier()),
            (
                PostSendEmissionPath::CodexQueue,
                PostSendEmissionPath::CodexQueue
            )
        );
        for _ in 0..100 {
            assert_eq!(
                send(&selector, dispatch.clone()).await.unwrap(),
                PostSendEmissionPath::CodexQueue
            );
        }
        assert_eq!(
            records(&record),
            [[
                "queue",
                "--thread",
                "12345678-1234-1234-1234-123456789abc",
                "--message=--resume x"
            ]]
        );
        let observer = selector.mailbox_consumption_observer().unwrap();
        observer.member_consumed(
            &dispatch.event.recipient_team,
            &"another-member".parse().unwrap(),
        );
        send(&selector, dispatch.clone()).await.unwrap();
        assert_eq!(records(&record).len(), 1);
        observer.member_consumed(&dispatch.event.recipient_team, &dispatch.event.recipient);
        send(&selector, dispatch).await.unwrap();
        assert_eq!(records(&record).len(), 2);
        assert!(fake.calls().is_empty());
    }

    #[tokio::test]
    async fn codex_stale_or_missing_binary_falls_back_and_unknown_exit_does_not() {
        for (mode, unknown) in [("stale", false), ("ok", false), ("unknown", true)] {
            let root = tempfile::tempdir().unwrap();
            let (mut selector, fake, _) = fixture(&root, mode);
            if mode == "ok" {
                selector.direct.config.codex_binary = Some(root.path().join("no-codex"));
            }
            let result = send(&selector, dispatch(NudgeKind::Queue, codex_target())).await;
            if unknown {
                assert!(
                    result
                        .unwrap_err()
                        .is(atm_error::ATM_DAEMON_MAY_HAVE_EXECUTED)
                );
                assert!(fake.calls().is_empty());
            } else {
                assert_eq!(result.unwrap(), PostSendEmissionPath::LocalHerdr);
                assert_eq!(fake.calls().len(), 1);
            }
        }
    }

    fn stopped_notice() -> CronLifecycleNudge {
        CronLifecycleNudge {
            key: CronNoticeKey {
                schedule_id: CronScheduleId::new(1),
                generation: CronGeneration::FIRST,
                transition_seq: 1,
            },
            recipient: "recipient".parse().unwrap(),
            team: "example".parse().unwrap(),
            rendered_nudge: "cron stopped".to_owned(),
        }
    }

    #[tokio::test]
    async fn cron_uses_its_configured_fallback_after_proven_no_handoff() {
        for mode in ["stale", "missing-binary", "missing-socket", "dead-session"] {
            let root = tempfile::tempdir().unwrap();
            let (mut selector, fake, _) = fixture(&root, "stale");
            let socket_path = root.path().join("123.sock");
            #[cfg(unix)]
            let _listener = if mode == "dead-session" {
                set_presence(
                    &mut selector,
                    atm_storage::contract::HarnessProcessStatus::Gone,
                );
                Some(tokio::net::UnixListener::bind(&socket_path).unwrap())
            } else {
                None
            };
            let direct = match mode {
                "missing-binary" => {
                    selector.direct.config.codex_binary = Some(root.path().join("no-codex"));
                    codex_target()
                }
                "stale" => codex_target(),
                _ => DirectSessionTarget::ClaudeSocket {
                    socket_path,
                    pid: Some(123),
                },
            };
            let dispatch = dispatch(NudgeKind::Steer, direct.clone());
            let PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Herdr(target)) =
                dispatch.target
            else {
                panic!("expected Herdr fallback");
            };
            let notice = stopped_notice();
            let target = CronLifecycleNudgeTarget::Herdr(target);
            let receipt = bounded(selector.emit(&notice, &target, Some(&direct)))
                .await
                .unwrap();
            assert!(
                matches!(receipt, DeliveryReceipt::Accepted { .. }),
                "{mode}"
            );
            assert_eq!(fake.calls().len(), 1, "{mode}");
        }
    }

    #[tokio::test]
    async fn cron_expiry_after_fake_codex_started_reaps_child_without_fallback() {
        let root = tempfile::tempdir().unwrap();
        let (mut selector, fake, record) = fixture(&root, "enqueued-hang");
        let gate = Arc::new(ProcessGate::default());
        selector.direct.process_gate = Some(gate.clone());
        let notice = stopped_notice();
        let dispatch = dispatch(NudgeKind::Steer, codex_target());
        let PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Herdr(target)) =
            dispatch.target
        else {
            panic!("expected Herdr fallback");
        };
        let target = CronLifecycleNudgeTarget::Herdr(target);
        let direct = codex_target();
        let (receipt, ()) = bounded(async {
            tokio::join!(selector.emit(&notice, &target, Some(&direct)), async {
                bounded(gate.ready.notified()).await;
                assert_eq!(records(&record).len(), 1);
                gate.expire.notify_one();
            })
        })
        .await;
        let DeliveryReceipt::Unknown { retry_cause } = receipt.unwrap() else {
            panic!("a started and killed child can have handed off");
        };
        assert_eq!(
            retry_cause.as_str(),
            "direct session handoff result is unknown"
        );
        assert!(
            !gate
                .reaped
                .lock()
                .unwrap()
                .expect("child was reaped")
                .success()
        );
        assert!(fake.calls().is_empty());
    }

    #[tokio::test]
    async fn queue_replay_rearms_the_marker_for_direct_success_and_successful_fallback() {
        use atm_core::delivery_channel::test_backend_type_metadata;
        use atm_core::observability::NullObservability;
        use atm_core::protocol::{HarnessIdentity, LaunchKind, SessionState};
        use atm_core::send::{NudgeMode, SendMessageSource, WriteRequest, write_mail_with_runtime};
        use atm_herdr::{AgentSnapshot, HerdrListOutcome};

        for (mode, preenqueue, fallback_calls) in
            [("ok", false, 0), ("ok", true, 0), ("stale", false, 1)]
        {
            let root = tempfile::tempdir().unwrap();
            let (selector, fake, record) = fixture(&root, mode);
            let runtime = selector.direct.queue_pull.service_runtime.clone();
            let team: TeamName = "replay-test".parse().unwrap();
            let recipient: AgentName = "receiver".parse().unwrap();
            let member = MemberKey::new(team.clone(), recipient.clone());
            let row = boundary::RosterEntry {
                harness_session: None,
                team_name: team.clone(),
                agent_name: recipient.clone(),
                member_kind: boundary::RosterMemberKind::Permanent,
                harness: boundary::RosterHarness::CodexCli,
                agent_type: Default::default(),
                model: Default::default(),
                recipient_pane_id: None,
                metadata_json: test_backend_type_metadata("herdr"),
            };
            let roster = runtime.shared_roster_store_arc();
            roster
                .save_roster(&atm_storage::RosterSnapshot {
                    team_name: team.clone(),
                    members: vec![row],
                    refreshed_at: None,
                })
                .unwrap();
            let DirectSessionTarget::CodexQueue { thread } = codex_target() else {
                unreachable!()
            };
            let observed_at = "2026-01-01T00:00:00Z".parse().unwrap();
            assert_eq!(
                runtime
                    .report_harness_session(
                        &team,
                        &recipient,
                        HarnessIdentity {
                            harness: boundary::RosterHarness::CodexCli,
                            pid: None,
                            process_started_at: None,
                            process_name: None,
                            session_id: atm_core::types::SessionId::new(thread.as_str()).unwrap(),
                            session_state: SessionState::Running,
                            launch: LaunchKind::Herdr,
                            product: None,
                            host: None,
                            observed_at,
                            changed_at: observed_at,
                            delivery: Default::default(),
                        }
                    )
                    .map(|outcome| outcome.duplicate),
                Some(false),
            );

            let home = root.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            let request = WriteRequest::new(
                home.clone(),
                home.clone(),
                "sender".parse().unwrap(),
                "receiver@replay-test",
                team,
                SendMessageSource::Inline("pending replay".to_owned()),
                None,
                false,
                None,
                false,
            )
            .unwrap()
            .with_nudge_mode(NudgeMode::Deferred);
            let id = write_mail_with_runtime(request, &NullObservability, &runtime)
                .unwrap()
                .persisted_message_id();
            let pending = runtime.pending_nudge_store().unwrap();
            assert!(
                pending
                    .mark_pending(&member, &id, "2026-01-01T00:00:00Z".parse().unwrap())
                    .unwrap()
            );
            fake.queue_list_result(Ok(HerdrListOutcome {
                agents: vec![AgentSnapshot {
                    name: Some(recipient.to_string()),
                    pane_id: None,
                    status: atm_herdr::HerdrAgentStatus::Idle,
                    workspace_id: None,
                }],
            }));
            if preenqueue {
                let mut first = dispatch(NudgeKind::Steer, codex_target());
                first.event.recipient_team = member.team().clone();
                first.event.recipient = member.agent().clone();
                assert_eq!(
                    send(&selector, first).await.unwrap(),
                    PostSendEmissionPath::CodexQueue
                );
            }
            let pump = atm_http_runtime::HerdrQueueWakePump::new(
                runtime,
                Arc::new(selector),
                RuntimeHealth::default(),
                fake.clone(),
            )
            .with_daemon_home(home)
            .with_clock(Arc::new(|| "2099-01-01T00:00:00Z".parse().unwrap()));
            bounded(pump.tick_once()).await;
            assert_eq!(records(&record).len(), 1);
            assert_eq!(
                fake.calls()
                    .iter()
                    .filter(|call| matches!(call, atm_herdr::testing::FakeHerdrCall::Prompt { .. }))
                    .count(),
                fallback_calls
            );
            assert!(pending.claim_next_pending(&member).unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn successful_codex_delivery_skips_the_bare_queue_fifo() {
        let root = tempfile::tempdir().unwrap();
        let (mut selector, _, _) = fixture(&root, "ok");
        let mut dispatch = dispatch(NudgeKind::Steer, codex_target());
        let event = &dispatch.event;
        dispatch.target = PostSendBuiltInTarget::QueuePull(QueuePullTarget {
            team: event.recipient_team.clone(),
            agent: event.recipient.clone(),
            kind: dispatch.kind,
            msg_id: event.message_id,
            body: "one wake".to_owned(),
        });
        assert_eq!(
            send(&selector, dispatch.clone()).await.unwrap(),
            PostSendEmissionPath::CodexQueue
        );
        assert!(
            selector
                .direct
                .queue_pull
                .bare_cli_fifo
                .lock()
                .unwrap()
                .is_empty()
        );
        selector.direct.config.codex_queue_enabled = false;
        assert!(selector.direct.config.claude_socket_enabled);
        assert_eq!(
            send(&selector, dispatch).await.unwrap(),
            PostSendEmissionPath::QueuePull
        );
        assert_eq!(
            selector
                .direct
                .queue_pull
                .bare_cli_fifo
                .lock()
                .unwrap()
                .len(),
            1
        );
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn claude_socket_gets_exactly_one_unmodified_user_line() {
        let root = tempfile::tempdir().unwrap();
        let (mut selector, fake, _) = fixture(&root, "ok");
        selector.direct.config.codex_queue_enabled = false;
        let path = root.path().join(format!("{}.sock", std::process::id()));
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let mut dispatch = dispatch(
            NudgeKind::Steer,
            DirectSessionTarget::ClaudeSocket {
                socket_path: path,
                pid: Some(std::process::id()),
            },
        );
        let PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Herdr(target)) =
            &mut dispatch.target
        else {
            panic!("expected Herdr fallback");
        };
        let text = "rendered \"text\"\\n and newline\n";
        target.rendered_nudge = text.to_owned();
        let (delivery, line) = tokio::join!(send(&selector, dispatch), async {
            let (stream, _) = bounded(listener.accept()).await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            bounded(reader.read_line(&mut line)).await.unwrap();
            let mut extra = String::new();
            assert_eq!(bounded(reader.read_line(&mut extra)).await.unwrap(), 0);
            line
        });
        assert_eq!(delivery.unwrap(), PostSendEmissionPath::ClaudeSocket);
        assert!(line.ends_with('\n'));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({ "type": "user", "message": { "role": "user", "content": text } }),
        );
        assert!(fake.calls().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_process_presence_only_rejects_confirmed_dead_pid() {
        use atm_storage::contract::HarnessProcessStatus::{Alive, Gone, Unknown};
        let root = tempfile::tempdir().unwrap();
        let (mut selector, _, _) = fixture(&root, "ok");
        let path = root.path().join("probe.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let request = dispatch(
            NudgeKind::Queue,
            DirectSessionTarget::ClaudeSocket {
                socket_path: path,
                pid: Some(47),
            },
        );
        for status in [Alive, Unknown] {
            set_presence(&mut selector, status);
            let (delivery, accepted) = bounded(async {
                tokio::join!(send(&selector, request.clone()), listener.accept())
            })
            .await;
            assert_eq!(delivery.unwrap(), PostSendEmissionPath::ClaudeSocket);
            drop(accepted.unwrap());
        }
        set_presence(&mut selector, Gone);
        assert_eq!(
            send(&selector, request).await.unwrap(),
            PostSendEmissionPath::LocalHerdr
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_rejects_unusable_paths_before_handoff_and_uses_fallback() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let (mut selector, fake, _) = fixture(&root, "ok");
        let live_path = root.path().join(format!("{}.sock", std::process::id()));
        let listener = tokio::net::UnixListener::bind(&live_path).unwrap();
        let link = root.path().join("1.sock");
        symlink(&live_path, &link).unwrap();
        let file = root.path().join("2.sock");
        std::fs::write(&file, "regular file").unwrap();
        let refused = root.path().join(format!("0{}.sock", std::process::id()));
        drop(tokio::net::UnixListener::bind(&refused).unwrap());

        for path in [root.path().join("missing.sock"), link, file, refused] {
            let dispatch = dispatch(
                NudgeKind::Queue,
                DirectSessionTarget::ClaudeSocket {
                    socket_path: path,
                    pid: Some(std::process::id()),
                },
            );
            assert_eq!(
                send(&selector, dispatch).await.unwrap(),
                PostSendEmissionPath::LocalHerdr
            );
        }
        set_presence(
            &mut selector,
            atm_storage::contract::HarnessProcessStatus::Gone,
        );
        let live_dispatch = dispatch(
            NudgeKind::Queue,
            DirectSessionTarget::ClaudeSocket {
                socket_path: live_path,
                pid: Some(std::process::id()),
            },
        );
        assert_eq!(
            send(&selector, live_dispatch.clone()).await.unwrap(),
            PostSendEmissionPath::LocalHerdr
        );
        set_presence(
            &mut selector,
            atm_storage::contract::HarnessProcessStatus::Unknown,
        );
        selector.direct.daemon_uid = || daemon_uid().wrapping_add(1);
        assert_eq!(
            send(&selector, live_dispatch.clone()).await.unwrap(),
            PostSendEmissionPath::LocalHerdr
        );
        selector.direct.daemon_uid = daemon_uid;
        selector.direct.config.claude_socket_enabled = false;
        assert!(selector.direct.config.codex_queue_enabled);
        assert_eq!(
            send(&selector, live_dispatch).await.unwrap(),
            PostSendEmissionPath::LocalHerdr
        );
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                listener.poll_accept(cx).is_pending()
            ))
            .await
        );
        assert_eq!(fake.calls().len(), 7);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn partial_claude_write_is_unknown_and_never_falls_back() {
        let root = tempfile::tempdir().unwrap();
        let (mut selector, fake, _) = fixture(&root, "ok");
        let path = root.path().join(format!("{}.sock", std::process::id()));
        let _listener = tokio::net::UnixListener::bind(&path).unwrap();
        selector.direct.write_socket = |_, remaining| {
            if remaining.starts_with(b"{") {
                Ok(1)
            } else {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        };
        let dispatch = dispatch(
            NudgeKind::Queue,
            DirectSessionTarget::ClaudeSocket {
                socket_path: path,
                pid: Some(std::process::id()),
            },
        );
        let error = send(&selector, dispatch).await.unwrap_err();
        assert!(error.is(atm_error::ATM_CLAUDE_SOCKET_WRITE_FAILED));
        assert!(fake.calls().is_empty());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn claude_is_unsupported_and_uses_the_configured_fallback() {
        let root = tempfile::tempdir().unwrap();
        let (selector, fake, _) = fixture(&root, "ok");
        let target = DirectSessionTarget::ClaudeSocket {
            socket_path: root.path().join("123.sock"),
            pid: None,
        };
        let (error, possible_handoff) = DirectSessionError::SocketUnsupported.report();
        assert!(error.is(atm_error::ATM_CLAUDE_SOCKET_UNSUPPORTED_PLATFORM));
        assert!(!possible_handoff);
        assert_eq!(
            send(&selector, dispatch(NudgeKind::Steer, target))
                .await
                .unwrap(),
            PostSendEmissionPath::LocalHerdr
        );
        assert_eq!(fake.calls().len(), 1);
    }
}
