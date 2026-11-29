CREATE TABLE IF NOT EXISTS calendar_managed_events (
    identity TEXT NOT NULL, event_id TEXT NOT NULL, source_key TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('ready','review','deleting','deleted')),
    payload BYTEA NOT NULL, backup BYTEA,
    next_check DOUBLE PRECISION NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY(identity,event_id));
CREATE INDEX IF NOT EXISTS calendar_managed_due ON calendar_managed_events(identity,next_check,event_id)
    WHERE state='ready';
CREATE TABLE IF NOT EXISTS calendar_creation_intents (
    identity TEXT NOT NULL, source_key TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('unknown','created')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY(identity,source_key));
