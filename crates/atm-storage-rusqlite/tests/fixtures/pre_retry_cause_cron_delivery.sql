CREATE TABLE IF NOT EXISTS cron_delivery_intent (
    schedule_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    transition_seq INTEGER NOT NULL CHECK(transition_seq >= 1),
    output_index INTEGER NULL,
    kind TEXT NOT NULL CHECK(kind IN ('lifecycle', 'module_mail')),
    payload TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending', 'delivered', 'suppressed', 'recipient_unavailable', 'unknown')),
    receipt TEXT NULL,
    PRIMARY KEY(schedule_id, generation, transition_seq, output_index)
);
