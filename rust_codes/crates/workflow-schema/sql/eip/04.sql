CREATE TABLE IF NOT EXISTS pending_clarifications (
    owner TEXT NOT NULL, chat TEXT NOT NULL,
    generation BIGSERIAL UNIQUE NOT NULL,
    fingerprint TEXT NOT NULL, payload BYTEA NOT NULL,
    created_at DOUBLE PRECISION NOT NULL, expires_at DOUBLE PRECISION NOT NULL,
    claimed BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY(owner,chat));
CREATE INDEX IF NOT EXISTS pending_clarifications_expiration ON pending_clarifications(expires_at);
