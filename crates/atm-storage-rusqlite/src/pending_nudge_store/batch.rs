// Task and daemon-escalation notifications retain their existing handoff rules.
pub(super) const SPECIAL_FILTER: &str = "EXISTS (SELECT 1 FROM mail_messages AS m
    WHERE m.team = mail_message_states.team AND m.agent = mail_message_states.agent
      AND m.message_key = mail_message_states.message_key
      AND (json_extract(m.envelope_json, '$.taskId') IS NOT NULL
           OR json_extract(m.envelope_json, '$.taskComplete') IS NOT NULL
           OR json_extract(m.envelope_json, '$.daemonEscalationProvenance') = 1))";
