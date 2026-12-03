---
title: Nudge Templates
audience: end-user
reviewed_for_release: 1.6.2
---

# Nudge Templates

ATM supports built-in nudge behavior and bounded operator override surfaces.

Repeated open-task reminders can produce daemon escalation notifications. The
unique roster lead is notified once when the reminder count reaches 10; later
reminders do not repeat that escalation. A blocked or offline member is
escalated once for a new observed episode, then held until a new episode.
These daemon messages are system-generated and are not controlled by the
eleven built-in template kinds.

## Purpose

Nudges provide small operator-facing notifications when ATM workflows require
attention.

## Scope

This document covers supported template usage and override behavior. It does
not authorize direct database edits or unsupported template engines.

## Eleven Built-In Template Kinds

ATM ships exactly eleven built-in mailbox and task template kinds:

- `delivery`
- `delivery_ack`
- `queue`
- `queue_ack`
- `acknowledge`
- `task_queued`
- `task_ready`
- `task_reminder`
- `task_started`
- `task_complete`
- `task_closed`

Cron lifecycle notices use the separate twelfth stored override kind, `cron`. It is not part of the eleven mailbox/task kinds and it never creates unread mail or a task.

`NudgeKind` selects the delivery (`delivery`, `delivery_ack`) or queue
(`queue`, `queue_ack`) family. Task transitions select one of the six task
kinds; their durable state and event audit are defined in ADR-062. The
`acknowledge` form is an intentionally compact acknowledgement nudge.

`task_queued` is informational. `task_ready` and `task_reminder` tell an
assignee to read and act on the task; `task_started`, `task_complete`, and
`task_closed` record the transition for the receiving mailbox. Use [Tasks](./tasks.md)
for the CLI lifecycle and outcomes.

## Supported Placeholders

Built-in template rendering supports exactly these placeholders:

- `{{from}}`
- `{{team}}`
- `{{message_id}}`
- `{{description}}`
- `{{task_id}}`
- `{{position}}`
- `{{attempt}}`
- `{{assignee}}`
- `{{outcome}}`
- `{{by}}`

There is no Jinja evaluation, no conditionals, and no template-side branching.
ATM performs direct placeholder substitution only. Task-specific values are
populated by the corresponding queued, reminder, started, complete, or closed
transition; a value not applicable to that transition is empty.

## Precedence

Built-in nudge selection uses this order:

1. team-scoped built-in template override for the selected kind
2. product default template body for that kind

`[[atm.post_send_hooks]]` is retired (a config error from #2591 on); see
[Hooks](./hooks.md#deprecated-post-send-hooks).

## Override Lifecycle

Override lifecycle is explicit:

- no stored row means product default
- override row means use the stored non-empty template body
- disabled row means emit no built-in nudge for that template kind
- clear/reset deletes the row and restores the product default

Empty-string template bodies are invalid. Use the explicit team-admin commands
instead:

```bash
atm teams set-nudge-template --team atm-dev --kind delivery_ack --template-body '<atm from="{{from}}" message-id="{{message_id}}"><action>atm read --message-id {{message_id}}</action><action>ack the message</action><description>{{description}}</description><action>execute the assigned task</action><when idle="immediate" busy="after-current-task"/><console announce="concise" pause="false"/></atm>'
atm teams disable-nudge-template --team atm-dev --kind delivery_ack
atm teams clear-nudge-template --team atm-dev --kind delivery_ack
```


## Cron lifecycle notices

The `cron` kind controls the daemon lifecycle nudge for a schedule transition.
It is separate from module output mail: cron-output becomes ordinary unread
mail, while a cron template renders a lifecycle nudge. The trusted default is
equivalent to:

<!-- fixture: nudge.lifecycle-error -->
```xml
<atm cron name="nightly" event="error" error="timeout: ATM_HOOK_TIMEOUT">
```

Only these placeholders are available to a cron override:

- `{{name}}`
- `{{event}}`
- `{{detail_attribute}}`

The event is `stopped` or `error`. ATM builds the detail attribute as
`message="..."` or `error="..."`, escaping XML attributes and normalizing
control characters. An override can use the same trusted body shape:

<!-- fixture: nudge.cron-template-commands -->
```bash
atm teams set-nudge-template --team atm-dev --kind cron --template-body '<atm cron name="{{name}}" event="{{event}}" {{detail_attribute}}>'
atm teams disable-nudge-template --team atm-dev --kind cron
atm teams clear-nudge-template --team atm-dev --kind cron
```

Disabling the cron template suppresses both lifecycle notice variants. It does
not disable cron-output module mail. See [Cron Schedules](./cron.md) for the
reply contract, output classification, and recovery guidance.

## Default ATM Wire Bodies

These `.xml` examples are ATM's XML-shaped nudge wire syntax, not documents
for a generic XML parser. In particular, task markers such as `ready` are bare
ATM attributes because that is the exact emitted wire form. Keep template
bodies in the supported ATM syntax shown here.

Delivery without required acknowledgement:

```xml
<atm from="{{from}}" message-id="{{message_id}}">
  <action>atm read --message-id {{message_id}}</action>
  <description>{{description}}</description>
  <action>execute the assigned task</action>
  <when idle="immediate" busy="after-current-task"/>
  <console announce="concise" pause="false"/>
</atm>
```

Delivery with required acknowledgement:

```xml
<atm from="{{from}}" message-id="{{message_id}}">
  <action>atm read --message-id {{message_id}}</action>
  <action>ack the message</action>
  <description>{{description}}</description>
  <action>execute the assigned task</action>
  <when idle="immediate" busy="after-current-task"/>
  <console announce="concise" pause="false"/>
</atm>
```

Queue without required acknowledgement:

```xml
<atm from="{{from}}" message-id="{{message_id}}">
  <action>atm read --message-id {{message_id}}</action>
  <description>{{description}}</description>
  <action>execute the assigned task</action>
  <console announce="concise" pause="false"/>
</atm>
```

Queue with required acknowledgement:

```xml
<atm from="{{from}}" message-id="{{message_id}}">
  <action>atm read --message-id {{message_id}}</action>
  <action>ack the message</action>
  <description>{{description}}</description>
  <action>execute the assigned task</action>
  <console announce="concise" pause="false"/>
</atm>
```

Task-ready messages are emitted by the task pass and never require
acknowledgement:

```xml
<atm task="{{task_id}}" ready message="{{message_id}}" from="{{from}}">
  <action>atm read --message-id {{message_id}}</action>
  <action>atm task start {{task_id}}</action>
  <action>execute the assigned task</action>
  <console announce="concise" pause="false"/>
</atm>
```

The former `task` and `acknowledge_task` kinds are retired and rejected on
input; task transitions use the six named kinds above.

On database open, ATM upgrades the override table to the eleven-kind constraint,
preserves every supported row, and removes only retired rows. The migration is
idempotent and accepts new task-transition overrides after the upgrade.

Compact acknowledgement defaults:

```xml
<atm kind="ack" from="{{from}}" message-id="{{message_id}}"/>
```

```xml
<atm kind="ack" from="{{from}}" message-id="{{message_id}}" task-id="{{task_id}}"/>
```

Example files live in [examples/nudge-templates/](./examples/nudge-templates/).

## Related Topics

- task hooks: [Task Hooks](./task-hooks.md)
- mailbox workflows that produce or consume notifications: [Mailbox Workflows](./mailbox-workflows.md)
- recovery guidance: [Troubleshooting](./troubleshooting.md)

Return to the [ATM User Guide](./README.md).
