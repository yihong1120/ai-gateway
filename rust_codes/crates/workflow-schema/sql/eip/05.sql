CREATE TABLE IF NOT EXISTS clarification_outputs (
    id TEXT PRIMARY KEY, owner TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('writing','not_written','unknown','stored')),
    payload BYTEA NOT NULL, updated DOUBLE PRECISION NOT NULL);
CREATE INDEX IF NOT EXISTS clarification_outputs_owner ON clarification_outputs(owner,updated);
