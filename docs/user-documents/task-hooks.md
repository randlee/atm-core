---
title: Task Hooks
audience: end-user
reviewed_for_release: 1.6.6
---

# Task Hooks

## Overview

A task hook is an optional filter in front of the `atm task` commands
`assign`, `start`, `close`, `move`, `list`, and `events`. Task history is not
hooked. When a task command arrives, the daemon runs the registered Python
module, and the module decides what happens. It can let the command run
(`pass-through`), decline so the next hook decides (`not-applicable`), block the
command (`refused`), or run its own list of ATM actions in place of the command
(`handled`). A refusal happens before the command writes anything.

The daemon runs hooks, never the CLI. Without an active registration for the
caller's team, the command runs normally and no hook process starts. Only
local requests run hooks; requests arriving from a peer host skip the hook
chain.

The same module can also serve [cron schedules](./cron.md) and
[`atm doctor`](#doctor).

## Configuring task hooks

Task hooks are registered in the daemon's store with `atm hook`, not in
`.atm.toml`. Registrations persist across daemon restarts.

### Registering and disabling

Any roster member may register or disable hooks for the caller's team:

```sh
atm hook register task.close --module ./task_hook.py --phase bj --custom '{"goal":"ship"}'
atm hook register task.assign --module ./task_hook.py --phase bj --cwd .
atm hook list --phase bj --json
atm hook disable --phase bj task.close
atm hook disable --phase bj
```

| Flag | Meaning |
| --- | --- |
| `--module <path>` | Python module to run. Must exist; stored canonicalized. |
| `--phase <name>` | Phase this registration belongs to. Required. |
| `--cwd <dir>` | Working directory for the module process. Defaults to the module's parent. It is not a filter. |
| `--custom <json>` | JSON object passed to the module unchanged. Defaults to `{}`; at most 65,536 bytes serialized. |

`atm hook disable --phase <phase> [HOOK]` disables one hook or every hook in
the phase. Disabled rows stay visible in `atm hook list`. Register only task
hook names here, not `cron.tick` or `cron.stop`.

### The module

Declare exactly one column-zero `TIMEOUT_MS = <digits>` or
`TIMEOUT_MS: int = <digits>` line. Spaces and a trailing `#` comment are
allowed; indentation, zero, a missing constant, or duplicate matching lines
are invalid. Task hooks are capped at 2,500 ms. Optional `CRON_TIMEOUT_MS`
uses the same grammar, defaults to `TIMEOUT_MS`, and is capped at 30,000 ms.
The CLI reads the file as text; the daemon enforces the caps. ATM does not
import the module in-process or store a module hash.

A module returns actions rather than calling `atm` for its own hooked
command. A nested `atm` process is still bounded by the hook timeout.
On stdout emit only the one reply; use stderr for diagnostics.

## Scope and precedence

- **Team scope.** A registration belongs to one team: the caller's team at
  registration time. A task command runs only the hooks registered for the
  caller's team. Hooks registered by another team never run.
- **No repo or directory scope.** ATM does not compare the caller's working
  directory or repository with the registration. A hook registered from one
  repository runs for task commands from any repository that resolve to the
  same team, and it runs in its registered cwd. Five of the six request bodies
  carry the caller's `current_dir` and `home_dir`: `assign`, `start` and
  `close` (a `WriteRequest`) and `list` and `events` (a `ListQuery`). `move`
  (a `TaskMoveRequest`) carries neither. ATM never filters hooks on these
  fields. A module that must apply to only some work has to decide from `custom`
  or the request fields and return `not-applicable` otherwise.
- **One row per team, phase, and hook.** Registering an existing team, phase,
  and hook replaces its module, cwd, timeout, and custom object. An active row
  keeps its chain position; a disabled row becomes active again at the end of
  the chain.
- **Phases do not narrow.** Different phases may register the same hook, and
  every active registration for that hook takes part in the chain, whatever
  the caller is working on.
- **Chain order.** Active registrations run oldest first (by registration
  time, then phase) until one returns `handled`, `pass-through`, or
  `refused`. If every module returns `not-applicable`, the original command
  runs. The whole chain shares the request's deadline, so each module should
  quickly decline tasks it does not own.
- **Actions do not re-enter.** Actions returned by a `handled` reply run below
  the hook filter and never invoke task hooks.

## Usage

### The request

The daemon invokes `python3 <module> <hook-name>` with one JSON object on stdin:

```json
{
  "schema_version": "1.1.0",
  "hook": "task.close",
  "team": "atm-dev",
  "phase": "bj",
  "caller": {"identity": "trinity", "team": "atm-dev", "host": "mbp"},
  "request": {"task_id": "t-42", "outcome": "completed"},
  "custom": {"goal": "ship the release"}
}
```

`request` carries the command's bare HTTP body, not a tagged envelope; its
fields vary by command and may gain additive fields. `custom` is the JSON
object supplied at registration, unchanged. One module can serve many teams,
phases, agents, and goals: for example, a `jev_goal.py` module receives a
different `custom.goal` for each schedule, reads the repository from its
registered cwd, and identifies the cron caller from `request.created_by`.
ATM does not interpret the custom keys. The default object is `{}`; its
serialized size must not exceed 65,536 bytes.

### The reply

Print exactly one of these JSON objects:

```json
{"result": "pass-through"}
```

```json
{"result": "not-applicable"}
```

```json
{"result": "refused", "message": "the task is not ready"}
```

```json
{
  "result": "handled",
  "atm-action": [
    {
      "command": "task.start",
      "as": "trinity",
      "request": {"caller_team": "atm-dev", "caller_identity": "trinity", "task_id": "t-42"}
    }
  ]
}
```

`pass-through` runs the original command and stops the chain.
`not-applicable` tries the next registered phase; if all decline, the
original command runs. `refused` returns its message verbatim.
`handled` runs the actions instead of the original command. The older
`success` key is not a task-hook reply and produces `ATM_HOOK_MALFORMED`.

Actions may name any routed command except the hook and cron registry
commands. Their bodies are the corresponding bare HTTP request bodies.
Optional `as` selects another roster member of the same team; without it
the original caller is used. Empty action lists, a different team, or an
unknown `as` member are rejected before any action runs. Actions run in
order, without rollback: failure names how many actions already committed.
Returned actions run below the hook filter and never invoke task hooks.

The caller receives the last action response matching the original command,
or `hook ran N actions` when no action has that command. A handled dry run
validates every action but dispatches none.

A `cron.trigger` action is allowed only in a `task.close` reply, after a
matching `task.close` action in that reply. If the close fails, the remaining
actions, including the trigger, do not run.

### Hook mutation JSON contract (`--json`)

`atm hook register` and `atm hook disable` accept `--json` and print a
machine-readable result. The registration object has exactly eleven fields
and no synthetic id. `--json` on these two commands ships after 1.6.6; the
1.6.6 binary rejects it. `atm hook list --json` is available in 1.6.6 and
prints a bare array of the same registration objects.

<!-- fixture: hook.register-command -->
```bash
atm hook register task.close --module ./hooks.py --phase bk --json
```

<!-- fixture: hook.register-json -->
```json
{
  "action": "hook.register",
  "registration": {
    "team": "atm-dev",
    "phase": "bk",
    "hook": "task.close",
    "module_path": "/repo/hooks.py",
    "cwd": "/repo",
    "timeout_ms": 2500,
    "custom": {},
    "active": true,
    "registered_by": "trinity",
    "registered_at": "2026-10-23T00:00:00Z",
    "disabled_at": null
  }
}
```

Disable one hook, every hook in a phase, or a phase with no matches. The
disabled array contains the rows changed by the operation, and count always
equals its length. A no-match operation succeeds with an empty array and a
zero count.

<!-- fixture: hook.disable-one-command -->
```bash
atm hook disable --phase bk task.close --json
```

<!-- fixture: hook.disable-one -->
```json
{
  "action": "hook.disable",
  "disabled": [
    {
      "team": "atm-dev",
      "phase": "bk",
      "hook": "task.close",
      "module_path": "/repo/hooks.py",
      "cwd": "/repo",
      "timeout_ms": 2500,
      "custom": {},
      "active": false,
      "registered_by": "trinity",
      "registered_at": "2026-10-23T00:00:00Z",
      "disabled_at": "2026-10-23T01:00:00Z"
    }
  ],
  "count": 1
}
```

<!-- fixture: hook.disable-phase-command -->
```bash
atm hook disable --phase bk --json
```

<!-- fixture: hook.disable-phase -->
```json
{
  "action": "hook.disable",
  "disabled": [
    {
      "team": "atm-dev",
      "phase": "bk",
      "hook": "task.close",
      "module_path": "/repo/hooks.py",
      "cwd": "/repo",
      "timeout_ms": 2500,
      "custom": {},
      "active": false,
      "registered_by": "trinity",
      "registered_at": "2026-10-23T00:00:00Z",
      "disabled_at": "2026-10-23T01:00:00Z"
    },
    {
      "team": "atm-dev",
      "phase": "bj",
      "hook": "task.start",
      "module_path": "/repo/hooks.py",
      "cwd": "/repo",
      "timeout_ms": 2500,
      "custom": {},
      "active": false,
      "registered_by": "trinity",
      "registered_at": "2026-10-23T00:00:00Z",
      "disabled_at": "2026-10-23T01:00:00Z"
    }
  ],
  "count": 2
}
```

<!-- fixture: hook.disable-no-match-command -->
```bash
atm hook disable --phase missing --json
```

<!-- fixture: hook.disable-no-match -->
```json
{
  "action": "hook.disable",
  "disabled": [],
  "count": 0
}
```

### Errors you will see

| Code | CLI exit | Meaning |
| --- | --- | --- |
| `ATM_HOOK_MODULE_INVALID` | 3 | Invalid module, cwd, timeout, custom object, or registration |
| `ATM_CRON_EXPR_INVALID` | 3 | Invalid expression or stop time |
| `ATM_HOOK_REFUSED` | 3 | The hook's refusal message |
| `ATM_HOOK_EXIT` | 1 | Child spawn, Python exception, nonzero exit, or runner panic |
| `ATM_HOOK_TIMEOUT` | 1 | The module or remaining request budget expired |
| `ATM_HOOK_MALFORMED` | 1 | Invalid reply or action |

Malformed replies and runtime failures fail the command closed; they do not
fall back to its normal behavior. Check the named module and stderr tail,
correct the issue, and retry.

## Doctor

`atm doctor` calls each distinct module/cwd/team/phase combination among
the caller team's active hooks and schedules once. Its request is:

```json
{"schema_version":"1.1.0","hook":"doctor","team":"atm-dev","phase":"bj","custom":{"goal":"ship"}}
```

The example module returns one warning in the standard finding shape:

```json
{"success":true,"message":"ok","findings":[{"severity":"warning","code":"EXAMPLE_REVIEW","message":"Review the configured goal before release"}]}
```

`success` and `message` are required; findings are optional. Each finding
has severity `info`, `warning`, or `error`, a code, a message, and an
optional remediation. Entries appear under `Hooks:` with module and phase,
or `Hooks: none`; JSON always includes `hooks`, even when empty. Module
errors are reported in this section but never change doctor's overall summary.

Doctor reports the hooks of one team: the roster team the report is about,
otherwise `--team`, otherwise the caller's `ATM_TEAM`. A doctor call that
names no team reports the hooks of every team.

## Platforms

On Unix the runner uses `python3` and a cleared environment containing only
`ATM_TEAM`, `ATM_PHASE`, `PATH`, and `HOME`, in the registered cwd.
On Windows it resolves `python` using `PATHEXT` and additionally needs
`SystemRoot` and `USERPROFILE`; `HOME` is optional. A Unix timeout kills
the process group; a Windows timeout kills only the child. Treat stdin JSON,
not other environment variables, as the module contract.

## Examples

This 40-line example handles only `task.close` and `task.assign`; other
task commands return `not-applicable`. Save it as `task_hook.py`:

```python
import json
import sys

TIMEOUT_MS = 2500
CRON_TIMEOUT_MS = 30000

def hook(request):
    name = request["hook"]
    if name == "task.close":
        if request["custom"].get("block_close"):
            return {"result": "refused", "message": "close is blocked"}
        return {"result": "pass-through"}
    if name == "task.assign":
        return {"result": "pass-through"}
    return {"result": "not-applicable"}

def cron(args):
    return {"result": "not-applicable"}

def stop(args):
    return {"stop": False}

def doctor(request):
    return {"success": True, "message": "ok", "findings": [
        {"severity": "warning", "code": "EXAMPLE_REVIEW",
         "message": "Review the configured goal before release"}
    ]}

if __name__ == "__main__":
    request = json.load(sys.stdin)
    name = sys.argv[1]
    if name == "cron.tick":
        reply = cron(request["request"]["args"])
    elif name == "cron.stop":
        reply = stop(request["request"]["args"])
    elif name == "doctor":
        reply = doctor(request)
    else:
        reply = hook(request)
    print(json.dumps(reply))
```

A module returns actions rather than calling `atm` for its own hooked
command. A nested `atm` process is still bounded by the hook timeout.
On stdout emit only the one reply; use stderr for diagnostics.

Register it for the closes and assignments of phase `bj`:

```sh
atm hook register task.close --module ./task_hook.py --phase bj --custom '{"block_close":false}'
atm hook register task.assign --module ./task_hook.py --phase bj
atm hook list --phase bj
```

## Related topics

- [Cron Schedules](./cron.md): the `cron.tick` and `cron.stop` module contract
- [Tasks](./tasks.md): the task commands that hooks filter
- [Troubleshooting](./troubleshooting.md)

Return to the [ATM User Guide](./README.md).
