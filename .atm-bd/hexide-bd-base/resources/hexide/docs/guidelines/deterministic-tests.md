# Deterministic tests: the flaky-test ban and how to meet it

Status: Approved 5 Dec 2026 by pyr and arch-ai under the owner's rule (approved when both approve). Drafted 30 Nov 2026 from the owner's direction and revised 1 Dec 2026 after two reviews. The tokio clock-freeze strategies (pause and resume within one test) were added 5 Dec 2026 as a proposal and are not yet approved. The seven Rust examples were compiled and their seven tests run together (Rust 2021, tokio 1.54.1, tokio-util 0.7.20); the two Python examples and their three tests were run with Python 3.14.

Hexide: hexagonal architecture (ports and adapters) with onion-style layering, plus four rules: flat layers, data over code, errors as values, one source of truth.

## The rule

A test's result depends only on the code under test and the inputs the test declares. A test that can pass and fail on the same commit is a defect in the test or in the design, and is fixed, never retried, skipped or given a longer timeout.

This follows from default 7: effects reach core code as injected values. A test supplies its own values for those effects, so nothing real is left to vary.

## What a test must not depend on

| Source of flakiness | Instead |
|---|---|
| Real time (`Instant::now`, the wall clock) | an injected clock the test controls; the only real-time bound in a test is the hang guard |
| Sleeping to "let something happen" | an event: a channel, a join, a condition the code signals |
| Polling a state change (spinning on `yield_now`, re-reading a counter) under a short timeout | the code signals the change and the test waits on the signal; where production has no signal, a test-only hook (below) |
| A wait with no deadline | every wait has the hang guard as its deadline: reaching it means the test hung, and the failure reports the state captured so far |
| The network, or a real external service | an injected sender, or a loopback server the test owns, bound to port 0; an adapter's own tests are the exception (below) |
| The ambient environment (variables, home directory, the user's keychain), in the process or in a child it starts | the environment is passed in as a value; the test builds it, and a child process gets only that environment |
| Fixed or shared paths | a unique temporary directory per test, removed at the end |
| Thread or task scheduling order | assert on results, not on interleavings; where order matters, the code enforces it and the test waits on the signal |
| Randomness | an injected source, seeded by the test |
| Other tests' leftovers (statics, global loggers, shared databases) | no shared mutable state between tests; a global that must exist is initialised once and never asserted on |

## The hang guard

Every wait in a test has a deadline, and the deadline only ends a hung test. It is not a measurement:

- It is far above any duration the test expects: one shared value, for example 1800 s.
- Reaching it is never a pass/fail decision on a slow host. A test that passes on a fast machine and fails on a loaded one because a bound was tight has a real-time dependency, and the fix is an event, not a larger bound.
- A failure at the guard reports the state captured so far (output read, signals seen), so a hang can be diagnosed without a rerun.
- In a core test under a paused or virtual clock, the guard is virtual too and costs nothing. A test that awaits real I/O (a subprocess, a pipe, a socket) runs on the real clock, and there the guard is real (see the next section).

The constant has one source of truth: `hexide-testing` (below). It is not redefined per repository, crate or test file.

```rust
// hexide-testing: the one definition.
use std::time::Duration;

/// Ends a hung test. Far above any expected duration; never a pass/fail decision on a slow host.
pub const HANG_GUARD: Duration = Duration::from_secs(1800);
```

## Pattern: time as an injected value (sync)

The code takes the clock and the wait as values. The test's clock moves only when the test's wait is called, so a retry loop with long holdoffs runs in microseconds and always the same way.

```rust
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Now = Arc<dyn Fn() -> Instant + Send + Sync>;
pub type Wait = Arc<dyn Fn(Duration) -> Result<(), Cancelled> + Send + Sync>;

pub struct Cancelled;

/// Code under test: never calls Instant::now or thread::sleep itself.
pub fn retry_after(now: &Now, wait: &Wait, delay: Duration) -> Result<Instant, Cancelled> {
    wait(delay)?;
    Ok(now())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock that advances only when `wait` is called.
    fn virtual_time() -> (Now, Wait) {
        let base = Instant::now(); // read once, as an origin; never compared with real time
        let elapsed = Arc::new(Mutex::new(Duration::ZERO));
        let read = elapsed.clone();
        let now: Now = Arc::new(move || base + *read.lock().unwrap());
        let wait: Wait = Arc::new(move |d| {
            *elapsed.lock().unwrap() += d;
            Ok(())
        });
        (now, wait)
    }

    #[test]
    fn waits_the_full_delay() {
        let (now, wait) = virtual_time();
        let start = now();
        let end = retry_after(&now, &wait, Duration::from_secs(3600)).ok().unwrap();
        assert_eq!(end - start, Duration::from_secs(3600));
    }
}
```

The clock and the wait are one injected value and both are virtual. An injected clock whose wait still blocks on a real timer leaks real time into every test that uses it: the test reads a virtual clock and then really waits.

## Pattern: cancellation as an event (sync)

A cancel is a signal the waiter is blocked on, not a flag polled between sleeps. The test cancels and then joins; it never sleeps to "give the thread time".

```rust
use std::sync::mpsc;
use std::time::Duration;

/// Returns true when cancelled, false when the timeout passed.
pub fn wait_or_cancel(cancel: &mpsc::Receiver<()>, timeout: Duration) -> bool {
    !matches!(cancel.recv_timeout(timeout), Err(mpsc::RecvTimeoutError::Timeout))
}

#[test]
fn cancel_ends_the_wait_at_once() {
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || wait_or_cancel(&rx, Duration::from_secs(3600)));
    tx.send(()).unwrap();
    assert!(worker.join().unwrap()); // the join is the wait; no sleep
}
```

## Pattern: time and cancellation in async code (tokio)

Use the runtime's own test clock; do not build another. With the clock paused, time advances only when the test advances it or when every task is idle, so timers fire in a fixed order.

A paused clock is for core tests only, where every effect is an injected value. A task waiting on real I/O (a subprocess, a pipe, a socket) counts as idle, so the runtime advances the paused clock straight to the next timer: `timeout(HANG_GUARD, real_io)` fails at once, not after 1800 s. A test that awaits real I/O runs on the real clock, and its hang guard is real.

Needs tokio's `test-util` feature as a dev-dependency, and `tokio-util` for the cancellation token.

```rust
use hexide_testing::HANG_GUARD;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Returns true when cancelled, false when the delay passed.
pub async fn hold_off(delay: Duration, cancel: &CancellationToken) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

#[tokio::test(start_paused = true)]
async fn holds_off_for_the_delay() {
    let cancel = CancellationToken::new();
    let started = tokio::time::Instant::now();
    assert!(!hold_off(Duration::from_secs(3600), &cancel).await);
    let elapsed = started.elapsed(); // virtual time
    assert!(elapsed >= Duration::from_secs(3600) && elapsed < Duration::from_secs(3601));
}

#[tokio::test(start_paused = true)]
async fn cancel_ends_the_hold_off() {
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { hold_off(Duration::from_secs(3600), &cancel).await }
    });
    cancel.cancel();
    // The one hang guard. Under start_paused it is virtual and costs nothing; under a real
    // clock it is real. Never a short bound of its own.
    let cancelled = tokio::time::timeout(HANG_GUARD, task).await;
    assert!(matches!(cancelled, Ok(Ok(true)))); // the timeout is a deadline, not a delay
}
```

### Reaching a deadline exactly

tokio's timers have millisecond resolution and round a deadline up to the next tick. Advancing a paused clock by exactly the time to a deadline can leave its timer not yet fired. A test that needs the deadline to have passed advances past it (for example to the next whole second), and asserts on the outcome, not on the timer's exact instant.

### One clock everywhere

The paused clock moves only tokio's time: `tokio::time::Instant` and tokio's timers. `std::time::Instant` and the wall clock keep real time. Code tested under a paused clock reads one clock everywhere. A deadline stored as a `std::time::Instant` and compared against `tokio::time::Instant::now().into_std()` mixes the two: one side moves with the paused clock and the other with real time, and the test's result depends on how fast the host is. Store and compare `tokio::time::Instant` throughout, or inject the clock.

### Freezing tokio's clock: which strategy when

tokio's paused clock moves only when a test advances it or when the runtime has nothing to run; then it jumps to the next timer. A future pending on the reactor (a socket, a pipe, a child process) or on another thread counts as nothing to run, so under a paused clock a timer armed beside it fires at once. Each strategy below avoids that in its own case:

| Strategy | Use when | Rule |
|---|---|---|
| `#[tokio::test(start_paused = true)]` | a core test: effects are injected; timers, channels and synchronous I/O (`std::fs`, a temporary directory, a `std::net` connect) only | no future may pend on real I/O or on a thread of its own while a timer is armed; synchronous I/O and `spawn_blocking` are allowed |
| Real clock (plain `#[tokio::test]`) | an adapter test: it awaits real I/O | the only timer is `HANG_GUARD`; no pause |
| Paused window inside a real-clock test (`tokio::time::pause()`) | an adapter test that, after its real handshake, steps through a long timer (an idle timeout, a retry holdoff, a shutdown deadline) | inside the window nothing the result depends on completes through real I/O; `resume()` comes before the test awaits real I/O again; a test may end paused; a comment names the window and what real I/O, if any, is deliberately left pending |
| Injected clock (`Now`, `Wait`) | sync code, or code that must not depend on the tokio runtime | as in "time as an injected value" above |

Prefer splitting a test over a paused window: a core test of the timer logic under `start_paused`, and an adapter test of the real handshake on the real clock. Use a window only when the timer cannot be reached without the real handshake first.

Facts every strategy relies on (tokio 1.54.1):

- `pause()` needs the current-thread runtime (the `#[tokio::test]` default) and panics on a multi-thread runtime; `start_paused` with `flavor = "multi_thread"` does not compile.
- `spawn_blocking` holds the paused clock still while its task runs: tokio does not auto-advance until it finishes. Work on a thread of the code's own (`std::thread::spawn`, a writer or reader pool) does not hold it: its timers fire at once. Which of the two the code uses decides which strategy applies.
- `HANG_GUARD` under a paused clock is virtual: free while the test waits on timers, and it never fires while a `spawn_blocking` task is stuck. It guards nothing in that case; bound the blocking work itself.
- `advance(d)` fires due timers but does not run the tasks they wake. A positive step waits on the event (a join, a channel) under `HANG_GUARD`; awaiting the join alone auto-advances to the timer, which tokio recommends over `advance`.
- A negative step ("nothing has happened yet") is asserted only after the code under test has signalled that it is waiting (a test hook, as below), then `advance` short of the deadline and check the signal has not arrived. A check after `yield_now` alone can pass when the code is wrong, because the woken task may not have run.
- A deadline kept as `std::time::Instant` is safe under a paused clock only when the code converts it once to a `Duration` (its remaining time) and hands that to a tokio timer. Code that reads the std deadline again after a virtual wait, or a test that asserts elapsed std time, mixes the two clocks.

A paused window in an adapter test. It is deterministic because the window starts only after the real handshake has completed, no task awaits the child inside it, and the only timer in it is virtual:

```rust
use std::process::Stdio;
use std::time::Duration;
use hexide_testing::HANG_GUARD;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

#[tokio::test] // real clock: the handshake is real I/O
async fn idles_out_after_the_handshake() {
    let mut child = Command::new("sh")
        .args(["-c", "echo ready; cat"])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = tokio::time::timeout(HANG_GUARD, lines.next_line()).await;
    assert_eq!(ready.unwrap().unwrap().as_deref(), Some("ready"));

    // Paused window: the handshake is done and no task awaits the child; only the idle timer runs.
    tokio::time::pause();
    let idle = tokio::spawn(tokio::time::sleep(Duration::from_secs(300)));
    let started = tokio::time::Instant::now();
    tokio::time::timeout(HANG_GUARD, idle).await.unwrap().unwrap(); // the join is the wait
    assert!(started.elapsed() >= Duration::from_secs(300)); // virtual time
    tokio::time::resume(); // before any real I/O

    drop(child.stdin.take()); // end of file stops the child
    let status = tokio::time::timeout(HANG_GUARD, child.wait()).await;
    assert!(status.unwrap().unwrap().success());
}
```

## Pattern: a test-only signal where production has none

A test that must see a state change waits on a signal the code sends, never on a loop that yields or re-reads a counter until a short timeout. Where production code has no such signal and needs none, a minimal hook under `#[cfg(test)]` sends it. The hook is compiled out of release builds, carries no logic and is recorded with its reason.

`#[cfg(test)]` is set only when a crate builds its own unit tests. An integration test in `tests/` links the library built without it, so the hook does not exist there. For an integration test, put the hook behind a non-default cargo feature named `test-hooks` (one name in every crate) that only the crate's own dev-dependency on itself turns on, or wait on a public signal. Cargo's version 2 resolver does not carry a dev-dependency's features into normal builds, so the hook is still left out of release builds.

A cfg'd parameter, as in the example, changes the function's signature between builds. A cfg'd field on a struct the code already takes is usually less invasive.

Under default 17 the hook is not an abstraction: it is not a trait or a wrapper, it has no second implementation, and it needs no test of its own. It is the code under test reporting an event.

```rust
use std::sync::mpsc;
use std::thread;

#[cfg(test)]
use crate::test_support::HANG_GUARD;

/// Starts a worker that sums the jobs it receives. Production has no per-job signal.
pub fn spawn_worker(
    jobs: mpsc::Receiver<u32>,
    #[cfg(test)] processed: mpsc::Sender<u32>, // test-only hook; compiled out of release
) -> thread::JoinHandle<u64> {
    thread::spawn(move || {
        let mut total = 0u64;
        for job in jobs {
            total += u64::from(job);
            #[cfg(test)]
            let _ = processed.send(job);
        }
        total
    })
}

#[test]
fn each_job_is_processed() {
    let (jobs, rx) = mpsc::channel();
    let (tx, processed) = mpsc::channel();
    let worker = spawn_worker(rx, tx);
    jobs.send(7).unwrap();
    assert_eq!(processed.recv_timeout(HANG_GUARD), Ok(7)); // wait on the signal; never spin
    drop(jobs);
    assert_eq!(worker.join().unwrap(), 7);
}
```

## Pattern: the environment and the filesystem as values

```rust
use std::collections::BTreeMap;

/// Code under test takes the environment; it never calls std::env::var.
pub fn api_key(environment: &BTreeMap<String, String>, name: &str) -> Option<String> {
    environment.get(name).filter(|v| !v.is_empty()).cloned()
}

#[test]
fn an_empty_value_is_absent() {
    let environment = BTreeMap::from([("KEY".to_string(), String::new())]);
    assert_eq!(api_key(&environment, "KEY"), None);
}
```

A child process inherits the parent's environment unless it is told not to, so the same rule covers the children code starts: clear the inherited environment and pass the declared one explicitly. Otherwise a change on the host, such as a different default toolchain after an update, leaks into the child and into the result.

```rust
use std::collections::BTreeMap;
use std::process::Command;

/// Builds a child's command with exactly the environment passed in; nothing is inherited.
pub fn child(program: &str, environment: &BTreeMap<String, String>) -> Command {
    let mut command = Command::new(program);
    command.env_clear().envs(environment);
    command
}

#[test]
fn the_child_sees_only_the_declared_environment() {
    use std::ffi::OsStr;
    let environment = BTreeMap::from([("PATH".to_string(), "/usr/bin".to_string())]);
    let command = child("tool", &environment);
    let envs: Vec<_> = command.get_envs().collect();
    assert_eq!(envs, [(OsStr::new("PATH"), Some(OsStr::new("/usr/bin")))]);
}
```

For files, each test creates its own temporary directory and passes the path in. A test never writes to a fixed path, the home directory or the repository.

## Adapter tests: the real technology, synchronised on its handshake

Core tests never start a real process, server or service: they inject a double. A driven adapter's own tests are the opposite case. They exist to show the adapter works with the real technology, so they use it: a real subprocess, a real interpreter, a real signal and shutdown, in an isolated CI job where the technology needs one.

They stay deterministic the same way:

- The test synchronises on a handshake the real technology emits: a ready line on stdout, end of file on a pipe, a ready file in the test's temporary directory. It never sleeps to give the process time to start, and never polls for readiness.
- The only timer is the hang guard. A fixed short timeout over a real process is a real-time dependency.
- They run on the real clock, never under a paused one: a paused clock advances past a task waiting on real I/O, and the guard fires at once.
- The child's environment and paths are built by the test, as above.

The second Python example below shows the pattern; it applies the same way in Rust.

## Patterns in Python

The same rules apply to Python code and to the Python binding. The usual offenders are a `time.sleep` loop waiting for readiness and a fixed `timeout=` on a subprocess.

Time as an injected value, and an event in place of a sleep:

```python
import threading

HANG_GUARD = 1800.0  # seconds; in the repository's test-support module, defined once


def retry_after(now, wait, delay):
    """Code under test: never calls time.monotonic or time.sleep itself."""
    wait(delay)
    return now()


class VirtualTime:
    """A clock that advances only when wait is called."""

    def __init__(self):
        self.elapsed = 0.0

    def now(self):
        return self.elapsed

    def wait(self, delay):
        self.elapsed += delay


def test_waits_the_full_delay():
    clock = VirtualTime()
    assert retry_after(clock.now, clock.wait, 3600.0) == 3600.0


def test_worker_signals_when_ready():
    ready = threading.Event()
    worker = threading.Thread(target=ready.set)  # the code under test sets the event
    worker.start()
    assert ready.wait(HANG_GUARD), (
        f"hang guard: not ready after {HANG_GUARD} s"
    )  # no sleep loop
    worker.join(HANG_GUARD)
    assert not worker.is_alive(), (
        f"hang guard: worker still running after {HANG_GUARD} s"
    )
```

A real subprocess, synchronised on its ready line and on end of file. A reader thread and a queue carry the lines, which works on every platform; `select.select` on a pipe works only on POSIX.

```python
import os
import queue
import subprocess
import sys
import threading

HANG_GUARD = 1800.0  # seconds; in the repository's test-support module, defined once

CHILD = (
    "import sys; print('ready', flush=True); sys.stdin.read(); print('bye', flush=True)"
)


def child_environment():
    """The test declares the child's environment. Windows needs SYSTEMROOT to start an interpreter."""
    return {"SYSTEMROOT": os.environ["SYSTEMROOT"]} if os.name == "nt" else {}


def lines_of(stream):
    """Feeds each line of the stream to a queue from a reader thread; None marks end of file."""
    lines = queue.Queue()

    def pump():
        for line in stream:
            lines.put(line)
        lines.put(None)

    threading.Thread(target=pump, daemon=True).start()
    return lines


def next_line(lines, captured):
    """The hang guard is the only timer, and a hang reports what was captured."""
    try:
        line = lines.get(timeout=HANG_GUARD)
    except queue.Empty:
        raise AssertionError(
            f"hang guard: no line after {HANG_GUARD} s; captured {captured!r}"
        )
    captured.append(line)
    return line


def test_child_handshakes_then_stops_on_end_of_file():
    child = subprocess.Popen(
        [sys.executable, "-c", CHILD],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        env=child_environment(),  # nothing is inherited
    )
    lines, captured = lines_of(child.stdout), []
    assert next_line(lines, captured) == "ready\n"  # the handshake, not a sleep
    child.stdin.close()  # closing stdin is the stop signal
    assert next_line(lines, captured) == "bye\n"
    assert next_line(lines, captured) is None  # end of file
    try:
        assert child.wait(timeout=HANG_GUARD) == 0
    except subprocess.TimeoutExpired:
        child.kill()
        raise AssertionError(f"hang guard: child still running; captured {captured!r}")
```

## What reviewers flag

- A call to the real clock, a sleep, the environment or the network inside a test or inside core code.
- A wait, join or receive with no deadline.
- A short real-time bound over a subprocess or other real work (a fixed `timeout=30`, a 30 s wait constant): the only real-time bound is the hang guard.
- A loop that yields, sleeps or re-reads state until a short timeout, in place of a signal.
- A deadline in one clock compared with a reading of another.
- A paused clock (`start_paused`, or a `pause()` window) in a test while it awaits real I/O.
- A child process started with the inherited environment.
- A retry, rerun or quarantine of a failing test; a raised timeout given as a fix.
- Setting or faking a marker that only the test runner or CI sets, to force a gated test to run outside the job it is gated to.
- An assertion on elapsed real time.

## Shared test tools: `hexide-testing`

Projects share the crate `hexide-testing`, used only as a dev-dependency. It holds test tools for patterns Hexide documents, and nothing else: `HANG_GUARD`, the virtual clock (`Now`, `Wait`, `virtual_time`), guarded waits that report captured state (`recv_guarded`, and `await_guarded` behind its `tokio` feature) and the declared-environment child command (`child`). A helper joins it once the same helper exists in two places (default 17). For async code the runtime's own test clock stays the clock; the crate does not build another.

`HANG_GUARD` comes from `hexide-testing`; a repository does not redefine it. Tools specific to one project's technology (a fixture for its daemon, a benchmark harness) live in that project's own testing crate, built on `hexide-testing`.

## Naming

One name per thing, the same in every repository, so a gate hit, an exception and a report line can be matched by name alone:

| Thing | Name |
|---|---|
| The hang guard | `HANG_GUARD`, from `hexide-testing` |
| The cargo feature that exposes test-only hooks to integration tests | `test-hooks`, in every crate |
| A project's own test tools for its consumers | the crate `<project>-testing`, built on `hexide-testing`; never a feature of the product crate |
| A preflight gate | `DT-1` to `DT-7` (below); the id never changes and is never reused |
| An exception to a gate | an entry in `.sc/hexide/exception.yaml` with `rule: deterministic-tests DT-<n>` |

## Preflight gates

A repository runs these gates before review, over test code and core code. Each is a search; any hit fails its gate unless an exception covers it. An exception is an entry in `.sc/hexide/exception.yaml` (the repository's one list of Hexide exceptions) whose `applies_to` is the file and whose `rule` is `deterministic-tests DT-<n>`, with its `statement`, `reason` and `source`. An inline comment is not an exception. The only exception the guideline expects is an adapter test's real handshake.

| Gate | Fails on |
|---|---|
| DT-1 | `thread::sleep` or `time.sleep` in a test; `time::sleep` in a test that is not under a paused clock |
| DT-2 | a duration literal used as a real-time bound in a test (the deadline of a `timeout`, `recv_timeout`, `join` or wait, a `sleep`, a `Popen.wait`/`timeout=` argument), other than `HANG_GUARD`; a duration passed as data under a virtual clock is not a bound |
| DT-3 | `recv()`, `join()` or a `timeout` over a completion whose deadline is not `HANG_GUARD` |
| DT-4 | `start_paused` in a test that starts a process, opens a socket or reads a pipe |
| DT-5 | `Instant::now` or `SystemTime::now` in core code, outside the injected clock's real implementation |
| DT-6 | a child `Command` without `env_clear` |
| DT-7 | a test-hook feature named other than `test-hooks`, or a `HANG_GUARD` defined outside `hexide-testing` |
| DT-8 | real I/O awaited after `tokio::time::pause()` with no `resume()` before it; `pause()` on a multi-thread runtime |

A gate that a plain text search cannot decide (DT-2, DT-3 and DT-4 need to know how a value is used or what a test awaits or starts) is run as a syntax-aware search, never left to a reviewer's reading.

## Reporting

The gate report has the shape of sc-lint's integration evidence (`.github/scripts/integration_evidence.py`, templates in `release/integration-evidence/`), the shape every evidence report converges on. How a repository runs its tests does not change; only the report its runner's output is turned into.

- **One folder per report:** `site/reports/<family>/<YYYYMMDDTHHMMSSZ>-v<version>-<sha8>/`, here `<family>` = `deterministic-tests`, committed and pushed with the code as the permanent record.
- **Source:** `results.json` with the full `commit`, `version`, `status` (PASS or FAIL), `counts` and one entry per check; here a check is a gate `DT-<n>` with each hit as `path:line` and the exception id that excuses it. The runner's raw output is kept beside it.
- **Rendered:** `sc-compose render --strict` renders `report.html` and one panel per run (a host, platform or configuration) from `results.json`; several runs of the same commit land in the same report. The family's `index.html` and `index.json` are regenerated from `*/results.json`, never edited by hand.
- A FAIL is reported the same way as a PASS. A run that cannot complete records which check did not run and why, and is never a PASS.

## Release gating

The release preflight enforces the gate as sc-lint does (`integration_evidence_gate.py`), run through sc-publish's consumer extension (a `preflight_checks` entry) rather than a hand edit of the release workflow. It reads the newest report from git at the release commit and checks status, counts and required files. Two changes to sc-lint's check:

- **Fresh, not identical:** the report's commit must be an ancestor of the release commit with nothing that can change the result changed since (`git diff --quiet <commit> HEAD -- <source and test paths>`). sc-lint requires the same commit, so a publish-only fix (release config, workflows, docs) forces a full rerun; here it reuses the evidence.
- **Says what to run:** a failing check states why (no report, FAIL, or which path changed since which commit) and names the command that produces the report.
