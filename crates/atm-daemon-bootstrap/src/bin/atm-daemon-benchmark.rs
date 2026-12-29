//! Feature-gated isolated benchmark entrypoint.
//!
//! The shipped `atm-daemon` binary cannot select a disabled received hook.
//! Capacity tooling must build this target with `benchmark-harness` and pass
//! an explicit subcommand on its command line.

use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use std::{env, process};

use atm_core::observability::NullObservability;
use atm_core::send::{
    SendMessageSource, WriteRequest, preflight_write_source_request,
    prepare_write_with_preflight_async_runtime,
};
use atm_core::types::{AgentName, IsoTimestamp, TeamName};
use atm_daemon_bootstrap::BenchmarkHookMode;
use atm_storage::{Message, MessageEnvelope, MessageKey};
use tokio::task::JoinSet;

const DIRECT_STORAGE_TEAM: &str = "capacity-direct-team";
const DIRECT_STORAGE_RECIPIENT: &str = "capacity-direct-recipient";
const DIRECT_STORAGE_SENDER: &str = "capacity-direct-agent";
const CORE_WRITE_TEAM: &str = "capacity-core-team";
const CORE_WRITE_RECIPIENT: &str = "capacity-core-recipient";
const CORE_WRITE_SENDER: &str = "capacity-core-agent";

#[derive(Debug)]
enum BenchmarkInvocation {
    Daemon(BenchmarkHookMode),
    DirectStorageAdmission {
        messages: NonZeroUsize,
        workers: NonZeroUsize,
        minimum_intervals: NonZeroUsize,
        target_duration_seconds: u64,
    },
    DirectCoreWrite {
        messages: NonZeroUsize,
        workers: NonZeroUsize,
        minimum_intervals: NonZeroUsize,
        target_duration_seconds: u64,
    },
}

#[tokio::main]
async fn main() {
    let result = match benchmark_invocation_from_args() {
        Ok(BenchmarkInvocation::Daemon(mode)) => {
            atm_daemon_bootstrap::run_benchmark_daemon(mode).await
        }
        Ok(BenchmarkInvocation::DirectStorageAdmission {
            messages,
            workers,
            minimum_intervals,
            target_duration_seconds,
        }) => {
            run_direct_storage_admission(
                messages,
                workers,
                minimum_intervals,
                target_duration_seconds,
            )
            .await
        }
        Ok(BenchmarkInvocation::DirectCoreWrite {
            messages,
            workers,
            minimum_intervals,
            target_duration_seconds,
        }) => {
            run_direct_core_write(
                messages,
                workers,
                minimum_intervals,
                target_duration_seconds,
            )
            .await
        }
        Err(error) => Err(error),
    };
    let exit_code = match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            replacement_exit_code(&error)
        }
    };
    std::process::exit(exit_code);
}

fn benchmark_invocation_from_args() -> Result<BenchmarkInvocation, sc_error::Error> {
    parse_benchmark_invocation(std::env::args().skip(1))
}

fn parse_benchmark_invocation(
    args: impl IntoIterator<Item = String>,
) -> Result<BenchmarkInvocation, sc_error::Error> {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("--hook-mode") => {
            let mode = args.next().ok_or_else(|| {
                atm_error::atm_config_parse_failed(
                    "usage: atm-daemon-benchmark --hook-mode <active|disabled>",
                )
            })?;
            if args.next().is_some() {
                return Err(atm_error::atm_config_parse_failed(
                    "usage: atm-daemon-benchmark --hook-mode <active|disabled>",
                ));
            }
            BenchmarkHookMode::parse(&mode).map(BenchmarkInvocation::Daemon)
        }
        Some("--direct-storage-admission") => {
            let (messages, workers, minimum_intervals, target_duration_seconds) =
                parse_timed_write_arguments(
                    args,
                    "direct-storage",
                    "usage: atm-daemon-benchmark --direct-storage-admission <count> --workers <count>",
                )?;
            Ok(BenchmarkInvocation::DirectStorageAdmission {
                messages,
                workers,
                minimum_intervals,
                target_duration_seconds,
            })
        }
        Some("--direct-core-write") => {
            let (messages, workers, minimum_intervals, target_duration_seconds) =
                parse_timed_write_arguments(
                    args,
                    "direct-core-write",
                    "usage: atm-daemon-benchmark --direct-core-write <count> --workers <count>",
                )?;
            Ok(BenchmarkInvocation::DirectCoreWrite {
                messages,
                workers,
                minimum_intervals,
                target_duration_seconds,
            })
        }
        _ => Err(atm_error::atm_config_parse_failed(
            "usage: atm-daemon-benchmark --hook-mode <active|disabled> | --direct-storage-admission <count> --workers <count> [--intervals <count> --seconds <count>] | --direct-core-write <count> --workers <count> [--intervals <count> --seconds <count>]",
        )),
    }
}

fn parse_timed_write_arguments(
    mut args: impl Iterator<Item = String>,
    mode: &str,
    usage: &str,
) -> Result<(NonZeroUsize, NonZeroUsize, NonZeroUsize, u64), sc_error::Error> {
    let messages = parse_nonzero_argument(args.next(), &format!("{mode} message count"))?;
    if args.next().as_deref() != Some("--workers") {
        return Err(atm_error::atm_config_parse_failed(usage));
    }
    let workers = parse_nonzero_argument(args.next(), &format!("{mode} worker count"))?;
    let Some(option) = args.next() else {
        return Ok((messages, workers, NonZeroUsize::MIN, 0));
    };
    if option != "--intervals" {
        return Err(atm_error::atm_config_parse_failed(usage));
    }
    let minimum_intervals = parse_nonzero_argument(args.next(), &format!("{mode} interval count"))?;
    if args.next().as_deref() != Some("--seconds") {
        return Err(atm_error::atm_config_parse_failed(usage));
    }
    let target_duration_seconds = args
        .next()
        .ok_or_else(|| atm_error::atm_config_parse_failed(format!("{mode} duration is required")))?
        .parse::<u64>()
        .map_err(|_| {
            atm_error::atm_config_parse_failed(format!(
                "{mode} duration must be a non-negative integer"
            ))
        })?;
    if args.next().is_some() {
        return Err(atm_error::atm_config_parse_failed(usage));
    }
    Ok((
        messages,
        workers,
        minimum_intervals,
        target_duration_seconds,
    ))
}

fn parse_nonzero_argument(
    value: Option<String>,
    name: &str,
) -> Result<NonZeroUsize, sc_error::Error> {
    value
        .ok_or_else(|| atm_error::atm_config_parse_failed(format!("{name} is required")))?
        .parse::<usize>()
        .map_err(|_| {
            atm_error::atm_config_parse_failed(format!("{name} must be a positive integer"))
        })
        .and_then(|value| {
            NonZeroUsize::new(value).ok_or_else(|| {
                atm_error::atm_config_parse_failed(format!("{name} must be a positive integer"))
            })
        })
}

/// Measures only the replacement daemon's async durable-admission seam.
///
/// This command is feature-gated with the daemon benchmark harness and is
/// invoked only after the Python harness has isolated the OS-user store. It
/// deliberately bypasses HTTP, JSON, capability validation, and core send
/// preparation so the resulting rate is the queue-plus-single-SQLite-writer
/// ceiling for the same `AsyncMessageStore` used by the Tokio daemon.
async fn run_direct_storage_admission(
    messages: NonZeroUsize,
    workers: NonZeroUsize,
    minimum_intervals: NonZeroUsize,
    target_duration_seconds: u64,
) -> Result<(), sc_error::Error> {
    let runtime = atm_daemon_bootstrap::assemble_default_runtime()?
        .for_daemon()
        .service_runtime;
    let run_id = env::var("ATM_CAPACITY_RUN_ID").unwrap_or_else(|_| process::id().to_string());
    let target = DirectStorageTarget::from_environment()?;
    run_timed_intervals(
        "async_storage_admission",
        messages,
        workers,
        minimum_intervals,
        target_duration_seconds,
        |offset| {
            run_direct_storage_admission_interval(
                runtime.clone(),
                target.clone(),
                run_id.clone(),
                messages,
                workers,
                offset,
            )
        },
    )
    .await
}

async fn run_timed_intervals<F, Fut>(
    kind: &str,
    messages: NonZeroUsize,
    workers: NonZeroUsize,
    minimum_intervals: NonZeroUsize,
    target_duration_seconds: u64,
    mut run_interval: F,
) -> Result<(), sc_error::Error>
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = Result<(usize, f64), sc_error::Error>>,
{
    let started = Instant::now();
    let mut accepted = 0_usize;
    let mut intervals = Vec::new();
    while intervals.len() < minimum_intervals.get()
        || started.elapsed().as_secs() < target_duration_seconds
    {
        let (interval_accepted, interval_seconds) =
            run_interval(intervals.len() * messages.get()).await?;
        accepted += interval_accepted;
        intervals.push(serde_json::json!({
            "requested_count": messages.get(),
            "accepted_count": interval_accepted,
            "elapsed_seconds": interval_seconds,
            "admissions_per_second": interval_accepted as f64 / interval_seconds,
        }));
    }
    let elapsed_seconds = started.elapsed().as_secs_f64();
    println!(
        "{}",
        serde_json::json!({
            "kind": kind,
            "requested_count": messages.get() * intervals.len(),
            "accepted_count": accepted,
            "worker_count": workers.get(),
            "elapsed_seconds": elapsed_seconds,
            "admissions_per_second": accepted as f64 / elapsed_seconds,
            "intervals": intervals,
        })
    );
    Ok(())
}

async fn run_direct_storage_admission_interval(
    runtime: atm_core::LocalServiceRuntime,
    target: DirectStorageTarget,
    run_id: String,
    messages: NonZeroUsize,
    workers: NonZeroUsize,
    sequence_offset: usize,
) -> Result<(usize, f64), sc_error::Error> {
    let next = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();
    let mut tasks = JoinSet::new();

    for _ in 0..workers.get() {
        let runtime = runtime.clone();
        let next = Arc::clone(&next);
        let run_id = run_id.clone();
        let target = target.clone();
        tasks.spawn(async move {
            let mut accepted = 0_usize;
            loop {
                let sequence = next.fetch_add(1, Ordering::Relaxed);
                if sequence >= messages.get() {
                    return Ok::<usize, sc_error::Error>(accepted);
                }
                let duplicate = runtime
                    .save_message_if_absent_async(direct_storage_message(
                        &target,
                        &run_id,
                        sequence_offset + sequence,
                    ))
                    .await?;
                if duplicate.is_some() {
                    return Err(atm_error::atm_daemon_unavailable_default(
                        "direct storage benchmark generated a duplicate message key",
                    ));
                }
                accepted += 1;
            }
        });
    }

    let mut accepted = 0_usize;
    while let Some(result) = tasks.join_next().await {
        accepted += result.map_err(|error| {
            atm_error::atm_daemon_unavailable_default(format!(
                "direct storage benchmark task failed: {error}"
            ))
        })??;
    }
    Ok((accepted, started.elapsed().as_secs_f64()))
}

#[derive(Clone)]
struct DirectStorageTarget {
    team: TeamName,
    recipient: AgentName,
    sender: AgentName,
}

impl DirectStorageTarget {
    fn from_environment() -> Result<Self, sc_error::Error> {
        let team = env::var("ATM_CAPACITY_STORAGE_TEAM")
            .unwrap_or_else(|_| DIRECT_STORAGE_TEAM.to_owned());
        let recipient = env::var("ATM_CAPACITY_STORAGE_RECIPIENT")
            .unwrap_or_else(|_| DIRECT_STORAGE_RECIPIENT.to_owned());
        let sender = env::var("ATM_CAPACITY_STORAGE_SENDER")
            .unwrap_or_else(|_| DIRECT_STORAGE_SENDER.to_owned());
        Ok(Self {
            team: parse_capacity_team("ATM_CAPACITY_STORAGE_TEAM", &team)?,
            recipient: parse_capacity_agent("ATM_CAPACITY_STORAGE_RECIPIENT", &recipient)?,
            sender: parse_capacity_agent("ATM_CAPACITY_STORAGE_SENDER", &sender)?,
        })
    }
}

fn parse_capacity_team(variable: &str, value: &str) -> Result<TeamName, sc_error::Error> {
    TeamName::from_str(value).map_err(|error| {
        atm_error::atm_config_parse_failed(format!("{variable} must be a valid team name: {error}"))
    })
}

fn parse_capacity_agent(variable: &str, value: &str) -> Result<AgentName, sc_error::Error> {
    AgentName::from_str(value).map_err(|error| {
        atm_error::atm_config_parse_failed(format!(
            "{variable} must be a valid agent name: {error}"
        ))
    })
}

fn direct_storage_message(target: &DirectStorageTarget, run_id: &str, sequence: usize) -> Message {
    Message {
        team: target.team.clone(),
        agent: target.recipient.clone(),
        message_key: MessageKey::new(format!("atm:capacity-direct-{run_id}-{sequence}"))
            .expect("nonempty key"),
        envelope: MessageEnvelope {
            from: target.sender.clone(),
            source_chat_id: None,
            text: format!("capacity-direct-{run_id}-{sequence}"),
            timestamp: IsoTimestamp::now(),
            read: false,
            source_team: Some(target.team.clone()),
            destination_chat_id: None,
            summary: None,
            message_id: None,
            requires_ack: false,
            pending_ack_at: None,
            acknowledged_at: None,
            acknowledges_message_id: None,
            parent_message_id: None,
            thread_mode: None,
            expires_at: None,
            task_id: None,
            placement: None,
            task_op: None,
            task_complete: None,
            extra: serde_json::Map::new(),
        },
    }
}

/// Measures the shared canonical write preparation through the same Tokio
/// admission lane, excluding only HTTP parsing, authentication, and response
/// encoding. The capacity harness creates this mode's roster before invoking
/// it, so every write follows the normal warmed-roster local-send path.
async fn run_direct_core_write(
    messages: NonZeroUsize,
    workers: NonZeroUsize,
    minimum_intervals: NonZeroUsize,
    target_duration_seconds: u64,
) -> Result<(), sc_error::Error> {
    let runtime = atm_daemon_bootstrap::assemble_default_runtime()?
        .for_daemon()
        .service_runtime;
    let home = atm_core::home::atm_home()?;
    run_timed_intervals(
        "canonical_core_write",
        messages,
        workers,
        minimum_intervals,
        target_duration_seconds,
        |offset| {
            run_direct_core_write_interval(runtime.clone(), home.clone(), messages, workers, offset)
        },
    )
    .await
}

async fn run_direct_core_write_interval(
    runtime: atm_core::LocalServiceRuntime,
    home: std::path::PathBuf,
    messages: NonZeroUsize,
    workers: NonZeroUsize,
    sequence_offset: usize,
) -> Result<(usize, f64), sc_error::Error> {
    let next = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();
    let mut tasks = JoinSet::new();
    for _ in 0..workers.get() {
        let runtime = runtime.clone();
        let home = home.clone();
        let next = Arc::clone(&next);
        tasks.spawn(async move {
            let mut accepted = 0_usize;
            loop {
                let sequence = next.fetch_add(1, Ordering::Relaxed);
                if sequence >= messages.get() {
                    return Ok::<usize, sc_error::Error>(accepted);
                }
                let request = direct_core_write_request(&home, sequence_offset + sequence)?;
                let source_preflight = preflight_write_source_request(&runtime, &request)?;
                let execution = prepare_write_with_preflight_async_runtime(
                    request,
                    &NullObservability,
                    &runtime,
                    source_preflight,
                )
                .await?;
                accepted += count_accepted(execution)?;
            }
        });
    }
    let mut accepted = 0_usize;
    while let Some(result) = tasks.join_next().await {
        accepted += result.map_err(|error| {
            atm_error::atm_daemon_unavailable_default(format!(
                "direct core-write benchmark task failed: {error}"
            ))
        })??;
    }
    Ok((accepted, started.elapsed().as_secs_f64()))
}

/// Counts a committed write as accepted only when its operation succeeded:
/// an operation failure commits a rejection audit and still returns `Ok`.
fn count_accepted<T>(
    execution: atm_storage::CommittedTaskWrite<T>,
) -> Result<usize, sc_error::Error> {
    execution.operation?;
    Ok(1)
}

fn direct_core_write_request(
    home: &std::path::Path,
    sequence: usize,
) -> Result<WriteRequest, sc_error::Error> {
    let team = env::var("ATM_CAPACITY_CORE_TEAM").unwrap_or_else(|_| CORE_WRITE_TEAM.to_owned());
    let sender =
        env::var("ATM_CAPACITY_CORE_AGENT").unwrap_or_else(|_| CORE_WRITE_SENDER.to_owned());
    let recipient =
        env::var("ATM_CAPACITY_CORE_RECIPIENT").unwrap_or_else(|_| CORE_WRITE_RECIPIENT.to_owned());
    let team = parse_capacity_team("ATM_CAPACITY_CORE_TEAM", &team)?;
    let sender = parse_capacity_agent("ATM_CAPACITY_CORE_AGENT", &sender)?;
    let recipient = parse_capacity_agent("ATM_CAPACITY_CORE_RECIPIENT", &recipient)?;
    WriteRequest::new(
        home.to_path_buf(),
        home.to_path_buf(),
        sender,
        &format!("{recipient}@{team}"),
        team,
        SendMessageSource::Inline(format!("capacity-core-{sequence}")),
        None,
        false,
        None,
        false,
    )
}

fn replacement_exit_code(error: &sc_error::Error) -> i32 {
    if atm_error::DAEMON_USAGE_EXIT_CODES
        .iter()
        .any(|code| error.is(*code))
        || error.is(atm_error::ATM_DAEMON_UNAVAILABLE)
    {
        64
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BenchmarkHookMode, BenchmarkInvocation, DirectStorageTarget, count_accepted,
        direct_core_write_request, direct_storage_message, parse_benchmark_invocation,
        parse_capacity_agent, parse_capacity_team, parse_nonzero_argument, run_timed_intervals,
    };

    use atm_core::types::{AgentName, TeamName};
    use atm_storage::CommittedTaskWrite;

    #[tokio::test]
    async fn timed_intervals_use_disjoint_offsets_and_propagate_failures() {
        let mut offsets = Vec::new();
        let error = run_timed_intervals(
            "test",
            5.try_into().unwrap(),
            1.try_into().unwrap(),
            3.try_into().unwrap(),
            0,
            |offset| {
                offsets.push(offset);
                std::future::ready(if offset == 10 {
                    Err(atm_error::atm_daemon_unavailable_default(
                        "controlled failure",
                    ))
                } else {
                    Ok((5, 1.0))
                })
            },
        )
        .await
        .expect_err("interval error is propagated");
        assert_eq!(offsets, [0, 5, 10]);
        assert!(error.message().contains("controlled failure"));
    }

    /// Positive: a committed successful operation counts as one accepted write.
    /// Negative: a committed-but-failed operation is an error, never accepted.
    #[test]
    fn a_failed_write_operation_is_not_counted_as_accepted() {
        let ok = CommittedTaskWrite {
            operation: Ok(()),
            task_events: Vec::new(),
        };
        assert_eq!(count_accepted(ok).expect("successful write"), 1);
        let failed = CommittedTaskWrite::<()> {
            operation: Err(atm_error::atm_daemon_unavailable_default("insert failed")),
            task_events: Vec::new(),
        };
        let error = count_accepted(failed).expect_err("a failed operation must not count");
        assert!(error.to_string().contains("insert failed"), "{error}");
    }

    #[test]
    fn direct_storage_messages_are_unique_and_target_the_capacity_recipient() {
        let target = DirectStorageTarget {
            team: TeamName::from_validated("capacity-team"),
            recipient: AgentName::from_validated("capacity-recipient"),
            sender: AgentName::from_validated("capacity-sender"),
        };
        let first = direct_storage_message(&target, "test-run", 1);
        let second = direct_storage_message(&target, "test-run", 2);
        assert_ne!(first.message_key, second.message_key);
        assert_eq!(first.team.as_str(), "capacity-team");
        assert_eq!(first.agent.as_str(), "capacity-recipient");
        assert_eq!(
            first
                .envelope
                .source_team
                .as_ref()
                .map(|team| team.as_str()),
            Some("capacity-team")
        );
    }

    #[test]
    fn direct_core_writes_use_the_canonical_capacity_address() {
        let home = std::env::temp_dir().join("atm-capacity");
        let request = direct_core_write_request(&home, 7).expect("core request");
        assert_eq!(request.caller_identity.as_str(), "capacity-core-agent");
        assert_eq!(request.caller_team.as_str(), "capacity-core-team");
        assert_eq!(
            request.to.expect("destination").to_string(),
            "capacity-core-recipient@capacity-core-team"
        );
        assert_eq!(request.home_dir, home);
    }

    #[test]
    fn capacity_environment_identifiers_reject_path_like_values() {
        let storage_team = parse_capacity_team("ATM_CAPACITY_STORAGE_TEAM", "../outside")
            .expect_err("storage team must preserve the TeamName path invariant");
        assert!(storage_team.message().contains("ATM_CAPACITY_STORAGE_TEAM"));
        assert!(storage_team.message().contains("valid team name"));

        let storage_recipient =
            parse_capacity_agent("ATM_CAPACITY_STORAGE_RECIPIENT", "bad recipient")
                .expect_err("storage recipient must preserve the AgentName path invariant");
        assert!(
            storage_recipient
                .message()
                .contains("ATM_CAPACITY_STORAGE_RECIPIENT")
        );

        let core_team = parse_capacity_team("ATM_CAPACITY_CORE_TEAM", "team/escape")
            .expect_err("core team must preserve the TeamName path invariant");
        assert!(core_team.message().contains("ATM_CAPACITY_CORE_TEAM"));

        let core_agent = parse_capacity_agent("ATM_CAPACITY_CORE_AGENT", "..")
            .expect_err("core agent must preserve the AgentName path invariant");
        assert!(core_agent.message().contains("ATM_CAPACITY_CORE_AGENT"));

        let core_recipient = parse_capacity_agent("ATM_CAPACITY_CORE_RECIPIENT", "bad/recipient")
            .expect_err("core recipient must preserve the AgentName path invariant");
        assert!(
            core_recipient
                .message()
                .contains("ATM_CAPACITY_CORE_RECIPIENT")
        );
    }

    #[test]
    fn parser_rejects_zero_direct_storage_arguments() {
        let error = parse_nonzero_argument(Some("0".to_owned()), "count")
            .expect_err("zero must be rejected");
        assert!(error.message().contains("positive integer"));
    }

    #[test]
    fn parser_accepts_the_two_explicit_benchmark_modes() {
        let daemon = parse_benchmark_invocation(["--hook-mode".to_owned(), "disabled".to_owned()])
            .expect("hook-mode invocation parses");
        assert!(matches!(
            daemon,
            BenchmarkInvocation::Daemon(BenchmarkHookMode::Disabled)
        ));

        let direct = parse_benchmark_invocation([
            "--direct-storage-admission".to_owned(),
            "10000".to_owned(),
            "--workers".to_owned(),
            "64".to_owned(),
        ])
        .expect("direct-storage invocation parses");
        assert!(matches!(
            direct,
            BenchmarkInvocation::DirectStorageAdmission {
                messages, workers, minimum_intervals, target_duration_seconds,
            }
                if messages.get() == 10_000
                    && workers.get() == 64
                    && minimum_intervals.get() == 1
                    && target_duration_seconds == 0
        ));

        let intervalled_storage = parse_benchmark_invocation([
            "--direct-storage-admission".to_owned(),
            "1000".to_owned(),
            "--workers".to_owned(),
            "64".to_owned(),
            "--intervals".to_owned(),
            "10".to_owned(),
            "--seconds".to_owned(),
            "20".to_owned(),
        ])
        .expect("intervalled storage invocation parses");
        assert!(matches!(
            intervalled_storage,
            BenchmarkInvocation::DirectStorageAdmission {
                minimum_intervals, target_duration_seconds, ..
            } if minimum_intervals.get() == 10 && target_duration_seconds == 20
        ));

        let core = parse_benchmark_invocation([
            "--direct-core-write".to_owned(),
            "10000".to_owned(),
            "--workers".to_owned(),
            "64".to_owned(),
        ])
        .expect("core invocation parses");
        assert!(matches!(
            core,
            BenchmarkInvocation::DirectCoreWrite {
                messages, workers, minimum_intervals, target_duration_seconds,
            }
                if messages.get() == 10_000
                    && workers.get() == 64
                    && minimum_intervals.get() == 1
                    && target_duration_seconds == 0
        ));

        let intervalled = parse_benchmark_invocation([
            "--direct-core-write".to_owned(),
            "1000".to_owned(),
            "--workers".to_owned(),
            "64".to_owned(),
            "--intervals".to_owned(),
            "10".to_owned(),
            "--seconds".to_owned(),
            "20".to_owned(),
        ])
        .expect("intervalled core invocation parses");
        assert!(matches!(
            intervalled,
            BenchmarkInvocation::DirectCoreWrite {
                minimum_intervals, target_duration_seconds, ..
            } if minimum_intervals.get() == 10 && target_duration_seconds == 20
        ));
    }

    #[test]
    fn parser_rejects_ambiguous_direct_storage_invocations() {
        for arguments in [
            vec!["--direct-storage-admission", "100"],
            vec!["--direct-storage-admission", "100", "--workers", "0"],
            vec![
                "--direct-storage-admission",
                "100",
                "--workers",
                "2",
                "--intervals",
                "0",
                "--seconds",
                "20",
            ],
            vec![
                "--direct-storage-admission",
                "100",
                "--workers",
                "2",
                "extra",
            ],
        ] {
            let error = parse_benchmark_invocation(arguments.into_iter().map(str::to_owned))
                .expect_err("ambiguous invocation must be rejected");
            assert!(
                error.message().contains("usage") || error.message().contains("positive integer")
            );
        }
    }
}
