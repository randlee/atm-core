use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use atm_core::api::{ApiRequest, DaemonApiClient};
use atm_core::boundary::{
    BuiltInNudgeSinkTarget, InternalNudgeEnvelope, PostSendHookEvent, ResolvedBuiltInNudgeTemplate,
    TMUX_DOUBLE_ENTER_DELAY, TMUX_NUDGE_CONFIRM_KEY,
};

use atm_core::graft::{
    GraftPostSendRequest, GraftPostSendResponse, deliver_graft_post_send,
    graft_receiver_not_registered_error,
};
use atm_core::protocol::{RequestEnvelope, ResponseEnvelope};
#[cfg(test)]
use atm_core::send::qualified_nudge_sender_identity;
use atm_core::send::render_resolved_built_in_nudge;
use atm_daemon_client::{resolve_daemon_local_ipc_endpoint, unexpected_response};
use atm_http_runtime::SAME_HOST_REQUEST_DEADLINE;
use clap::Args;

use crate::observability::CliObservability;

/// Loopback connect budget for delivering a post-send nudge to a graft receiver.
const GRAFT_POST_SEND_CONNECT_DEADLINE: Duration = Duration::from_millis(250);
/// Bounded request/response budget once connected to a graft receiver.
const GRAFT_POST_SEND_IO_DEADLINE: Duration = Duration::from_secs(3);

#[cfg(test)]
use std::collections::BTreeMap;

const POST_SEND_FAILURE_MESSAGE: &str =
    "Repair the configured post-send target and retry if delivery is required.";
const INTERNAL_NUDGE_ENV: &str = "ATM_INTERNAL_NUDGE";
const TMUX_SEND_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const TMUX_PROGRAM_ENV: &str = "ATM_TEST_TMUX_BIN";

#[derive(Debug, Args)]
#[command(hide = true)]
pub struct InternalNudgeCommand;

impl InternalNudgeCommand {
    pub async fn run(self, _observability: &CliObservability) -> Result<()> {
        let input = InternalNudgeInput::from_env()?;
        let Some(template) = render_resolved_built_in_nudge(&input.event, &input.template)? else {
            return Ok(());
        };
        match input.sink_target {
            BuiltInNudgeSinkTarget::Tmux => {
                tokio::task::spawn_blocking(move || TmuxNudgeSink.deliver(&input.event, &template))
                    .await??;
            }
            BuiltInNudgeSinkTarget::Graft => {
                GraftNudgeSink.deliver(&input.event, &template).await?
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct InternalNudgeInput {
    event: PostSendHookEvent,
    sink_target: BuiltInNudgeSinkTarget,
    template: ResolvedBuiltInNudgeTemplate,
}

impl InternalNudgeInput {
    fn from_env() -> Result<Self> {
        let raw_payload = std::env::var(INTERNAL_NUDGE_ENV).map_err(|source| {
            atm_error::atm_message_validation_failed_default(
                "missing ATM_INTERNAL_NUDGE payload for built-in post-send nudge",
            )
            .with_source(source)
        })?;
        let payload: InternalNudgeEnvelope =
            serde_json::from_str(&raw_payload).map_err(|source| {
                atm_error::atm_message_validation_failed_default(
                    "failed to decode ATM_INTERNAL_NUDGE payload for built-in nudge",
                )
                .with_source(source)
            })?;
        Ok(Self {
            event: payload.event,
            sink_target: payload.sink_target,
            template: payload.template,
        })
    }

    #[cfg(test)]
    fn render_values(&self) -> BTreeMap<&'static str, String> {
        BTreeMap::from([
            ("from", qualified_nudge_sender_identity(&self.event)),
            ("team", self.event.recipient_team.to_string()),
            ("message_id", self.event.message_id.to_string()),
            ("description", self.event.description.clone()),
            (
                "task_id",
                self.event
                    .task_id
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
            ),
        ])
    }
}

#[cfg(test)]
fn render_template(template: &str, values: &BTreeMap<&'static str, String>) -> Result<String> {
    if template.contains("{%") || template.contains("%}") {
        return Err(atm_error::atm_message_validation_failed_default(
            "built-in nudge templates do not support Jinja or conditional blocks",
        )
        .into());
    }
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            return Err(atm_error::atm_message_validation_failed_default(
                "unterminated built-in nudge placeholder",
            )
            .into());
        };
        let key = after_start[..end].trim();
        let Some(value) = values.get(key) else {
            return Err(atm_error::atm_message_validation_failed_default(format!(
                "unsupported built-in nudge placeholder `{{{{{key}}}}}`"
            ))
            .into());
        };
        output.push_str(value);
        rest = &after_start[end + 2..];
    }
    output.push_str(rest);
    Ok(output)
}

struct TmuxNudgeSink;

impl TmuxNudgeSink {
    #[sc_lint_attributes::sc_lint(allow(SCB-RUNTIME-003), reason = "Synchronous tmux delivery runs outside an async runtime; #2515 tracks the bounded subprocess wait.")]
    fn deliver(&self, event: &PostSendHookEvent, rendered: &str) -> Result<()> {
        let pane_id = event
            .recipient_pane_id
            .as_ref()
            .ok_or_else(|| atm_error::atm_post_send_pane_missing(POST_SEND_FAILURE_MESSAGE))?;
        run_tmux_command(
            {
                let mut command = tmux_command();
                command.args(["send-keys", "-t", pane_id.as_str(), "-l", rendered]);
                command
            },
            "send literal nudge",
        )?;
        run_tmux_command(
            {
                let mut command = tmux_command();
                command.args(["send-keys", "-t", pane_id.as_str(), TMUX_NUDGE_CONFIRM_KEY]);
                command
            },
            "send first Enter to nudge pane",
        )?;
        thread::sleep(TMUX_DOUBLE_ENTER_DELAY);
        run_tmux_command(
            {
                let mut command = tmux_command();
                command.args(["send-keys", "-t", pane_id.as_str(), TMUX_NUDGE_CONFIRM_KEY]);
                command
            },
            "send second Enter to nudge pane",
        )?;
        Ok(())
    }
}

struct GraftNudgeSink;

impl GraftNudgeSink {
    async fn deliver(&self, event: &PostSendHookEvent, rendered_nudge: &str) -> Result<()> {
        let lease = lookup_receiver(&event.recipient_team, &event.recipient).await?;
        let request = GraftPostSendRequest {
            event: event.clone(),
            kind: atm_core::boundary::NudgeKind::Steer,
            rendered_nudge: rendered_nudge.to_string(),
        };
        let response = deliver_graft_post_send(
            lease.endpoint,
            &lease.capability,
            &request,
            GRAFT_POST_SEND_CONNECT_DEADLINE,
            GRAFT_POST_SEND_IO_DEADLINE,
        )
        .map_err(|error| {
            if error.code() == atm_error::ATM_POST_SEND_GRAFT_UNAVAILABLE {
                error
            } else {
                atm_error::atm_post_send_graft_unavailable(POST_SEND_FAILURE_MESSAGE)
                    .with_source(error)
            }
        })?;
        match response {
            GraftPostSendResponse::Delivered => Ok(()),
            GraftPostSendResponse::Error(error) => Err(error.into()),
        }
    }
}

async fn lookup_receiver(
    team: &atm_core::types::TeamName,
    agent: &atm_core::types::AgentName,
) -> Result<atm_storage::GraftReceiverLease, sc_error::Error> {
    let endpoint = resolve_daemon_local_ipc_endpoint()?;
    let transport =
        atm_http_runtime::preferred_local_client(endpoint.as_ref(), SAME_HOST_REQUEST_DEADLINE)?;
    lookup_receiver_via(transport.as_ref(), team, agent).await
}

/// Executes the `GraftReceiverLookup` round trip against any daemon client
/// transport, decoupled from local endpoint resolution so it can be
/// exercised against a fake or router-backed transport in tests without a
/// running daemon (AC7).
async fn lookup_receiver_via(
    transport: &dyn DaemonApiClient,
    team: &atm_core::types::TeamName,
    agent: &atm_core::types::AgentName,
) -> Result<atm_storage::GraftReceiverLease, sc_error::Error> {
    let response = transport
        .execute(ApiRequest::new(RequestEnvelope::GraftReceiverLookup {
            team: team.clone(),
            agent: agent.clone(),
        }))
        .await?
        .into_inner();
    match response {
        ResponseEnvelope::GraftReceiverLookup(Some(lease)) => Ok(lease),
        ResponseEnvelope::GraftReceiverLookup(None) => {
            Err(graft_receiver_not_registered_error(team, agent))
        }
        ResponseEnvelope::Error(error) => Err(error),
        other => Err(unexpected_response("graft receiver lookup", other)),
    }
}

fn tmux_command() -> Command {
    #[cfg(test)]
    if let Some(program) = std::env::var_os(TMUX_PROGRAM_ENV).filter(|value| !value.is_empty()) {
        return Command::new(program);
    }
    Command::new("tmux")
}

fn run_tmux_command(mut command: Command, action: &'static str) -> Result<()> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = command.spawn().map_err(|source| {
        atm_error::atm_post_send_tmux_send_failed(POST_SEND_FAILURE_MESSAGE).with_source(source)
    })?;
    let output = wait_for_tmux_output(child, action)?;
    ensure_tmux_success(output, action).map_err(Into::into)
}

#[sc_lint_attributes::sc_lint(allow(SCB-RUNTIME-003), reason = "This synchronous tmux subprocess wait uses bounded polling and timeout cleanup; #2516 tracks replacing it with a nonblocking owner.")]
fn wait_for_tmux_output(mut child: Child, _action: &'static str) -> Result<Output> {
    let started_at = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child.wait_with_output().map_err(|source| {
                    atm_error::atm_post_send_tmux_send_failed(POST_SEND_FAILURE_MESSAGE)
                        .with_source(source)
                        .into()
                });
            }
            Ok(None) if started_at.elapsed() < TMUX_SEND_TIMEOUT => {
                thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(
                    atm_error::atm_post_send_tmux_send_failed(POST_SEND_FAILURE_MESSAGE).into(),
                );
            }
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(
                    atm_error::atm_post_send_tmux_send_failed(POST_SEND_FAILURE_MESSAGE)
                        .with_source(source)
                        .into(),
                );
            }
        }
    }
}

fn ensure_tmux_success(output: Output, action: &'static str) -> Result<(), sc_error::Error> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let detail = if stderr.is_empty() {
        format!("tmux exited unsuccessfully while trying to {action}")
    } else {
        format!("tmux exited unsuccessfully while trying to {action}: {stderr}")
    };
    Err(atm_error::atm_post_send_tmux_send_failed(POST_SEND_FAILURE_MESSAGE).with_source(detail))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use atm_core::boundary::{
        BuiltInNudgeSinkTarget, BuiltInNudgeTemplateKind, InternalNudgeEnvelope, NudgeKind,
        PostSendHookEvent, ResolvedBuiltInNudgeTemplate, TMUX_DOUBLE_ENTER_DELAY,
        built_in_nudge_template_kind_from_post_send_event,
    };
    use atm_core::send::default_template;
    use atm_core::test_support::{EnvGuard, TEST_ARCH_CTM, TEST_LEAD, TEST_TEAM};
    use serial_test::serial;
    use tempfile::tempdir;

    use atm_core::graft::graft_receiver_not_registered_error;
    use atm_core::protocol::{OwnerGeneration, RequestEnvelope, ResponseEnvelope};
    use atm_core::transport::testing::FakeClientTransport;

    use super::{
        INTERNAL_NUDGE_ENV, InternalNudgeCommand, InternalNudgeInput, TMUX_PROGRAM_ENV,
        lookup_receiver_via, render_template,
    };

    fn base_event() -> PostSendHookEvent {
        PostSendHookEvent {
            sender: TEST_LEAD.parse().expect("sender"),
            sender_chat_id: None,
            sender_team: TEST_TEAM.parse().expect("team"),
            sender_host: None,
            recipient: TEST_ARCH_CTM.parse().expect("recipient"),
            recipient_team: TEST_TEAM.parse().expect("team"),
            message_id: "01KX1TEST00000000000000000".parse().expect("message id"),
            description: "review failing smoke lane".to_string(),
            requires_ack: false,
            is_ack: false,
            task_id: None,
            task_transition: None,
            recipient_pane_id: Some(atm_core::types::PaneId::from_cli("%9").expect("pane")),
        }
    }

    #[test]
    fn missing_tmux_pane_keeps_the_original_error_text() {
        let mut event = base_event();
        event.recipient_pane_id = None;
        let error = super::TmuxNudgeSink
            .deliver(&event, "nudge")
            .expect_err("missing pane");
        let typed = error
            .downcast_ref::<sc_error::Error>()
            .expect("typed error");
        assert!(typed.is(atm_error::ATM_POST_SEND_PANE_MISSING));
        assert_eq!(
            atm_error::render(typed),
            "Repair the configured post-send target and retry if delivery is required."
        );
    }

    #[test]
    fn post_send_failure_messages_preserve_their_codes_and_wire_text() {
        for (error, code) in [
            (
                atm_error::atm_post_send_pane_missing(super::POST_SEND_FAILURE_MESSAGE),
                atm_error::ATM_POST_SEND_PANE_MISSING,
            ),
            (
                atm_error::atm_post_send_tmux_send_failed(super::POST_SEND_FAILURE_MESSAGE),
                atm_error::ATM_POST_SEND_TMUX_SEND_FAILED,
            ),
            (
                atm_error::atm_post_send_graft_unavailable(super::POST_SEND_FAILURE_MESSAGE),
                atm_error::ATM_POST_SEND_GRAFT_UNAVAILABLE,
            ),
        ] {
            assert_eq!(error.code(), code);
            assert!(error.fields().hints.is_empty());
            assert_eq!(
                atm_error::render(&error),
                "Repair the configured post-send target and retry if delivery is required."
            );
            let wire = atm_error::ErrorWire::of(&error);
            assert_eq!(
                atm_error::ErrorWire::of(&wire.clone().into_error().unwrap()),
                wire
            );
            assert_eq!(
                atm_error::render(&sc_error::Error::from_code(code, "custom detail")),
                "custom detail"
            );
        }
    }

    #[test]
    fn built_in_templates_keep_ack_payloads_compact() {
        assert_eq!(
            default_template(BuiltInNudgeTemplateKind::Acknowledge),
            "<atm kind=\"ack\" from=\"{{from}}\" message-id=\"{{message_id}}\"/>"
        );
    }

    #[test]
    fn built_in_template_kind_selection_covers_non_task_paths() {
        let mut event = base_event();
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(&event, NudgeKind::Steer),
            BuiltInNudgeTemplateKind::Delivery
        );
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(&event, NudgeKind::Queue),
            BuiltInNudgeTemplateKind::Queue
        );
        event.requires_ack = true;
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(&event, NudgeKind::Steer),
            BuiltInNudgeTemplateKind::DeliveryAck
        );
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(&event, NudgeKind::Queue),
            BuiltInNudgeTemplateKind::QueueAck
        );
        event.requires_ack = false;
        event.task_id = Some("AD.21".parse().expect("task"));
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(&event, NudgeKind::Queue),
            BuiltInNudgeTemplateKind::Queue
        );
        event.is_ack = true;
        event.requires_ack = false;
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(&event, NudgeKind::Steer),
            BuiltInNudgeTemplateKind::Acknowledge
        );
        event.task_id = None;
        assert_eq!(
            built_in_nudge_template_kind_from_post_send_event(&event, NudgeKind::Steer),
            BuiltInNudgeTemplateKind::Acknowledge
        );
    }

    #[test]
    fn render_template_replaces_only_supported_placeholders() {
        let rendered = render_template(
            "<atm from=\"{{from}}\" task-id=\"{{task_id}}\">{{description}}</atm>",
            &InternalNudgeInput {
                event: base_event(),
                sink_target: BuiltInNudgeSinkTarget::Tmux,
                template: ResolvedBuiltInNudgeTemplate {
                    kind: BuiltInNudgeTemplateKind::Delivery,
                    body: Some(default_template(BuiltInNudgeTemplateKind::Delivery).to_string()),
                },
            }
            .render_values(),
        )
        .expect("render");
        assert!(rendered.contains(&format!("{TEST_LEAD}@{TEST_TEAM}")));
        assert!(rendered.contains("review failing smoke lane"));
        assert!(rendered.contains("task-id=\"\""));
    }

    #[test]
    fn render_template_rejects_unknown_placeholder() {
        let error = render_template(
            "<atm>{{unknown}}</atm>",
            &InternalNudgeInput {
                event: base_event(),
                sink_target: BuiltInNudgeSinkTarget::Tmux,
                template: ResolvedBuiltInNudgeTemplate {
                    kind: BuiltInNudgeTemplateKind::Delivery,
                    body: Some(default_template(BuiltInNudgeTemplateKind::Delivery).to_string()),
                },
            }
            .render_values(),
        )
        .expect_err("unknown placeholder");
        assert!(
            error
                .to_string()
                .contains("unsupported built-in nudge placeholder")
        );
    }

    #[test]
    #[serial(env)]
    fn internal_nudge_input_reads_resolved_envelope() {
        let payload = serde_json::to_string(&InternalNudgeEnvelope {
            event: PostSendHookEvent {
                requires_ack: true,
                task_id: Some("AD.21".parse().expect("task")),
                ..base_event()
            },
            sink_target: BuiltInNudgeSinkTarget::Tmux,
            template: ResolvedBuiltInNudgeTemplate {
                kind: BuiltInNudgeTemplateKind::TaskReady,
                body: Some("<atm from=\"{{from}}\" message-id=\"{{message_id}}\"/>".to_string()),
            },
        })
        .expect("serialize envelope");
        let payload_value = payload.to_string();
        let _env = EnvGuard::set_many([(INTERNAL_NUDGE_ENV, Some(payload_value.as_str()))]);

        let input = InternalNudgeInput::from_env().expect("input");

        assert_eq!(input.sink_target, BuiltInNudgeSinkTarget::Tmux);
        assert_eq!(input.event.task_id.expect("task").as_str(), "AD.21");
        assert_eq!(input.template.kind, BuiltInNudgeTemplateKind::TaskReady);
        assert_eq!(
            input.template.body.as_deref(),
            Some("<atm from=\"{{from}}\" message-id=\"{{message_id}}\"/>")
        );
    }

    #[test]
    #[serial(env)]
    fn internal_nudge_input_accepts_explicit_disabled_template_state() {
        let payload = serde_json::to_string(&InternalNudgeEnvelope {
            event: base_event(),
            sink_target: BuiltInNudgeSinkTarget::Tmux,
            template: ResolvedBuiltInNudgeTemplate {
                kind: BuiltInNudgeTemplateKind::Delivery,
                body: None,
            },
        })
        .expect("serialize envelope");
        let _env = EnvGuard::set_many([(INTERNAL_NUDGE_ENV, Some(payload.as_str()))]);

        let input = InternalNudgeInput::from_env().expect("input");

        assert_eq!(input.template.body, None);
    }

    #[tokio::test]
    #[serial(env)]
    async fn internal_nudge_run_skips_delivery_when_template_is_explicitly_disabled() {
        let payload = serde_json::to_string(&InternalNudgeEnvelope {
            event: base_event(),
            sink_target: BuiltInNudgeSinkTarget::Tmux,
            template: ResolvedBuiltInNudgeTemplate {
                kind: BuiltInNudgeTemplateKind::Delivery,
                body: None,
            },
        })
        .expect("serialize envelope");
        let _env = EnvGuard::set_many([(INTERNAL_NUDGE_ENV, Some(payload.as_str()))]);

        InternalNudgeCommand
            .run(&crate::observability::CliObservability::fallback())
            .await
            .expect("disabled template should short-circuit");
    }

    #[test]
    #[serial(env)]
    fn tmux_sink_uses_double_enter_sequence() {
        let tempdir = tempdir().expect("tempdir");
        let tmux_log = tempdir.path().join("tmux.log");
        #[cfg(windows)]
        let tmux_path = tempdir.path().join("tmux.cmd");
        #[cfg(not(windows))]
        let tmux_path = tempdir.path().join("tmux");
        #[cfg(windows)]
        fs::write(
            &tmux_path,
            "@echo off\r\n>> \"%ATM_TEST_TMUX_LOG%\" echo %*\r\nexit /b 0\r\n",
        )
        .expect("write tmux shim");
        #[cfg(not(windows))]
        fs::write(
            &tmux_path,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$ATM_TEST_TMUX_LOG\"\nexit 0\n",
        )
        .expect("write tmux shim");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&tmux_path).expect("metadata").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&tmux_path, perms).expect("chmod");
        }

        let tmux_log_value = tmux_log.display().to_string();
        let tmux_bin_value = tmux_path.display().to_string();
        let _env = EnvGuard::set_many([
            (TMUX_PROGRAM_ENV, Some(tmux_bin_value.as_str())),
            ("ATM_TEST_TMUX_LOG", Some(tmux_log_value.as_str())),
        ]);
        super::TmuxNudgeSink
            .deliver(&base_event(), "<atm/>")
            .expect("deliver");
        let logged = fs::read_to_string(&tmux_log).expect("tmux log");
        assert_eq!(logged.matches("Enter").count(), 2);
        assert!(TMUX_DOUBLE_ENTER_DELAY >= Duration::from_millis(250));
    }

    // Client-side translation-contract unit test (supplements AC7, does not
    // stand in for it): `lookup_receiver_via` is the exact request/response
    // contract `GraftNudgeSink::deliver` uses. This exercises its Some/None
    // -> Ok(lease)/Err(not-registered) mapping against a `FakeClientTransport`
    // for fast, deterministic coverage of the translation logic itself. AC7's
    // real-route coverage — proving this same contract holds against the
    // actual `atm-http-runtime` HTTP route, not a hand-rolled fake — lives in
    // `atm-http-runtime`'s
    // `storage_and_nudge_router::tests::graft_receiver_lookup_round_trips_hit_and_absent_lease_through_the_real_http_route`
    // (PR #1048, QA-2).
    #[tokio::test]
    async fn graft_receiver_lookup_round_trips_hit_and_absent_lease() {
        let team: atm_core::types::TeamName = TEST_TEAM.parse().expect("team");
        let agent: atm_core::types::AgentName = TEST_ARCH_CTM.parse().expect("agent");
        let owner_generation =
            OwnerGeneration::new("01J00000000000000000000040").expect("owner generation");
        let lease = atm_storage::GraftReceiverLease {
            endpoint: "127.0.0.1:43120".parse().expect("endpoint"),
            capability: atm_core::local_http::LocalCapability::generate().expect("capability"),
            owner_generation,
            registered_at: chrono::Utc::now(),
            last_seen_at: chrono::Utc::now(),
            unreachable_since: None,
        };

        let hit_lease = lease.clone();
        let hit_transport = FakeClientTransport::new(move |request| match request {
            RequestEnvelope::GraftReceiverLookup { .. } => Ok(
                ResponseEnvelope::GraftReceiverLookup(Some(hit_lease.clone())),
            ),
            other => panic!("unexpected request in graft receiver lookup test: {other:?}"),
        });
        let resolved = lookup_receiver_via(&hit_transport, &team, &agent)
            .await
            .expect("hit lookup must resolve the lease");
        assert_eq!(resolved, lease);

        let miss_transport = FakeClientTransport::new(|request| match request {
            RequestEnvelope::GraftReceiverLookup { .. } => {
                Ok(ResponseEnvelope::GraftReceiverLookup(None))
            }
            other => panic!("unexpected request in graft receiver lookup test: {other:?}"),
        });
        let error = lookup_receiver_via(&miss_transport, &team, &agent)
            .await
            .expect_err("an absent lease must surface the not-registered error");
        assert_eq!(
            error.code(),
            graft_receiver_not_registered_error(&team, &agent).code()
        );
        assert!(error.message().contains(TEST_ARCH_CTM));
    }
}
