---
name: agent-runner-contract
version: 0.18.2
description: Resolve one trusted harness agent and validate one fenced request and response.
---

# Agent runner contract

The planner resolves a harness agent once with
`scripts/anchor_runner_contract.py resolve --install-root <folder>` (the folder
plan-anchor was installed into: the repository or a parent folder). The resolver
reads `<folder>/.<harness>/skills/plan-anchoring/registry.yaml` and the agent
frontmatter as data, verifies confinement,
regular-file status, identity, version, harness-role model, and SHA-256, and
returns an immutable runtime descriptor. A failed supplied root or registry
fails closed; callers do not search for another installation.

Render `templates/agent-invocation.md.j2` with that descriptor and invoke the
named definition through the harness **Agent** tool. In Cursor, invoke the
registered subagent through the **Task** tool and do not pass a model argument;
the descriptor's `model` is `composer` for the gates and `grok[effort=high]`
for tuning. The invocation contains
exactly one fenced JSON request. The response must contain exactly one fenced
JSON result, and `validate-fence` must report `data.valid: true` (exit 0)
before any follow-on action; `data.valid: false` with `data.violation` is a
rejected response, and exit 2 means the check itself could not run.

Every result, including a tuning failure, carries top-level
`schema_version: "1.0.0"`. This versions the shared response envelope, independently
of the tuning request or tournament protocol version. The tuning result template
must satisfy both `anchor-tuning-result.schema.json` and
`agent-runner-result.schema.json` before runner validation.

Leaf review and tuning agents consume the already-resolved descriptor. They do
not search installation paths or repeat registry/frontmatter validation.
