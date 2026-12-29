use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use atm_core::boundary::HookExitCause;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

pub(crate) struct SpawnSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: PathBuf,
    #[cfg(test)]
    pub stdin_pending: Option<tokio::sync::watch::Sender<bool>>,
}

#[derive(Debug)]
pub(crate) struct SpawnedOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: ExitStatus,
    pub elapsed_ms: u64,
}

#[derive(Debug)]
pub(crate) enum SpawnFailure {
    TimedOut { after_ms: u64, stderr_tail: Vec<u8> },
    Failed(sc_error::Error),
}

/// Maximum hook stdout retained for parsing: one MiB accommodates a complete
/// action reply while bounding daemon memory for an untrusted child.
pub(crate) const STDOUT_CAP: u64 = 1 << 20;
/// Maximum hook stderr retained for diagnostics: 64 KiB preserves a useful
/// traceback tail without allowing diagnostic output to dominate memory.
pub(crate) const STDERR_CAP: u64 = 64 << 10;

/// Owns the hook process tree until its direct child has been reaped.
///
/// On Unix, the child starts a new process group and this guard kills that
/// group after a timeout, output overflow, cancellation, or dropped future.
/// Windows has no job-object implementation here, so `kill_on_drop` and the
/// explicit child kill terminate only the direct hook process; its descendants
/// can outlive the hook invocation.
struct GroupKillGuard {
    #[cfg(unix)]
    pgid: Option<rustix::process::Pid>,
    #[cfg(unix)]
    armed: bool,
}

impl GroupKillGuard {
    fn new(child: &Child) -> Self {
        #[cfg(not(unix))]
        let _ = child;
        Self {
            #[cfg(unix)]
            pgid: child
                .id()
                .and_then(|pid| i32::try_from(pid).ok())
                .and_then(rustix::process::Pid::from_raw),
            #[cfg(unix)]
            armed: true,
        }
    }

    fn kill(&self) {
        #[cfg(unix)]
        if self.armed
            && let Some(pgid) = self.pgid
        {
            let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
        }
    }

    fn disarm(&mut self) {
        #[cfg(unix)]
        {
            self.armed = false;
        }
    }
}

impl Drop for GroupKillGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum FailedCollectionCleanup {
    Skip,
    KillGroupAndReap,
}

fn failed_collection_cleanup<T>(leader_status: &io::Result<Option<T>>) -> FailedCollectionCleanup {
    if matches!(leader_status, Ok(Some(_))) {
        FailedCollectionCleanup::Skip
    } else {
        FailedCollectionCleanup::KillGroupAndReap
    }
}

fn failed(spec: &SpawnSpec, error: io::Error) -> SpawnFailure {
    SpawnFailure::Failed(atm_error::atm_hook_exit(
        (HookExitCause::Spawn {
            path: spec.program.clone(),
            cause: error.to_string(),
        })
        .to_string(),
    ))
}

async fn read_capped(
    reader: impl AsyncRead + Unpin,
    cap: u64,
    name: &str,
) -> Result<Vec<u8>, SpawnFailure> {
    let mut bytes = Vec::new();
    reader
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| {
            SpawnFailure::Failed(atm_error::atm_hook_exit(
                (HookExitCause::Read {
                    stream: name.into(),
                    cause: error.to_string(),
                })
                .to_string(),
            ))
        })?;
    if bytes.len() as u64 > cap {
        return Err(SpawnFailure::Failed(atm_error::atm_hook_malformed(
            format!("{name} exceeds {cap} bytes"),
        )));
    }
    Ok(bytes)
}

async fn read_tail(
    mut reader: impl AsyncRead + Unpin,
    cap: u64,
    name: &str,
) -> Result<Vec<u8>, SpawnFailure> {
    let cap = usize::try_from(cap).expect("stream cap must fit usize");
    let mut tail = Vec::with_capacity(cap);
    let mut buffer = [0_u8; 8192];
    loop {
        let read = reader.read(&mut buffer).await.map_err(|error| {
            SpawnFailure::Failed(atm_error::atm_hook_exit(
                (HookExitCause::Read {
                    stream: name.into(),
                    cause: error.to_string(),
                })
                .to_string(),
            ))
        })?;
        if read == 0 {
            return Ok(tail);
        }
        if read >= cap {
            tail.clear();
            tail.extend_from_slice(&buffer[read - cap..read]);
            continue;
        }
        let overflow = tail.len().saturating_add(read).saturating_sub(cap);
        if overflow > 0 {
            tail.copy_within(overflow.., 0);
            tail.truncate(tail.len() - overflow);
        }
        tail.extend_from_slice(&buffer[..read]);
    }
}

// Test-only observer: notify after the actual child-stdin writer has made
// progress and then encountered backpressure. The normal build uses ChildStdin directly.
#[cfg(test)]
struct ObservedInput {
    inner: tokio::process::ChildStdin,
    pending: Option<tokio::sync::watch::Sender<bool>>,
    written: usize,
}
#[cfg(test)]
impl tokio::io::AsyncWrite for ObservedInput {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        let result = std::pin::Pin::new(&mut self.inner).poll_write(cx, bytes);
        match &result {
            std::task::Poll::Ready(Ok(count)) => self.written += count,
            std::task::Poll::Pending if self.written > 0 => {
                if let Some(pending) = &self.pending {
                    pending.send_replace(true);
                }
            }
            _ => {}
        }
        result
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn collect(
    child: &mut Child,
    stdin: &[u8],
    spec: &SpawnSpec,
) -> Result<(ExitStatus, Vec<u8>), SpawnFailure> {
    let input = child.stdin.take().expect("piped stdin");
    #[cfg(test)]
    let input = ObservedInput {
        inner: input,
        pending: spec.stdin_pending.clone(),
        written: 0,
    };
    let mut input = input;
    let stdout = child.stdout.take().expect("piped stdout");
    let write = async {
        if let Err(error) = input.write_all(stdin).await
            && error.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(failed(spec, error));
        }
        drop(input);
        Ok(())
    };
    let wait = async { child.wait().await.map_err(|error| failed(spec, error)) };
    let (_, status, stdout) =
        tokio::try_join!(write, wait, read_capped(stdout, STDOUT_CAP, "stdout"))?;
    Ok((status, stdout))
}

pub(crate) async fn spawn_until(
    spec: SpawnSpec,
    stdin: &[u8],
    cancel: impl Future<Output = ()>,
) -> Result<SpawnedOutput, SpawnFailure> {
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .env_clear()
        .envs(spec.env.iter().cloned())
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let started = Instant::now();
    let mut child = command.spawn().map_err(|error| failed(&spec, error))?;
    let mut guard = GroupKillGuard::new(&child);
    let stderr = child.stderr.take().expect("piped stderr");
    let stderr_reader = tokio::spawn(read_tail(stderr, STDERR_CAP, "stderr"));
    let result = tokio::select! {
        biased;
        _ = cancel => Err(SpawnFailure::TimedOut { after_ms: 0, stderr_tail: Vec::new() }),
        result = collect(&mut child, stdin, &spec) => result,
    };
    if result.is_err() {
        let leader_status = child.try_wait();
        if failed_collection_cleanup(&leader_status) == FailedCollectionCleanup::KillGroupAndReap {
            tracing::warn!(
                subsystem = "atm_hook",
                outcome = "killed",
                elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                "killing hook process group after failed or timed-out collection"
            );
            guard.kill();
            let _ = child.kill().await;
            child.wait().await.map_err(|error| failed(&spec, error))?;
        }
    }
    guard.disarm();
    let stderr = stderr_reader.await.map_err(|error| {
        failed(
            &spec,
            io::Error::other(format!("stderr reader task failed: {error}")),
        )
    })??;
    match result {
        Ok((status, stdout)) => Ok(SpawnedOutput {
            status,
            stdout,
            stderr,
            elapsed_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        }),
        Err(SpawnFailure::TimedOut { after_ms, .. }) => Err(SpawnFailure::TimedOut {
            after_ms,
            stderr_tail: stderr,
        }),
        Err(SpawnFailure::Failed(error)) => {
            let error = if stderr.is_empty() {
                error
            } else {
                error.with_source(format!(
                    "stderr tail: {}",
                    String::from_utf8_lossy(stderr_tail(&stderr))
                ))
            };
            Err(SpawnFailure::Failed(error))
        }
    }
}

pub(crate) fn stderr_tail(stderr: &[u8]) -> &[u8] {
    &stderr[stderr.len().saturating_sub(512)..]
}

#[sc_lint_attributes::sc_lint(allow(SCB-RUNTIME-005), reason = "The timer enforces the child process deadline and triggers cleanup. See https://github.com/randlee/atm-core/issues/2512.")]
pub(crate) async fn spawn_with_deadline(
    spec: SpawnSpec,
    stdin: &[u8],
    remaining: Duration,
) -> Result<SpawnedOutput, SpawnFailure> {
    spawn_until(spec, stdin, tokio::time::sleep(remaining))
        .await
        .map_err(|failure| match failure {
            SpawnFailure::TimedOut { stderr_tail, .. } => SpawnFailure::TimedOut {
                after_ms: remaining.as_millis().min(u128::from(u64::MAX)) as u64,
                stderr_tail,
            },
            other => other,
        })
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::io::Read;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use atm_core::atm_temp::{EnvSource, ProcessEnvSource};

    use tempfile::TempDir;
    use tokio::io::ReadBuf;
    #[cfg(unix)]
    use tokio::sync::oneshot;

    use super::*;

    #[test]
    fn failed_collection_skips_cleanup_after_leader_is_reaped() {
        assert_eq!(
            failed_collection_cleanup(&Ok::<Option<()>, io::Error>(Some(()))),
            FailedCollectionCleanup::Skip
        );
    }

    #[test]
    fn failed_collection_keeps_cleanup_for_a_running_leader() {
        assert_eq!(
            failed_collection_cleanup(&Ok::<Option<()>, io::Error>(None)),
            FailedCollectionCleanup::KillGroupAndReap
        );
    }

    #[test]
    fn failed_collection_keeps_cleanup_when_leader_status_is_unknown() {
        assert_eq!(
            failed_collection_cleanup(&Err::<Option<()>, _>(io::Error::other(
                "injected try_wait failure"
            ))),
            FailedCollectionCleanup::KillGroupAndReap
        );
    }

    struct FailingReader;

    impl AsyncRead for FailingReader {
        fn poll_read(
            self: Pin<&mut Self>,
            _context: &mut Context<'_>,
            _buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::other("injected pipe failure")))
        }
    }

    fn python() -> PathBuf {
        let path = ProcessEnvSource.var("PATH").expect("test PATH");
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join(if cfg!(windows) {
                "python.exe"
            } else {
                "python3"
            });
            if candidate.is_file() {
                return candidate.canonicalize().unwrap();
            }
        }
        panic!("test interpreter missing")
    }

    fn spec(root: &TempDir, source: &str, args: Vec<OsString>) -> SpawnSpec {
        let module = root.path().join("child.py");
        fs::write(&module, source).unwrap();
        let mut arguments = vec![module.into_os_string()];
        arguments.extend(args);
        SpawnSpec {
            program: python(),
            args: arguments,
            env: ["PATH", "HOME", "SystemRoot", "USERPROFILE"]
                .into_iter()
                .filter_map(|key| {
                    ProcessEnvSource
                        .var(key)
                        .map(|value| (key.into(), value.into()))
                })
                .collect(),
            cwd: root.path().to_path_buf(),
            stdin_pending: None,
        }
    }

    #[cfg(unix)]
    fn pipe(
        root: &TempDir,
    ) -> (
        PathBuf,
        oneshot::Receiver<()>,
        tokio::task::JoinHandle<Vec<u8>>,
    ) {
        let path = root.path().join("proof.fifo");
        assert!(
            std::process::Command::new(python())
                .args([
                    std::ffi::OsStr::new("-c"),
                    std::ffi::OsStr::new("import os,sys;os.mkfifo(sys.argv[1])"),
                    path.as_os_str()
                ])
                .status()
                .unwrap()
                .success()
        );
        let (ready, receiver) = oneshot::channel();
        let reader_path = path.clone();
        let reader = tokio::task::spawn_blocking(move || {
            let mut file = fs::File::open(reader_path).unwrap();
            let mut byte = [0];
            file.read_exact(&mut byte).unwrap();
            assert_eq!(byte, [b'r']);
            ready.send(()).unwrap();
            let mut rest = Vec::new();
            file.read_to_end(&mut rest).unwrap();
            rest
        });
        (path, receiver, reader)
    }

    #[cfg(unix)]
    const GROUP_SOURCE: &str = "import os,sys,threading\nwriter=open(sys.argv[1],'wb',buffering=0)\nif os.fork()==0:\n threading.Event().wait()\nelse:\n writer.write(b'r')\n threading.Event().wait()\n";

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_kills_child_and_grandchild() {
        let root = tempfile::tempdir().unwrap();
        let (path, ready, reader) = pipe(&root);
        let spawn = spec(&root, GROUP_SOURCE, vec![path.into_os_string()]);
        let (cancel, cancelled) = oneshot::channel();
        let handle = tokio::spawn(async move {
            spawn_until(spawn, b"{}", async {
                cancelled.await.unwrap();
            })
            .await
        });
        tokio::time::timeout(Duration::from_secs(10), ready)
            .await
            .expect("FIFO reader must observe the child readiness byte")
            .unwrap();
        cancel.send(()).unwrap();
        assert!(matches!(
            handle.await.unwrap(),
            Err(SpawnFailure::TimedOut { .. })
        ));
        assert!(
            tokio::time::timeout(Duration::from_secs(10), reader)
                .await
                .expect("FIFO reader must finish after child cancellation")
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_retains_the_stderr_tail() {
        let root = tempfile::tempdir().unwrap();
        let (path, ready, reader) = pipe(&root);
        let script = "import sys,threading\nsys.stderr.write('controlled-timeout-tail')\nsys.stderr.flush()\nopen(sys.argv[1],'wb',buffering=0).write(b'r')\nthreading.Event().wait()\n";
        let spawn = spec(&root, script, vec![path.into_os_string()]);
        let (cancel, cancelled) = oneshot::channel();
        let handle = tokio::spawn(async move {
            spawn_until(spawn, b"{}", async {
                cancelled.await.unwrap();
            })
            .await
        });
        tokio::time::timeout(Duration::from_secs(10), ready)
            .await
            .expect("FIFO reader must observe the child readiness byte")
            .unwrap();
        cancel.send(()).unwrap();
        let Err(SpawnFailure::TimedOut { stderr_tail, .. }) = handle.await.unwrap() else {
            panic!("controlled cancellation must retain timeout stderr")
        };
        assert!(String::from_utf8_lossy(&stderr_tail).ends_with("controlled-timeout-tail"));
        assert!(
            tokio::time::timeout(Duration::from_secs(10), reader)
                .await
                .expect("FIFO reader must finish after child cancellation")
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn abort_kills_the_process_group() {
        let root = tempfile::tempdir().unwrap();
        let (path, ready, reader) = pipe(&root);
        let spawn = spec(&root, GROUP_SOURCE, vec![path.into_os_string()]);
        let handle =
            tokio::spawn(async move { spawn_until(spawn, b"{}", std::future::pending()).await });
        tokio::time::timeout(Duration::from_secs(10), ready)
            .await
            .expect("FIFO reader must observe the child readiness byte")
            .unwrap();
        handle.abort();
        assert!(handle.await.unwrap_err().is_cancelled());
        assert!(
            tokio::time::timeout(Duration::from_secs(10), reader)
                .await
                .expect("FIFO reader must finish after process-group abort")
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_overflow_kills_both_fifo_writers_and_reaps_child() {
        let root = tempfile::tempdir().unwrap();
        let (path, ready, reader) = pipe(&root);
        let source = "import os,sys,threading\nwriter=open(sys.argv[1],'wb',buffering=0)\nif os.fork()==0:\n threading.Event().wait()\nelse:\n writer.write(b'r')\n sys.stdout.write('x'*((1<<20)+1))\n sys.stdout.flush()\n threading.Event().wait()\n";
        let spawn = spec(&root, source, vec![path.into_os_string()]);
        let handle =
            tokio::spawn(async move { spawn_until(spawn, b"{}", std::future::pending()).await });
        tokio::time::timeout(Duration::from_secs(10), ready)
            .await
            .expect("FIFO reader must observe the child readiness byte")
            .unwrap();
        let Err(SpawnFailure::Failed(error)) = handle.await.unwrap() else {
            panic!("expected cap error")
        };
        assert_eq!(error.code(), atm_error::ATM_HOOK_MALFORMED);
        assert!(
            tokio::time::timeout(Duration::from_secs(10), reader)
                .await
                .expect("FIFO reader must finish after output overflow")
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn stderr_over_cap_is_bounded_and_preserves_exit_status() {
        let root = tempfile::tempdir().unwrap();
        let spawn = spec(
            &root,
            "import sys\nsys.stderr.write('x'*((64<<10)+1) + 'TAIL')\nsys.stderr.flush()\nsys.exit(3)\n",
            Vec::new(),
        );
        let output = spawn_until(spawn, b"{}", std::future::pending())
            .await
            .expect("stderr cap must retain the tail rather than fail the run");
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stderr.len(), STDERR_CAP as usize);
        assert!(output.stderr.ends_with(b"TAIL"));
    }

    #[tokio::test]
    async fn pipe_read_error_names_the_stream() {
        let Err(SpawnFailure::Failed(error)) = read_capped(FailingReader, 1, "stdout").await else {
            panic!("expected pipe read failure")
        };
        assert_eq!(error.code(), atm_error::ATM_HOOK_EXIT);
        assert_eq!(
            atm_error::render(&error),
            concat!(
                "HOOK.EXIT: cannot read stdout: injected pipe failure\n  Recovery: ",
                "Fix the hook module so it starts and exits with a valid reply, then retry."
            )
        );
    }

    #[tokio::test]
    async fn missing_program_is_a_typed_spawn_failure() {
        let root = tempfile::tempdir().unwrap();
        let mut spawn = spec(&root, "", Vec::new());
        spawn.program = root.path().join("absent-python");
        let Err(SpawnFailure::Failed(error)) =
            spawn_until(spawn, b"{}", std::future::pending()).await
        else {
            panic!("expected spawn error")
        };
        assert_eq!(error.code(), atm_error::ATM_HOOK_EXIT);
        assert!(atm_error::render(&error).starts_with("HOOK.EXIT: cannot run "));
    }
}
