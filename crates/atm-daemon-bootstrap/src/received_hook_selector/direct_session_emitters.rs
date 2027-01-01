//! Direct harness session delivery (ADR-071): the Claude Code messaging
//! socket and `codex queue`, with a logged fallback to the member's configured
//! tmux, herdr, graft or queue path.

use std::ffi::OsStr;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use atm_core::RequestDeadline;
use atm_core::boundary::{
    self, AsyncMessageReceivedHookEmitter, BuiltInPostSendDispatch, CodexThreadId,
    DirectSessionTarget, PostSendBuiltInTarget, PostSendEmissionPath,
};
use serde::Serialize;

use super::{
    HerdrReceivedHook, ProcessRunError, PublishedGraftReceivedHook, PullPendingReceivedHook,
    TokioTmuxReceivedHook, existing_emitter, run_bounded_process,
};
use crate::direct_session_config::DirectSessionConfig;

/// Longest share of the request deadline the direct attempt may use.
const DIRECT_ATTEMPT_CAP: Duration = Duration::from_secs(5);

/// Why a direct delivery attempt did not deliver.
#[derive(Debug)]
enum DirectSessionError {
    SocketMissing(PathBuf),
    SessionProcessDead(u32),
    #[cfg(not(unix))]
    SocketUnsupported,
    SocketIo(std::io::Error),
    CodexBinaryNotFound {
        searched: String,
        source: std::io::Error,
    },
    CodexStaleSession,
    CodexFailed(Option<i32>),
    Process(std::io::Error),
    Deadline,
}

impl fmt::Display for DirectSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SocketMissing(path) => write!(f, "socket {} does not exist", path.display()),
            Self::SessionProcessDead(pid) => write!(f, "registered session pid {pid} is not alive"),
            #[cfg(not(unix))]
            Self::SocketUnsupported => f.write_str("Claude socket delivery is unsupported here"),
            Self::SocketIo(error) => write!(f, "socket write failed: {error}"),
            Self::CodexBinaryNotFound { searched, source } => {
                write!(f, "codex binary not found (searched {searched}): {source}")
            }
            Self::CodexStaleSession => f.write_str("codex reports no rollout for the thread"),
            Self::CodexFailed(code) => write!(f, "codex queue failed (exit code {code:?})"),
            Self::Process(error) => write!(f, "codex queue wait failed: {error}"),
            Self::Deadline => f.write_str("direct delivery deadline expired"),
        }
    }
}

#[derive(Serialize)]
struct SocketUserLine<'a> {
    r#type: &'static str,
    message: SocketUserMessage<'a>,
}

#[derive(Serialize)]
struct SocketUserMessage<'a> {
    role: &'static str,
    content: &'a str,
}

/// Whether `pid` names a live process. Windows reports false so delivery
/// falls back.
#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    match rustix::process::test_kill_process(pid) {
        Ok(()) => true,
        Err(error) => error == rustix::io::Errno::PERM,
    }
}

#[cfg(not(unix))]
fn process_is_alive(_pid: u32) -> bool {
    false
}

/// Writes one user-message JSON line to the Claude Code messaging socket.
#[cfg(unix)]
async fn post_claude_socket(
    socket_path: &Path,
    pid: u32,
    text: &str,
    deadline: RequestDeadline,
    pid_alive: fn(u32) -> bool,
) -> Result<(), DirectSessionError> {
    use tokio::io::AsyncWriteExt;

    if !tokio::fs::try_exists(socket_path).await.unwrap_or(false) {
        return Err(DirectSessionError::SocketMissing(socket_path.to_path_buf()));
    }
    if !pid_alive(pid) {
        return Err(DirectSessionError::SessionProcessDead(pid));
    }
    let mut line = serde_json::to_vec(&SocketUserLine {
        r#type: "user",
        message: SocketUserMessage {
            role: "user",
            content: text,
        },
    })
    .map_err(|error| DirectSessionError::SocketIo(error.into()))?;
    line.push(b'\n');
    let remaining = deadline.remaining().ok_or(DirectSessionError::Deadline)?;
    tokio::time::timeout(remaining, async {
        let mut stream = tokio::net::UnixStream::connect(socket_path).await?;
        stream.write_all(&line).await?;
        stream.shutdown().await
    })
    .await
    .map_err(|_| DirectSessionError::Deadline)?
    .map_err(DirectSessionError::SocketIo)
}

#[cfg(not(unix))]
async fn post_claude_socket(
    _socket_path: &Path,
    _pid: u32,
    _text: &str,
    _deadline: RequestDeadline,
    _pid_alive: fn(u32) -> bool,
) -> Result<(), DirectSessionError> {
    Err(DirectSessionError::SocketUnsupported)
}

/// Runs `codex queue --thread <uuid> --message <text>` within `deadline`.
async fn run_codex_queue(
    binary: Option<&Path>,
    thread: &CodexThreadId,
    text: &str,
    deadline: RequestDeadline,
) -> Result<(), DirectSessionError> {
    let program = binary.map_or(OsStr::new("codex"), Path::as_os_str);
    let args = [
        OsStr::new("queue"),
        OsStr::new("--thread"),
        OsStr::new(thread.as_str()),
        OsStr::new("--message"),
        OsStr::new(text),
    ];
    let exit = run_bounded_process(program, &args, deadline)
        .await
        .map_err(|error| match error {
            ProcessRunError::DeadlineBeforeStart | ProcessRunError::DeadlineExpired => {
                DirectSessionError::Deadline
            }
            ProcessRunError::Spawn(source) => DirectSessionError::CodexBinaryNotFound {
                searched: binary.map_or_else(
                    || "PATH".to_owned(),
                    |path| format!("configured [codex] binary_path {}", path.display()),
                ),
                source,
            },
            ProcessRunError::Wait(source) => DirectSessionError::Process(source),
        })?;
    if exit.success {
        Ok(())
    } else if exit.code == Some(1) && contains(&exit.stderr, b"no rollout found") {
        Err(DirectSessionError::CodexStaleSession)
    } else {
        Err(DirectSessionError::CodexFailed(exit.code))
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The rendered notification text already carried by the dispatch.
fn rendered_text(target: &PostSendBuiltInTarget) -> &str {
    match target {
        PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Tmux(target)) => {
            &target.rendered_nudge
        }
        PostSendBuiltInTarget::LocalSteer(boundary::LocalSteerTarget::Herdr(target)) => {
            &target.rendered_nudge
        }
        PostSendBuiltInTarget::Graft(target) => &target.rendered_nudge,
        PostSendBuiltInTarget::QueuePull(target) => &target.body,
    }
}

/// Tries the registered direct session first and falls back, with a logged
/// warning, to the emitter the member's configured target selects.
#[derive(Clone)]
pub(super) struct DirectSessionReceivedHook {
    config: DirectSessionConfig,
    pid_alive: fn(u32) -> bool,
    tmux: TokioTmuxReceivedHook,
    herdr: HerdrReceivedHook,
    graft: PublishedGraftReceivedHook,
    queue_pull: PullPendingReceivedHook,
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
            pid_alive: process_is_alive,
            tmux,
            herdr,
            graft,
            queue_pull,
        }
    }

    pub(super) fn set_config(&mut self, config: DirectSessionConfig) {
        self.config = config;
    }

    /// True when the dispatch carries a direct session whose harness switch is on.
    pub(super) fn applies_to(&self, dispatch: &BuiltInPostSendDispatch) -> bool {
        match dispatch.direct {
            Some(DirectSessionTarget::ClaudeSocket { .. }) => self.config.claude_socket_enabled,
            Some(DirectSessionTarget::CodexQueue { .. }) => self.config.codex_queue_enabled,
            None => false,
        }
    }

    async fn attempt(
        &self,
        dispatch: &BuiltInPostSendDispatch,
        direct: &DirectSessionTarget,
        deadline: RequestDeadline,
    ) -> Result<PostSendEmissionPath, DirectSessionError> {
        let text = rendered_text(&dispatch.target);
        match direct {
            DirectSessionTarget::ClaudeSocket { socket_path, pid } => {
                post_claude_socket(socket_path, *pid, text, deadline, self.pid_alive).await?;
                Ok(PostSendEmissionPath::ClaudeSocket)
            }
            DirectSessionTarget::CodexQueue { thread } => {
                run_codex_queue(self.config.codex_binary.as_deref(), thread, text, deadline)
                    .await?;
                Ok(PostSendEmissionPath::CodexQueue)
            }
        }
    }
}

impl boundary::sealed::Sealed for DirectSessionReceivedHook {}

impl AsyncMessageReceivedHookEmitter for DirectSessionReceivedHook {
    fn emit_received_message(
        &self,
        dispatch: BuiltInPostSendDispatch,
        deadline: RequestDeadline,
    ) -> Pin<Box<dyn Future<Output = Result<PostSendEmissionPath, sc_error::Error>> + Send + '_>>
    {
        Box::pin(async move {
            if self.applies_to(&dispatch) {
                let direct = dispatch.direct.as_ref().expect("applies_to checked direct");
                let share = deadline
                    .remaining()
                    .map_or(Duration::ZERO, |remaining| remaining / 2)
                    .min(DIRECT_ATTEMPT_CAP);
                match self
                    .attempt(&dispatch, direct, RequestDeadline::after(share))
                    .await
                {
                    Ok(path) => return Ok(path),
                    Err(error) => tracing::warn!(
                        member = %dispatch.event.recipient,
                        harness = match direct {
                            DirectSessionTarget::ClaudeSocket { .. } => "claude_code",
                            DirectSessionTarget::CodexQueue { .. } => "codex_cli",
                        },
                        error = %error,
                        "direct session delivery failed; using the configured backend"
                    ),
                }
            }
            existing_emitter(
                &dispatch,
                &self.tmux,
                &self.herdr,
                &self.graft,
                &self.queue_pull,
            )
            .emit_received_message(dispatch.clone(), deadline)
            .await
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use atm_core::RequestDeadline;
    use atm_core::boundary::{
        BuiltInPostSendDispatch, CodexThreadId, DirectSessionTarget, MessageReceivedHookSelector,
        NudgeKind, PostSendEmissionPath,
    };
    use atm_core::test_support::EnvGuard;
    use atm_herdr::testing::{FakeHerdrCall, FakeHerdrProcessAdapter};
    use atm_http_runtime::RuntimeHealth;

    use super::{DirectSessionError, process_is_alive, run_codex_queue};
    use crate::direct_session_config::DirectSessionConfig;
    use crate::received_hook_selector::ReplacementReceivedHookSelector;
    use crate::received_hook_selector::tests::{herdr_dispatch, tmux_dispatch};

    /// Upper bound for a test-side await; never a synchronization delay.
    const TEST_BOUND: Duration = Duration::from_secs(20);
    const THREAD: &str = "0199a2b3-1c2d-7e4f-8a9b-0c1d2e3f4a5b";

    struct Fixture {
        selector: ReplacementReceivedHookSelector,
        herdr: Arc<FakeHerdrProcessAdapter>,
        _root: tempfile::TempDir,
    }

    fn fixture(config: DirectSessionConfig) -> Fixture {
        let root = tempfile::tempdir().expect("temporary selector runtime root");
        let assembly = atm_runtime_test_support::open_isolated_sqlite_boundary(root.path())
            .expect("assemble isolated selector runtime");
        let herdr = Arc::new(FakeHerdrProcessAdapter::default());
        let selector = ReplacementReceivedHookSelector::with_herdr_process_and_fifo(
            assembly.service_runtime,
            herdr.clone(),
            RuntimeHealth::default(),
            Default::default(),
            Default::default(),
        )
        .with_direct_session_config(config);
        Fixture {
            selector,
            herdr,
            _root: root,
        }
    }

    fn with_direct(
        mut dispatch: BuiltInPostSendDispatch,
        direct: DirectSessionTarget,
    ) -> BuiltInPostSendDispatch {
        dispatch.direct = Some(direct);
        dispatch
    }

    fn codex_target() -> DirectSessionTarget {
        DirectSessionTarget::CodexQueue {
            thread: CodexThreadId::new(THREAD).expect("thread id"),
        }
    }

    fn one_second() -> RequestDeadline {
        RequestDeadline::after(Duration::from_secs(1))
    }

    async fn emit(
        fixture: &Fixture,
        dispatch: BuiltInPostSendDispatch,
        deadline: RequestDeadline,
    ) -> Result<PostSendEmissionPath, sc_error::Error> {
        let emitter = fixture
            .selector
            .select_emitter(&dispatch)
            .expect("an emitter is selected");
        emitter.emit_received_message(dispatch, deadline).await
    }

    fn herdr_received_prompt(fixture: &Fixture) -> bool {
        fixture
            .herdr
            .calls()
            .iter()
            .any(|call| matches!(call, FakeHerdrCall::Prompt { text, .. } if text == "test"))
    }

    /// Cargo defines `CARGO_BIN_EXE_*` for integration tests only, so a unit
    /// test finds the `fake-codex` target in an ancestor of its own executable.
    /// `tests/fake_codex_contract.rs` makes every `cargo test -p` build it.
    fn fake_codex_binary() -> std::path::PathBuf {
        let name = format!("fake-codex{}", std::env::consts::EXE_SUFFIX);
        std::env::current_exe()
            .expect("test executable path")
            .ancestors()
            .map(|dir| dir.join(&name))
            .find(|candidate| candidate.is_file())
            .expect("fake-codex is built by `cargo test -p atm-daemon-bootstrap`")
    }

    fn fake_codex_config() -> DirectSessionConfig {
        DirectSessionConfig {
            codex_binary: Some(fake_codex_binary()),
            ..DirectSessionConfig::default()
        }
    }

    #[cfg(unix)]
    mod claude_socket {
        use super::*;

        fn socket_target(path: &Path) -> DirectSessionTarget {
            DirectSessionTarget::ClaudeSocket {
                socket_path: path.to_path_buf(),
                pid: 4242,
            }
        }

        fn always_alive(_: u32) -> bool {
            true
        }

        fn never_alive(_: u32) -> bool {
            false
        }

        #[tokio::test]
        async fn writes_the_exact_json_line() {
            use tokio::io::AsyncBufReadExt;

            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("claude.sock");
            let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
            let mut fixture = fixture(DirectSessionConfig::default());
            fixture.selector.direct.pid_alive = always_alive;
            let dispatch = with_direct(herdr_dispatch(NudgeKind::Steer), socket_target(&socket));

            let server = async {
                let (stream, _) = listener.accept().await.expect("accept");
                let mut line = String::new();
                tokio::io::BufReader::new(stream)
                    .read_line(&mut line)
                    .await
                    .expect("read line");
                line
            };
            let (path, line) = tokio::time::timeout(TEST_BOUND, async {
                tokio::join!(emit(&fixture, dispatch, one_second()), server)
            })
            .await
            .expect("socket exchange completes");

            assert_eq!(path.expect("delivered"), PostSendEmissionPath::ClaudeSocket);
            assert_eq!(
                line,
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"test\"}}\n"
            );
            assert!(fixture.herdr.calls().is_empty());
        }

        #[tokio::test]
        async fn missing_socket_falls_back_to_tmux() {
            let dir = tempfile::tempdir().expect("tempdir");
            let fixture = fixture(DirectSessionConfig::default());
            let dispatch = with_direct(tmux_dispatch(), socket_target(&dir.path().join("gone")));

            // The expired deadline makes the tmux emitter fail before it spawns
            // a process, which proves it was the emitter chosen.
            let error = emit(&fixture, dispatch, RequestDeadline::after(Duration::ZERO))
                .await
                .expect_err("tmux emitter rejects the expired deadline");
            assert!(error.message().contains("before tmux command start"));
        }

        #[tokio::test]
        async fn dead_pid_falls_back_to_herdr() {
            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("claude.sock");
            let _listener = tokio::net::UnixListener::bind(&socket).expect("bind");
            let mut fixture = fixture(DirectSessionConfig::default());
            fixture.selector.direct.pid_alive = never_alive;
            let dispatch = with_direct(herdr_dispatch(NudgeKind::Steer), socket_target(&socket));

            let path = emit(&fixture, dispatch, one_second())
                .await
                .expect("fallback");
            assert_eq!(path, PostSendEmissionPath::LocalHerdr);
            assert!(herdr_received_prompt(&fixture));
        }

        #[tokio::test]
        async fn dropped_listener_falls_back_to_herdr() {
            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("claude.sock");
            drop(tokio::net::UnixListener::bind(&socket).expect("bind"));
            let mut fixture = fixture(DirectSessionConfig::default());
            fixture.selector.direct.pid_alive = always_alive;
            let dispatch = with_direct(herdr_dispatch(NudgeKind::Steer), socket_target(&socket));

            let path = emit(&fixture, dispatch, one_second())
                .await
                .expect("fallback");
            assert_eq!(path, PostSendEmissionPath::LocalHerdr);
            assert!(herdr_received_prompt(&fixture));
        }

        #[tokio::test]
        async fn claude_switch_off_skips_the_socket_but_not_codex() {
            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("claude.sock");
            let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
            let mut fixture = fixture(DirectSessionConfig {
                claude_socket_enabled: false,
                ..DirectSessionConfig::default()
            });
            fixture.selector.direct.pid_alive = always_alive;
            let dispatch = with_direct(herdr_dispatch(NudgeKind::Steer), socket_target(&socket));

            let path = emit(&fixture, dispatch, one_second())
                .await
                .expect("fallback");
            assert_eq!(path, PostSendEmissionPath::LocalHerdr);
            assert!(herdr_received_prompt(&fixture));
            assert!(!fixture.selector.direct.applies_to(&with_direct(
                herdr_dispatch(NudgeKind::Steer),
                socket_target(&socket)
            )));
            assert!(fixture.selector.direct.applies_to(&with_direct(
                herdr_dispatch(NudgeKind::Steer),
                codex_target()
            )));
            drop(listener);
        }

        #[test]
        fn own_pid_is_alive() {
            assert!(process_is_alive(std::process::id()));
        }
    }

    fn record_lines(record: &Path) -> Vec<String> {
        std::fs::read_to_string(record)
            .expect("fake codex recorded its argv")
            .lines()
            .map(str::to_owned)
            .collect()
    }

    struct CodexRun {
        _env: EnvGuard,
        record: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    fn codex_run(mode: &'static str) -> CodexRun {
        let dir = tempfile::tempdir().expect("tempdir");
        let record = dir.path().join("argv.txt");
        let env = EnvGuard::set_many([
            ("FAKE_CODEX_RECORD", record.to_str()),
            ("FAKE_CODEX_MODE", Some(mode)),
        ]);
        CodexRun {
            _env: env,
            record,
            _dir: dir,
        }
    }

    #[tokio::test]
    async fn codex_queue_passes_separate_argv_items() {
        let run = codex_run("ok");
        let fixture = fixture(fake_codex_config());
        let dispatch = with_direct(herdr_dispatch(NudgeKind::Steer), codex_target());

        let path = emit(&fixture, dispatch, one_second())
            .await
            .expect("delivered");

        assert_eq!(path, PostSendEmissionPath::CodexQueue);
        assert_eq!(
            &record_lines(&run.record)[..5],
            ["queue", "--thread", THREAD, "--message", "test"]
        );
        assert!(fixture.herdr.calls().is_empty());
    }

    #[tokio::test]
    async fn stale_codex_session_is_typed_and_falls_back() {
        let run = codex_run("stale");
        let thread = CodexThreadId::new(THREAD).expect("thread id");
        let error = run_codex_queue(
            fake_codex_config().codex_binary.as_deref(),
            &thread,
            "test",
            one_second(),
        )
        .await
        .expect_err("stale session");
        assert!(matches!(error, DirectSessionError::CodexStaleSession));

        let fixture = fixture(fake_codex_config());
        let dispatch = with_direct(herdr_dispatch(NudgeKind::Steer), codex_target());
        let path = emit(&fixture, dispatch, one_second())
            .await
            .expect("fallback");
        assert_eq!(path, PostSendEmissionPath::LocalHerdr);
        assert!(herdr_received_prompt(&fixture));
        drop(run);
    }

    #[tokio::test]
    async fn missing_codex_binary_names_its_source_and_falls_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("no-such-codex");
        let thread = CodexThreadId::new(THREAD).expect("thread id");
        let error = run_codex_queue(Some(&missing), &thread, "test", one_second())
            .await
            .expect_err("binary is missing");
        assert!(
            matches!(&error, DirectSessionError::CodexBinaryNotFound { searched, .. }
                if searched.contains("binary_path"))
        );

        let fixture = fixture(DirectSessionConfig {
            codex_binary: Some(missing),
            ..DirectSessionConfig::default()
        });
        let dispatch = with_direct(herdr_dispatch(NudgeKind::Steer), codex_target());
        let path = emit(&fixture, dispatch, one_second())
            .await
            .expect("fallback");
        assert_eq!(path, PostSendEmissionPath::LocalHerdr);
    }

    #[tokio::test]
    async fn codex_switch_off_uses_the_fallback_without_spawning() {
        let run = codex_run("ok");
        let fixture = fixture(DirectSessionConfig {
            codex_queue_enabled: false,
            ..fake_codex_config()
        });
        let dispatch = with_direct(herdr_dispatch(NudgeKind::Steer), codex_target());

        let path = emit(&fixture, dispatch, one_second())
            .await
            .expect("fallback");

        assert_eq!(path, PostSendEmissionPath::LocalHerdr);
        assert!(!run.record.exists());
    }

    #[tokio::test]
    async fn hung_codex_is_killed_and_reaped_and_the_fallback_still_runs() {
        let run = codex_run("hang");
        let fixture = fixture(fake_codex_config());
        let dispatch = with_direct(herdr_dispatch(NudgeKind::Steer), codex_target());

        let path = tokio::time::timeout(
            TEST_BOUND,
            emit(
                &fixture,
                dispatch,
                RequestDeadline::after(Duration::from_secs(2)),
            ),
        )
        .await
        .expect("hang is bounded by the direct share of the deadline")
        .expect("fallback delivers");

        assert_eq!(path, PostSendEmissionPath::LocalHerdr);
        assert!(herdr_received_prompt(&fixture));
        #[cfg(unix)]
        {
            let lines = record_lines(&run.record);
            let pid: u32 = lines
                .iter()
                .find_map(|line| line.strip_prefix("pid="))
                .expect("recorded pid")
                .parse()
                .expect("numeric pid");
            assert!(!process_is_alive(pid), "killed child was reaped");
        }
        drop(run);
    }
}
