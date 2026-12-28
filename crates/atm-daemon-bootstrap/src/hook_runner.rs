//! Daemon-owned execution of task-hook modules.
//!
//! Hook children from task chains, cron runs, and doctor requests share one
//! bounded permit pool so a misbehaving registration cannot exhaust daemon
//! process capacity.

use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use atm_core::api::RequestDeadline;
use atm_core::atm_temp::EnvSource;
use atm_core::boundary::{
    CronHookRunner, HOOK_ACTION_RESERVE_MS, HookExitCause, HookOutcome, HookRunner, HookTarget,
    PhaseId, sealed,
};
use atm_core::doctor::hooks::{HookDoctorReply, HookDoctorRequest};

use atm_core::hook::{
    CronHookOutcome, CronStopReply, HookReply, HookRequest, parse_cron_stop_reply,
    parse_cron_tick_reply,
};
use atm_core::types::TeamName;
use tokio::sync::Semaphore;
use tracing::Instrument;

use crate::process_deadline::{
    SpawnFailure, SpawnSpec, SpawnedOutput, spawn_with_deadline, stderr_tail,
};

#[cfg(any(test, feature = "test-support"))]
#[path = "hook_runner/controlled_deadline.rs"]
mod controlled_deadline;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use controlled_deadline::ControlledHookDeadline;
#[path = "hook_runner/execution.rs"]
mod execution;

#[derive(Debug, Clone)]
enum HookDeadlineSource {
    System,
    #[cfg(any(test, feature = "test-support"))]
    Controlled(Arc<ControlledHookDeadline>),
}

/// Maximum concurrently running hook children for one daemon.
///
/// Sixteen permits leave room for normal daemon work while supporting several
/// independent task chains, cron runs, and doctor requests at once.
pub const HOOK_CONCURRENCY_MAX: usize = 16;

/// Runs registered hook modules in the daemon's constrained subprocess
/// environment.
#[derive(Debug)]
pub struct DaemonHookRunner {
    base_env: Result<Vec<(OsString, OsString)>, sc_error::Error>,
    python: Result<PathBuf, sc_error::Error>,
    permits: Arc<Semaphore>,
    deadline_source: HookDeadlineSource,
}

fn missing(detail: impl Into<String>) -> sc_error::Error {
    atm_error::atm_hook_exit((HookExitCause::Missing(detail.into())).to_string())
}

// On Windows `ProcessEnvSource` (std::env::var) matches names case-insensitively, so `Path` satisfies `PATH`.

fn base_environment(
    env: &dyn EnvSource,
    windows: bool,
) -> Result<Vec<(OsString, OsString)>, sc_error::Error> {
    let keys: &[&str] = if windows {
        &["PATH", "HOME", "SystemRoot", "USERPROFILE"]
    } else {
        &["PATH", "HOME"]
    };
    let mut values = Vec::new();
    for key in keys {
        match env.var(key) {
            Some(value) => values.push((OsString::from(key), OsString::from(value))),
            None if windows && *key == "HOME" => {}
            None => return Err(missing(format!("{key} missing"))),
        }
    }
    Ok(values)
}

pub(crate) fn hook_env(
    env: &dyn EnvSource,
    team: &TeamName,
    phase: &PhaseId,
    windows: bool,
    cron: bool,
) -> Result<Vec<(OsString, OsString)>, sc_error::Error> {
    let mut values = base_environment(env, windows)?;
    if cron {
        values.push(("ATM_IDENTITY".into(), "cron".into()));
        values.push(("ATM_TEAM".into(), "tool".into()));
    } else {
        values.push(("ATM_TEAM".into(), team.as_str().into()));
    }
    values.push(("ATM_PHASE".into(), phase.as_str().into()));
    Ok(values)
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.is_file()
            && path
                .metadata()
                .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn resolve_python(
    base: &[(OsString, OsString)],
    env: &dyn EnvSource,
) -> Result<PathBuf, sc_error::Error> {
    let path = base
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value)
        .ok_or_else(|| missing("PATH missing"))?;
    let name = if cfg!(windows) { "python" } else { "python3" };
    let extensions = if cfg!(windows) {
        env.var("PATHEXT")
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|extension| !extension.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    } else {
        vec![String::new()]
    };
    for directory in std::env::split_paths(path) {
        for extension in &extensions {
            let candidate = directory.join(format!("{name}{extension}"));
            if executable(&candidate) {
                return candidate
                    .canonicalize()
                    .map_err(|error| missing(format!("cannot resolve {name}: {error}")));
            }
        }
    }
    Err(missing(format!("{name} not found on PATH")))
}

impl DaemonHookRunner {
    /// Captures the daemon environment and configures the production permit
    /// limit for hook children.
    pub fn new(env: &dyn EnvSource) -> Self {
        Self::with_limit(env, HOOK_CONCURRENCY_MAX)
    }

    pub(crate) fn with_limit(env: &dyn EnvSource, permits: usize) -> Self {
        Self::with_limit_and_deadline(env, permits, HookDeadlineSource::System)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_controlled_deadline(
        env: &dyn EnvSource,
        deadline: Arc<ControlledHookDeadline>,
    ) -> Self {
        Self::with_limit_and_deadline(
            env,
            HOOK_CONCURRENCY_MAX,
            HookDeadlineSource::Controlled(deadline),
        )
    }

    fn with_limit_and_deadline(
        env: &dyn EnvSource,
        permits: usize,
        deadline_source: HookDeadlineSource,
    ) -> Self {
        let base_env = base_environment(env, cfg!(windows));
        let python = base_env
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|base| resolve_python(base, env));
        Self {
            base_env,
            python,
            permits: Arc::new(Semaphore::new(permits)),
            deadline_source,
        }
    }

    async fn execute_cron(
        &self,
        target: &HookTarget,
        request: &HookRequest,
        deadline: RequestDeadline,
    ) -> Result<SpawnedOutput, sc_error::Error> {
        let stdin = serde_json::to_vec(request)
            .map_err(|error| atm_error::atm_hook_malformed(error.to_string()))?;
        self.execute(target, request.hook.as_str(), stdin, deadline, false)
            .await
    }

    async fn execute(
        &self,
        target: &HookTarget,
        hook: &str,
        stdin: Vec<u8>,
        deadline: RequestDeadline,
        doctor: bool,
    ) -> Result<SpawnedOutput, sc_error::Error> {
        let started_at = tokio::time::Instant::now();
        let remaining = deadline.remaining().unwrap_or_default();
        let budget = if doctor {
            doctor_budget(target.timeout_ms, remaining)
        } else {
            runner_budget(target.timeout_ms, remaining)
        }
        .ok_or_else(|| {
            let error = atm_error::atm_hook_timeout(
                target.phase.as_str(),
                if doctor {
                    "doctor budget exhausted"
                } else {
                    "request budget exhausted before the hook ran"
                },
            );
            tracing::warn!(
                subsystem = "atm_hook",
                team = %target.team,
                phase = %target.phase,
                hook,
                budget_ms = target.timeout_ms,
                elapsed_ms = started_at.elapsed().as_millis() as u64,
                outcome = "budget_exhausted",
                "hook execution did not receive a budget"
            );
            error
        })?;
        let started = tokio::time::Instant::now();
        let _permit = self.acquire_permit(target, hook, budget, started).await?;
        let spec = self.spec(target, hook).await?;
        let remaining = match self.deadline_source {
            HookDeadlineSource::System => {
                remaining_spawn_budget(&target.phase, budget, started.elapsed())?
            }
            #[cfg(any(test, feature = "test-support"))]
            HookDeadlineSource::Controlled(_) => budget,
        };
        let output = self
            .spawn(spec, &stdin, remaining)
            .instrument(hook_spawn_span(target, hook, budget))
            .await
            .map_err(|failure| {
                let error = spawn_failure_error(&target.phase, target.timeout_ms, budget, failure);
                tracing::warn!(
                    subsystem = "atm_hook", team = %target.team, phase = %target.phase, hook,
                    budget_ms = budget.as_millis() as u64,
                    elapsed_ms = started_at.elapsed().as_millis() as u64,
                    outcome = "failed", error = %atm_error::render(&error), "hook execution failed"
                );
                error
            })?;
        check_status(&output).inspect_err(|error| {
            tracing::warn!(
                subsystem = "atm_hook", team = %target.team, phase = %target.phase, hook,
                budget_ms = budget.as_millis() as u64, elapsed_ms = output.elapsed_ms,
                outcome = "nonzero_exit", error = %atm_error::render(error), "hook execution exited unsuccessfully"
            );
        })?;
        tracing::info!(
            subsystem = "atm_hook", team = %target.team, phase = %target.phase, hook,
            budget_ms = budget.as_millis() as u64, elapsed_ms = output.elapsed_ms,
            outcome = "ok", "hook execution completed"
        );
        Ok(output)
    }
}

fn hook_spawn_span(target: &HookTarget, hook: &str, budget: Duration) -> tracing::Span {
    tracing::info_span!(
        "atm_hook.spawn",
        team = %target.team,
        phase = %target.phase,
        hook,
        budget_ms = budget.as_millis() as u64,
    )
}

fn spawn_failure_error(
    phase: &PhaseId,
    timeout_ms: u32,
    budget: Duration,
    failure: SpawnFailure,
) -> sc_error::Error {
    match failure {
        SpawnFailure::TimedOut {
            after_ms,
            stderr_tail,
        } => {
            let limit = if budget < Duration::from_millis(u64::from(timeout_ms)) {
                "request deadline"
            } else {
                "configured timeout"
            };
            let error = atm_error::atm_hook_timeout(
                (phase).as_str(),
                format!("no reply within {after_ms} ms (limited by {limit})"),
            );
            with_stderr_tail(error, &stderr_tail)
        }
        SpawnFailure::Failed(error) => error,
    }
}

fn check_status(output: &SpawnedOutput) -> Result<(), sc_error::Error> {
    if output.status.success() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        if let Some(signal) = output.status.signal() {
            return Err(with_stderr_tail(
                atm_error::atm_hook_exit((HookExitCause::Signal(signal)).to_string()),
                &output.stderr,
            ));
        }
    }
    Err(atm_error::atm_hook_exit(
        (HookExitCause::Exit {
            code: output.status.code().unwrap_or(-1),
            stderr_tail: String::from_utf8_lossy(stderr_tail(&output.stderr)).into_owned(),
        })
        .to_string(),
    ))
}

fn with_stderr_tail(error: sc_error::Error, stderr: &[u8]) -> sc_error::Error {
    with_hook_diagnostics(error, stderr, None)
}

fn with_module_stderr(
    error: sc_error::Error,
    stderr: &[u8],
    module_path: &Path,
) -> sc_error::Error {
    with_hook_diagnostics(error, stderr, Some(module_path))
}

fn with_hook_diagnostics(
    error: sc_error::Error,
    stderr: &[u8],
    module_path: Option<&Path>,
) -> sc_error::Error {
    let tail = stderr_tail(stderr);
    if module_path.is_none() && tail.is_empty() {
        return error;
    }
    let tail = atm_core::observability::redact_cron_diagnostic(&String::from_utf8_lossy(tail));
    let diagnostic = match module_path {
        Some(path) => format!("module {} stderr tail: {tail}", path.display()),
        None => format!("stderr tail: {tail}"),
    };
    let error = if module_path.is_some() {
        let message = format!("{diagnostic}: {}", error.message());
        error.with_message(message)
    } else {
        error
    };
    error.with_source(diagnostic)
}

impl sealed::Sealed for DaemonHookRunner {}

#[async_trait]
impl HookRunner for DaemonHookRunner {
    async fn run(
        &self,
        target: &HookTarget,
        request: &HookRequest,
        deadline: RequestDeadline,
    ) -> Result<HookOutcome, sc_error::Error> {
        let stdin = serde_json::to_vec(request)
            .map_err(|error| atm_error::atm_hook_malformed(error.to_string()))?;
        let output = self
            .execute(target, request.hook.as_str(), stdin, deadline, false)
            .await?;
        let module_path = target.cwd.join(&target.module_path);
        let reply = HookReply::parse(&output.stdout)
            .map_err(|error| with_module_stderr(error, &output.stderr, &module_path))?;
        Ok(HookOutcome {
            reply,
            elapsed_ms: output.elapsed_ms,
        })
    }

    async fn doctor(
        &self,
        target: &HookTarget,
        deadline: RequestDeadline,
    ) -> Result<HookDoctorReply, sc_error::Error> {
        let stdin = serde_json::to_vec(&HookDoctorRequest::for_target(target))
            .map_err(|error| atm_error::atm_hook_malformed(error.to_string()))?;
        let output = self
            .execute(target, "doctor", stdin, deadline, true)
            .await?;
        HookDoctorReply::parse(&output.stdout)
    }
}

#[async_trait]
impl CronHookRunner for DaemonHookRunner {
    async fn run_cron(
        &self,
        target: &HookTarget,
        request: &HookRequest,
        deadline: RequestDeadline,
    ) -> Result<CronHookOutcome, sc_error::Error> {
        let output = self.execute_cron(target, request, deadline).await?;
        let reply = parse_cron_tick_reply(&output.stdout)
            .map_err(|error| with_stderr_tail(error, &output.stderr))?;
        Ok(CronHookOutcome {
            reply,
            elapsed_ms: output.elapsed_ms,
            stderr_tail: String::from_utf8_lossy(stderr_tail(&output.stderr)).into_owned(),
        })
    }

    async fn stop_cron(
        &self,
        target: &HookTarget,
        request: &HookRequest,
        deadline: RequestDeadline,
    ) -> Result<CronStopReply, sc_error::Error> {
        let output = self.execute_cron(target, request, deadline).await?;
        let mut reply = parse_cron_stop_reply(&output.stdout)
            .map_err(|error| with_stderr_tail(error, &output.stderr))?;
        reply.stderr_tail = String::from_utf8_lossy(stderr_tail(&output.stderr)).into_owned();
        Ok(reply)
    }
}

pub(crate) fn runner_budget(timeout_ms: u32, remaining: Duration) -> Option<Duration> {
    doctor_budget(
        timeout_ms,
        remaining.checked_sub(Duration::from_millis(u64::from(HOOK_ACTION_RESERVE_MS)))?,
    )
}

pub(crate) fn doctor_budget(timeout_ms: u32, remaining: Duration) -> Option<Duration> {
    let budget = remaining.min(Duration::from_millis(timeout_ms.into()));
    (!budget.is_zero()).then_some(budget)
}

fn remaining_spawn_budget(
    phase: &PhaseId,
    budget: Duration,
    elapsed: Duration,
) -> Result<Duration, sc_error::Error> {
    budget
        .checked_sub(elapsed)
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| {
            atm_error::atm_hook_timeout((phase).as_str(), "budget exhausted before spawn")
        })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::sync::Mutex;

    use atm_core::atm_temp::ProcessEnvSource;
    use atm_core::boundary::{CronSchedule, HookName, HookRegistration};

    use atm_core::hook::{HOOK_SCHEMA_VERSION, HookCaller};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id};
    use tracing::{Event, Subscriber};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::registry::LookupSpan;

    use super::*;

    #[derive(Clone, Default)]
    struct CapturedFields(BTreeMap<String, String>);

    impl Visit for CapturedFields {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().into(), format!("{value:?}"));
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().into(), value.into());
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            self.0.insert(field.name().into(), value.to_string());
        }
    }

    #[derive(Clone, Default)]
    struct KillEventCapture(Arc<Mutex<Vec<CapturedFields>>>);

    impl<S> Layer<S> for KillEventCapture
    where
        S: Subscriber + for<'lookup> LookupSpan<'lookup>,
    {
        fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
            let mut fields = CapturedFields::default();
            attrs.record(&mut fields);
            ctx.span(id)
                .expect("new span is registered")
                .extensions_mut()
                .insert(fields);
        }

        fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
            let mut fields = CapturedFields::default();
            if let Some(scope) = ctx.event_scope(event) {
                for span in scope.from_root() {
                    if let Some(span_fields) = span.extensions().get::<CapturedFields>() {
                        fields.0.extend(span_fields.0.clone());
                    }
                }
            }
            event.record(&mut fields);
            if fields
                .0
                .get("outcome")
                .is_some_and(|value| value == "killed")
            {
                self.0.lock().expect("capture lock").push(fields);
            }
        }
    }

    struct TestEnv(BTreeMap<String, String>);

    fn fold_lookup(values: &BTreeMap<String, String>, key: &str) -> Option<String> {
        values
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.clone())
    }

    impl EnvSource for TestEnv {
        fn var(&self, key: &str) -> Option<String> {
            if cfg!(windows) {
                fold_lookup(&self.0, key)
            } else {
                self.0.get(key).cloned()
            }
        }
    }

    struct WindowsEnv(BTreeMap<String, String>);

    impl EnvSource for WindowsEnv {
        fn var(&self, key: &str) -> Option<String> {
            fold_lookup(&self.0, key)
        }
    }

    struct CountingEnv {
        inner: WindowsEnv,
        calls: Cell<usize>,
    }

    impl EnvSource for CountingEnv {
        fn var(&self, key: &str) -> Option<String> {
            self.calls.set(self.calls.get() + 1);
            self.inner.var(key)
        }
    }

    struct Fixture {
        _root: TempDir,
        target: HookTarget,
        env: TestEnv,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let cwd = root.path().canonicalize().unwrap();
            let module_path = cwd.join("fixture_hook.py");
            fs::write(
                &module_path,
                include_str!("../tests/hook_fixture/fixture_hook.py"),
            )
            .unwrap();
            fs::write(
                cwd.join("fixture_reply.json"),
                r#"{"result":"pass-through"}"#,
            )
            .unwrap();
            let mut values = BTreeMap::from([
                (
                    "PATH".into(),
                    ProcessEnvSource.var("PATH").expect("test PATH"),
                ),
                ("HOME".into(), cwd.to_string_lossy().into_owned()),
                ("ATM_BK3_LEAK_SENTINEL".into(), "1".into()),
            ]);
            if cfg!(windows) {
                for key in ["SystemRoot", "USERPROFILE"] {
                    values.insert(
                        key.into(),
                        ProcessEnvSource.var(key).expect("Windows environment"),
                    );
                }
            }
            Self {
                _root: root,
                env: TestEnv(values),
                target: HookTarget {
                    team: "test-team".parse().unwrap(),
                    phase: PhaseId::parse("bk").unwrap(),
                    module_path,
                    cwd,
                    timeout_ms: 30_000,
                    custom: json!({"goal":"ship", "n":[1,{"y":null}]})
                        .as_object()
                        .unwrap()
                        .clone(),
                },
            }
        }

        fn request(&self, hook: &str) -> HookRequest {
            HookRequest {
                schema_version: HOOK_SCHEMA_VERSION.into(),
                hook: HookName::parse(hook).unwrap(),
                team: self.target.team.clone(),
                phase: self.target.phase.clone(),
                caller: HookCaller {
                    identity: "test-agent".parse().unwrap(),
                    team: self.target.team.clone(),
                    host: None,
                },
                request: json!({"args": ["check"], "created_by": "test-agent"}),
                custom: self.target.custom.clone(),
            }
        }

        fn runner(&self) -> DaemonHookRunner {
            DaemonHookRunner::new(&self.env)
        }
        fn script(&self, source: &str) {
            fs::write(&self.target.module_path, source).unwrap();
        }
        fn reply(&self, reply: Value) {
            fs::write(
                self.target.cwd.join("fixture_reply.json"),
                serde_json::to_vec(&reply).unwrap(),
            )
            .unwrap();
        }
        fn json(&self, name: &str) -> Value {
            serde_json::from_slice(&fs::read(self.target.cwd.join(name)).unwrap()).unwrap()
        }
        fn no_spawn(&self) {
            assert!(!self.target.cwd.join("fixture_request.json").exists());
        }
        async fn run(&self) -> Result<HookOutcome, sc_error::Error> {
            self.runner()
                .run(
                    &self.target,
                    &self.request("task.close"),
                    RequestDeadline::after(Duration::from_secs(60)),
                )
                .await
        }
    }

    #[test]
    fn runner_debug_reports_its_type() {
        let fixture = Fixture::new();
        assert!(format!("{:?}", fixture.runner()).starts_with("DaemonHookRunner"));
    }

    #[tokio::test]
    async fn controlled_deadline_expires_only_after_explicit_advance() {
        let fixture = Fixture::new();
        fixture.script("import threading\nthreading.Event().wait()\n");
        let deadline = Arc::new(ControlledHookDeadline::new());
        let runner = DaemonHookRunner::with_controlled_deadline(&fixture.env, deadline.clone());
        let target = fixture.target.clone();
        let request = fixture.request("task.close");
        let run = tokio::spawn(async move {
            runner
                .run(
                    &target,
                    &request,
                    RequestDeadline::after(Duration::from_secs(10)),
                )
                .await
        });
        deadline.wait_for_process_registration().await;
        assert!(!run.is_finished(), "controlled deadline has not advanced");
        deadline.advance();
        let error = run
            .await
            .expect("runner task joins")
            .expect_err("controlled expiry");
        assert_eq!(error.code(), atm_error::ATM_HOOK_TIMEOUT);
        fixture.no_spawn();
    }

    #[test]
    fn runner_budget_rules() {
        for (timeout, remaining, expected) in [
            (2500, 10000, Some(2500)),
            (2500, 2000, Some(1500)),
            (30000, 600, Some(100)),
            (2500, 500, None),
            (2500, 0, None),
        ] {
            assert_eq!(
                runner_budget(timeout, Duration::from_millis(remaining)),
                expected.map(Duration::from_millis)
            );
        }
    }

    #[test]
    fn doctor_budget_has_no_reserve() {
        for (timeout, remaining, expected) in [
            (2500, 600, Some(600)),
            (2500, 10000, Some(2500)),
            (2500, 0, None),
        ] {
            assert_eq!(
                doctor_budget(timeout, Duration::from_millis(remaining)),
                expected.map(Duration::from_millis)
            );
        }
    }

    #[test]
    fn exhausted_post_permit_budget_reports_before_spawn() {
        let phase = PhaseId::parse("bk").unwrap();
        let error =
            remaining_spawn_budget(&phase, Duration::from_millis(1), Duration::from_millis(1))
                .unwrap_err();
        assert_eq!(
            atm_error::render(&error),
            atm_error::render(&atm_error::atm_hook_timeout(
                phase.as_str(),
                "budget exhausted before spawn"
            ))
        );
    }

    #[test]
    fn hook_env_rules() {
        let team = "test-team".parse().unwrap();
        let phase = PhaseId::parse("bk").unwrap();
        let unix = BTreeMap::from([
            ("PATH".into(), "/bin".into()),
            ("HOME".into(), "/home/test".into()),
        ]);
        assert_eq!(
            hook_env(&TestEnv(unix.clone()), &team, &phase, false, false)
                .unwrap()
                .len(),
            4
        );
        let cron: BTreeMap<_, _> = hook_env(&TestEnv(unix.clone()), &team, &phase, false, true)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            cron.get(&OsString::from("ATM_IDENTITY")),
            Some(&OsString::from("cron"))
        );
        assert_eq!(
            cron.get(&OsString::from("ATM_TEAM")),
            Some(&OsString::from("tool"))
        );
        assert_eq!(
            cron.get(&OsString::from("ATM_PHASE")),
            Some(&OsString::from("bk"))
        );
        for key in ["PATH", "HOME"] {
            let mut values = unix.clone();
            values.remove(key);
            let error = hook_env(&TestEnv(values), &team, &phase, false, false).unwrap_err();
            assert_eq!(error.code(), atm_error::ATM_HOOK_EXIT);
            assert!(atm_error::render(&error).contains(key));
        }
        let windows = BTreeMap::from([
            ("Path".into(), "C:\\Python".into()),
            ("SystemRoot".into(), "C:\\Windows".into()),
            ("USERPROFILE".into(), "C:\\Users\\test".into()),
        ]);
        let captured: BTreeMap<_, _> =
            hook_env(&WindowsEnv(windows.clone()), &team, &phase, true, false)
                .unwrap()
                .into_iter()
                .collect();
        assert_eq!(
            captured.get(&OsString::from("PATH")),
            Some(&OsString::from("C:\\Python"))
        );
        assert!(!captured.contains_key(&OsString::from("HOME")));
        for key in ["SystemRoot", "USERPROFILE", "Path"] {
            let mut values = windows.clone();
            values.remove(key);
            assert_eq!(
                hook_env(&WindowsEnv(values), &team, &phase, true, false)
                    .unwrap_err()
                    .code(),
                atm_error::ATM_HOOK_EXIT
            );
        }
    }

    #[test]
    fn windows_env_lookup_is_one_call_per_key() {
        let team = "test-team".parse().unwrap();
        let phase = PhaseId::parse("bk").unwrap();
        let env = CountingEnv {
            inner: WindowsEnv(BTreeMap::from([
                ("pAtH".into(), "C:\\Py".into()),
                ("systemroot".into(), "C:\\Windows".into()),
                ("UserProfile".into(), "C:\\Users\\t".into()),
            ])),
            calls: Cell::new(0),
        };

        let actual: BTreeMap<_, _> = hook_env(&env, &team, &phase, true, false)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(env.calls.get(), 4);
        assert_eq!(
            actual,
            BTreeMap::from([
                (OsString::from("PATH"), OsString::from("C:\\Py")),
                (OsString::from("SystemRoot"), OsString::from("C:\\Windows")),
                (
                    OsString::from("USERPROFILE"),
                    OsString::from("C:\\Users\\t"),
                ),
                (OsString::from("ATM_TEAM"), OsString::from("test-team")),
                (OsString::from("ATM_PHASE"), OsString::from("bk")),
            ])
        );
        assert_eq!(env.var(&"X".repeat(70)), None);
    }

    #[tokio::test]
    async fn configured_environment_has_only_explicit_contract_keys() {
        let fixture = Fixture::new();
        let spec = fixture
            .runner()
            .spec(&fixture.target, "task.close")
            .await
            .unwrap();
        let actual: BTreeMap<_, _> = spec.env.into_iter().collect();
        let mut expected = BTreeMap::from([
            (
                OsString::from("PATH"),
                fixture.env.var("PATH").unwrap().into(),
            ),
            ("HOME".into(), fixture.env.var("HOME").unwrap().into()),
            ("ATM_TEAM".into(), "test-team".into()),
            ("ATM_PHASE".into(), "bk".into()),
        ]);
        if cfg!(windows) {
            for key in ["SystemRoot", "USERPROFILE"] {
                expected.insert(key.into(), fixture.env.var(key).unwrap().into());
            }
        }
        assert_eq!(actual, expected);
        assert_eq!(
            spec.args,
            [
                fixture.target.module_path.as_os_str(),
                std::ffi::OsStr::new("task.close")
            ]
        );
        assert_eq!(spec.cwd, fixture.target.cwd);
    }

    #[tokio::test]
    async fn stdin_is_the_request_and_custom_is_byte_identical() {
        let fixture = Fixture::new();
        let request = fixture.request("task.close");
        assert_eq!(fixture.run().await.unwrap().reply, HookReply::PassThrough);
        let raw = fs::read(fixture.target.cwd.join("fixture_request.json")).unwrap();
        assert_eq!(raw, serde_json::to_vec(&request).unwrap());
        assert_eq!(
            serde_json::to_string(&fixture.json("fixture_request.json")["custom"]).unwrap(),
            serde_json::to_string(&fixture.target.custom).unwrap()
        );
        assert_eq!(fixture.json("fixture_argv.json"), json!(["task.close"]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runner_passes_daemon_path_and_home_values() {
        let output = environment_probe_output("task").await;
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cron_runner_passes_scheduler_identity_to_real_hook_child() {
        let output = environment_probe_output("cron").await;
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    async fn environment_probe_output(mode: &str) -> SpawnedOutput {
        let mut env: Vec<_> = std::env::vars_os()
            .filter(|(name, _)| name != "ATM_BK3_LEAK_SENTINEL")
            .collect();
        env.push((
            OsString::from("ATM_BK3_LEAK_SENTINEL"),
            OsString::from(mode),
        ));
        spawn_with_deadline(
            SpawnSpec {
                program: std::env::current_exe().unwrap(),
                args: vec![
                    "--exact".into(),
                    "hook_runner::tests::environment_child_probe".into(),
                    "--ignored".into(),
                    "--nocapture".into(),
                ],
                env,
                cwd: std::env::current_dir().unwrap(),
                stdin_pending: None,
            },
            &[],
            Duration::from_secs(60),
        )
        .await
        .unwrap()
    }

    #[ignore = "runs only in the sentinel child process"]
    #[tokio::test]
    async fn environment_child_probe() {
        let mode = ProcessEnvSource.var("ATM_BK3_LEAK_SENTINEL");
        if !matches!(mode.as_deref(), Some("task" | "cron")) {
            return;
        }
        let cron = mode.as_deref() == Some("cron");
        let fixture = Fixture::new();
        if cron {
            fixture
                .runner()
                .run_cron(
                    &fixture.target,
                    &fixture.request("cron.tick"),
                    RequestDeadline::after(Duration::from_secs(60)),
                )
                .await
                .unwrap();
        } else {
            fixture.run().await.unwrap();
        }
        let environment = fixture.json("fixture_env.json");
        for key in ["PATH", "HOME"] {
            assert_eq!(environment[key], fixture.env.var(key).unwrap());
        }
        assert_eq!(
            environment["ATM_TEAM"],
            if cron { "tool" } else { "test-team" }
        );
        assert_eq!(environment["ATM_PHASE"], "bk");
        if cron {
            assert_eq!(environment["ATM_IDENTITY"], "cron");
        } else {
            assert!(environment.get("ATM_IDENTITY").is_none());
        }
        assert!(environment.get("ATM_BK3_LEAK_SENTINEL").is_none());
        assert_eq!(
            Path::new(&fs::read_to_string(fixture.target.cwd.join("fixture_cwd.txt")).unwrap())
                .canonicalize()
                .unwrap(),
            fixture.target.cwd.canonicalize().unwrap()
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_runner_works_without_home_and_with_mixed_case_path() {
        let mut fixture = Fixture::new();
        fixture.env.0.remove("HOME");
        let path = fixture.env.0.remove("PATH").unwrap();
        fixture.env.0.insert("Path".into(), path);
        assert_eq!(fixture.run().await.unwrap().reply, HookReply::PassThrough);
    }

    #[tokio::test]
    async fn nonzero_exit_returns_hook_exit_with_stderr_tail() {
        let fixture = Fixture::new();
        fixture
            .script("import sys\nsys.stderr.write('prefix' + 'x' * 600 + 'TAIL')\nsys.exit(3)\n");
        let error = fixture.run().await.unwrap_err();
        assert_eq!(error.code(), atm_error::ATM_HOOK_EXIT);
        assert!(atm_error::render(&error).starts_with("HOOK.EXIT: exit 3: "));
        assert_eq!(
            atm_error::render(&error),
            atm_error::render(&atm_error::atm_hook_exit(
                (HookExitCause::Exit {
                    code: 3,
                    stderr_tail: format!("{}TAIL", "x".repeat(508)),
                })
                .to_string()
            ))
        );
        assert!(!atm_error::render(&error).contains("prefix"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hook_killed_by_signal_reports_signal() {
        let fixture = Fixture::new();
        fixture.script("import os,signal,sys\nsys.stderr.write('x' * 600 + 'signal-tail')\nsys.stderr.flush()\nos.kill(os.getpid(),signal.SIGKILL)\n");
        let error = fixture.run().await.unwrap_err();
        assert_eq!(
            atm_error::render(&error),
            atm_error::render(&atm_error::atm_hook_exit(
                (HookExitCause::Signal(9)).to_string()
            ))
        );
        assert_eq!(
            atm_error::ErrorWire::of(&error).cause.as_deref(),
            Some(format!("stderr tail: {}signal-tail", "x".repeat(501)).as_str())
        );
    }

    #[tokio::test]
    async fn module_exception_returns_hook_exit_with_traceback_tail() {
        let fixture = Fixture::new();
        fixture.script("raise ValueError('boom')\n");
        let error = fixture.run().await.unwrap_err();
        assert_eq!(error.code(), atm_error::ATM_HOOK_EXIT);
        assert!(atm_error::render(&error).contains("ValueError: boom"));
    }

    #[tokio::test]
    async fn not_json_stdout_is_malformed() {
        let fixture = Fixture::new();
        fixture.script("print('not json')\n");
        assert_eq!(
            fixture.run().await.unwrap_err().code(),
            atm_error::ATM_HOOK_MALFORMED
        );
    }

    #[tokio::test]
    async fn malformed_task_reply_exposes_redacted_diagnostics_to_hook_caller() {
        let fixture = Fixture::new();
        fixture.script("import sys\nsys.stderr.write('task-hook-diagnostic token=planted-secret')\nprint('{')\n");
        let error = fixture.run().await.unwrap_err();
        assert_eq!(error.code(), atm_error::ATM_HOOK_MALFORMED);
        let display = atm_error::render(&error);
        assert_eq!(display, atm_error::ErrorWire::of(&error).message);
        for displayed in [atm_error::render(&error), display.clone()] {
            assert!(displayed.contains(&fixture.target.module_path.display().to_string()));
            assert!(displayed.contains("task-hook-diagnostic"));
            assert!(displayed.contains("token=[REDACTED]"));
            assert!(!displayed.contains("planted-secret"));
        }
        assert!(
            atm_error::ErrorWire::of(&error)
                .cause
                .as_deref()
                .expect("structured diagnostic cause")
                .contains("task-hook-diagnostic")
        );
    }

    #[tokio::test]
    async fn malformed_cron_reply_retains_the_stderr_tail() {
        let fixture = Fixture::new();
        fixture
            .script("import sys\nsys.stderr.write('controlled-parser-diagnostic')\nprint('{')\n");
        let error = fixture
            .runner()
            .run_cron(
                &fixture.target,
                &fixture.request("cron.tick"),
                RequestDeadline::after(Duration::from_secs(5)),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code(), atm_error::ATM_HOOK_MALFORMED);
        assert_eq!(
            atm_error::ErrorWire::of(&error).cause.as_deref(),
            Some("stderr tail: controlled-parser-diagnostic")
        );
    }

    #[tokio::test]
    async fn successful_cron_hooks_retain_bounded_stderr() {
        let fixture = Fixture::new();
        fixture.script("import sys\nsys.stderr.write('x' * 600 + 'tail-marker')\nprint('{\"result\":\"pass-through\"}')\n");
        let tick = fixture
            .runner()
            .run_cron(
                &fixture.target,
                &fixture.request("cron.tick"),
                RequestDeadline::after(Duration::from_secs(5)),
            )
            .await
            .unwrap();
        assert_eq!(tick.stderr_tail.len(), 512);
        assert!(tick.stderr_tail.ends_with("tail-marker"));
        fixture.script("import sys\nsys.stderr.write('stop-marker')\nprint('{\"stop\":false}')\n");
        let stop = fixture
            .runner()
            .stop_cron(
                &fixture.target,
                &fixture.request("cron.stop"),
                RequestDeadline::after(Duration::from_secs(5)),
            )
            .await
            .unwrap();
        assert_eq!(stop.stderr_tail, "stop-marker");
    }

    #[tokio::test]
    async fn python3_missing_returns_hook_exit() {
        let mut fixture = Fixture::new();
        fixture
            .env
            .0
            .insert("PATH".into(), fixture.target.cwd.to_str().unwrap().into());
        let error = fixture.run().await.unwrap_err();
        assert_eq!(error.code(), atm_error::ATM_HOOK_EXIT);
        assert!(atm_error::render(&error).contains(if cfg!(windows) {
            "python not found on PATH"
        } else {
            "python3 not found on PATH"
        }));
        fixture.no_spawn();
    }

    #[tokio::test]
    async fn module_path_missing_returns_hook_exit() {
        let fixture = Fixture::new();
        fs::remove_file(&fixture.target.module_path).unwrap();
        let error = fixture.run().await.unwrap_err();
        assert!(atm_error::render(&error).starts_with(&format!(
            "HOOK.EXIT: cannot run {}: ",
            fixture.target.module_path.display()
        )));
        fixture.no_spawn();
    }

    #[tokio::test]
    async fn cwd_missing_returns_hook_exit() {
        let mut fixture = Fixture::new();
        fixture.target.cwd = fixture.target.cwd.join("missing");
        assert!(
            fixture
                .run()
                .await
                .unwrap_err()
                .message()
                .starts_with(&format!(
                    "HOOK.EXIT: cannot run {}: ",
                    fixture.target.cwd.display()
                ))
        );
        fixture.no_spawn();
    }

    #[tokio::test(start_paused = true)]
    async fn zero_remaining_budget_returns_timeout_without_spawn() {
        let fixture = Fixture::new();
        let error = fixture
            .runner()
            .run(
                &fixture.target,
                &fixture.request("task.close"),
                RequestDeadline::after(Duration::ZERO),
            )
            .await
            .unwrap_err();
        assert_eq!(
            atm_error::render(&error),
            atm_error::render(&atm_error::atm_hook_timeout(
                fixture.target.phase.as_str(),
                "request budget exhausted before the hook ran"
            ))
        );
        fixture.no_spawn();
    }

    #[tokio::test(start_paused = true)]
    async fn doctor_expired_deadline_times_out_without_spawn() {
        let fixture = Fixture::new();
        let error = fixture
            .runner()
            .doctor(&fixture.target, RequestDeadline::after(Duration::ZERO))
            .await
            .unwrap_err();
        assert_eq!(
            atm_error::render(&error),
            atm_error::render(&atm_error::atm_hook_timeout(
                fixture.target.phase.as_str(),
                "doctor budget exhausted"
            ))
        );
        fixture.no_spawn();
    }

    #[tokio::test(start_paused = true)]
    async fn saturated_runner_times_out_without_spawn() {
        let mut fixture = Fixture::new();
        fixture.target.timeout_ms = 2500;
        let error = DaemonHookRunner::with_limit(&fixture.env, 0)
            .run(
                &fixture.target,
                &fixture.request("task.close"),
                RequestDeadline::after(Duration::from_secs(10)),
            )
            .await
            .unwrap_err();
        assert_eq!(
            atm_error::render(&error),
            atm_error::render(&atm_error::atm_hook_timeout(
                fixture.target.phase.as_str(),
                "hook concurrency limit reached"
            ))
        );
        fixture.no_spawn();
    }

    #[tokio::test]
    async fn runner_timeout_returns_hook_timeout() {
        let mut fixture = Fixture::new();
        fixture.target.timeout_ms = 172_800_000;
        fixture.script("import threading\nthreading.Event().wait()\n");
        let deadline = Arc::new(ControlledHookDeadline::new());
        let runner = DaemonHookRunner::with_controlled_deadline(&fixture.env, deadline.clone());
        let target = fixture.target.clone();
        let request = fixture.request("task.close");
        let run = tokio::spawn(async move {
            runner
                .run(
                    &target,
                    &request,
                    RequestDeadline::after(Duration::from_secs(86_400)),
                )
                .await
        });
        deadline.wait_for_process_registration().await;
        assert!(
            !run.is_finished(),
            "the controlled deadline has not advanced"
        );
        deadline.advance();
        let error = run
            .await
            .expect("runner task joins")
            .expect_err("controlled timeout");
        assert_eq!(error.code(), atm_error::ATM_HOOK_TIMEOUT);
        let message = atm_error::render(&error);
        assert!(message.starts_with("HOOK.TIMEOUT: phase bk: "));
        assert!(
            message.contains("(limited by request deadline)"),
            "expected the effective request budget to limit the process timeout, got: {message}"
        );
    }

    #[test]
    fn timeout_reports_effective_budget_and_binding_limit() {
        let phase = PhaseId::parse("bk").unwrap();
        let configured_timeout = runner_budget(200, Duration::from_secs(60)).unwrap();
        assert_eq!(configured_timeout, Duration::from_millis(200));
        let configured_timeout_error = spawn_failure_error(
            &phase,
            200,
            configured_timeout,
            SpawnFailure::TimedOut {
                after_ms: 200,
                stderr_tail: Vec::new(),
            },
        );
        assert_eq!(
            atm_error::render(&configured_timeout_error),
            concat!(
                "HOOK.TIMEOUT: phase bk: no reply within 200 ms (limited by configured timeout)\n",
                "  Recovery: Make the hook reply within its timeout or raise the timeout within the budget, then retry."
            )
        );

        let request_deadline = runner_budget(30000, Duration::from_millis(600)).unwrap();
        assert_eq!(request_deadline, Duration::from_millis(100));
        let request_deadline_error = spawn_failure_error(
            &phase,
            30000,
            request_deadline,
            SpawnFailure::TimedOut {
                after_ms: 75,
                stderr_tail: Vec::new(),
            },
        );
        assert_eq!(
            atm_error::render(&request_deadline_error),
            concat!(
                "HOOK.TIMEOUT: phase bk: no reply within 75 ms (limited by request deadline)\n",
                "  Recovery: Make the hook reply within its timeout or raise the timeout within the budget, then retry."
            )
        );
    }

    #[test]
    fn spawn_failure_keeps_non_timeout_error_unchanged() {
        let phase = PhaseId::parse("bk").unwrap();
        let expected = atm_error::atm_hook_malformed("invalid reply");
        let actual = spawn_failure_error(
            &phase,
            30000,
            Duration::from_millis(100),
            SpawnFailure::Failed(expected.clone()),
        );
        assert_eq!(actual.code(), expected.code());
        assert_eq!(
            atm_error::ErrorWire::of(&actual),
            atm_error::ErrorWire::of(&expected)
        );
    }

    #[tokio::test]
    async fn module_exiting_without_reading_stdin_reports_its_exit_code() {
        let mut fixture = Fixture::new();
        fixture
            .target
            .custom
            .insert("padding".into(), Value::String("x".repeat(128 * 1024)));
        fixture.script("import sys\nsys.exit(3)\n");
        assert!(
            fixture
                .run()
                .await
                .unwrap_err()
                .message()
                .starts_with("HOOK.EXIT: exit 3")
        );
    }

    #[tokio::test]
    async fn module_never_reading_stdin_times_out() {
        let mut fixture = Fixture::new();
        fixture.target.timeout_ms = 30_000;
        fixture
            .target
            .custom
            .insert("padding".into(), Value::String("x".repeat(8 * 1024 * 1024)));
        fixture.script("import threading\nthreading.Event().wait()\n");
        let deadline = Arc::new(ControlledHookDeadline::new());
        let runner = DaemonHookRunner::with_controlled_deadline(&fixture.env, deadline.clone());
        let target = fixture.target.clone();
        let request = fixture.request("task.close");
        let run = tokio::spawn(async move {
            runner
                .run(
                    &target,
                    &request,
                    RequestDeadline::after(Duration::from_secs(86_400)),
                )
                .await
        });
        deadline.wait_for_stdin_pending().await;
        assert!(!run.is_finished(), "the child stdin write is blocked");
        deadline.advance();
        let error = run
            .await
            .expect("runner task joins")
            .expect_err("controlled timeout");
        assert_eq!(error.code(), atm_error::ATM_HOOK_TIMEOUT);
    }

    #[tokio::test]
    async fn stdout_over_cap_is_malformed() {
        let fixture = Fixture::new();
        fixture.script("import sys,threading\nsys.stdout.write('x' * ((1 << 20) + 1))\nsys.stdout.flush()\nthreading.Event().wait()\n");
        let error = fixture.run().await.unwrap_err();
        assert_eq!(error.code(), atm_error::ATM_HOOK_MALFORMED);
        assert!(atm_error::render(&error).contains("stdout exceeds"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn oversized_output_kills_the_hook() {
        let fixture = Fixture::new();
        fixture.script("import sys,threading\nsys.stdout.write('x' * ((1 << 20) + 1))\nsys.stdout.flush()\nthreading.Event().wait()\n");

        let error = fixture
            .run()
            .await
            .expect_err("oversized output kills the hook");
        assert_eq!(error.code(), atm_error::ATM_HOOK_MALFORMED);
    }

    #[test]
    fn hook_spawn_span_attaches_hook_fields_to_child_events() {
        let capture = KillEventCapture::default();
        let subscriber = tracing_subscriber::registry().with(capture.clone());
        let fixture = Fixture::new();
        tracing::subscriber::with_default(subscriber, || {
            hook_spawn_span(&fixture.target, "task.close", Duration::from_secs(30)).in_scope(
                || {
                    tracing::warn!(outcome = "killed", elapsed_ms = 1, "controlled kill event");
                },
            );
        });
        let events = capture.0.lock().expect("capture lock");
        assert_eq!(events.len(), 1, "controlled event is captured once");
        let fields = &events[0].0;
        assert_eq!(fields.get("team").map(String::as_str), Some("test-team"));
        assert_eq!(fields.get("phase").map(String::as_str), Some("bk"));
        assert_eq!(fields.get("hook").map(String::as_str), Some("task.close"));
        assert_eq!(fields.get("budget_ms").map(String::as_str), Some("30000"));
    }

    #[tokio::test]
    async fn doctor_sends_team_phase_custom_and_returns_findings() {
        let fixture = Fixture::new();
        fixture.reply(json!({"success":true,"message":"ok","findings":[{"severity":"warning","code":"TEST","message":"check"}]}));
        let registration: HookRegistration = serde_json::from_value(json!({
            "team":"test-team", "phase":"bk", "hook":"task.close", "module_path":fixture.target.module_path,
            "cwd":fixture.target.cwd, "timeout_ms":30000, "custom":fixture.target.custom,
            "active":true, "registered_by":"test-agent", "registered_at":"2026-10-18T00:00:00Z", "disabled_at":null
        })).unwrap();
        let schedule: CronSchedule = serde_json::from_value(json!({
            "id":1, "generation":1, "team":"test-team", "phase":"bk", "name":"goal", "cron_expr":"* * * * * *",
            "module_path":fixture.target.module_path, "cwd":fixture.target.cwd, "args":[], "timeout_ms":30000,
            "jitter_s":0, "custom":fixture.target.custom, "stop":{"kind":"hook"}, "active":true,
            "created_by":"test-agent", "created_at":"2026-10-18T00:00:00Z", "last_run_at":null, "last_outcome":null, "ended_at":null
        })).unwrap();
        for target in [HookTarget::from(&registration), HookTarget::from(&schedule)] {
            let reply = fixture
                .runner()
                .doctor(&target, RequestDeadline::after(Duration::from_secs(60)))
                .await
                .unwrap();
            assert!(reply.success);
            assert_eq!(reply.findings.len(), 1);
            assert_eq!(
                fixture.json("fixture_request.json"),
                serde_json::to_value(HookDoctorRequest::for_target(&target)).unwrap()
            );
            assert_eq!(fixture.json("fixture_argv.json"), json!(["doctor"]));
        }
        fixture.reply(json!({"ok":1}));
        assert_eq!(
            fixture
                .runner()
                .doctor(
                    &fixture.target,
                    RequestDeadline::after(Duration::from_secs(60))
                )
                .await
                .unwrap_err()
                .code(),
            atm_error::ATM_HOOK_MALFORMED
        );
    }

    #[tokio::test]
    async fn fixture_dispatches_task_and_cron_entrypoints() {
        let fixture = Fixture::new();
        let request = fixture.request("task.start");
        assert_eq!(
            fixture
                .runner()
                .run(
                    &fixture.target,
                    &request,
                    RequestDeadline::after(Duration::from_secs(60))
                )
                .await
                .unwrap()
                .reply,
            HookReply::NotApplicable
        );
        fs::write(fixture.target.cwd.join("fixture_hooks.txt"), "task.start\n").unwrap();
        assert_eq!(
            fixture
                .runner()
                .run(
                    &fixture.target,
                    &request,
                    RequestDeadline::after(Duration::from_secs(60))
                )
                .await
                .unwrap()
                .reply,
            HookReply::PassThrough
        );
        assert_eq!(
            fixture
                .runner()
                .run(
                    &fixture.target,
                    &fixture.request("cron.tick"),
                    RequestDeadline::after(Duration::from_secs(60))
                )
                .await
                .unwrap()
                .reply,
            HookReply::PassThrough
        );
    }
}
