CREATE TABLE IF NOT EXISTS shared_content_cache (
    scope TEXT NOT NULL, key TEXT NOT NULL, revision TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('ready','failed','unknown')), payload BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY(scope,key));
CREATE INDEX IF NOT EXISTS shared_content_cache_expiration ON shared_content_cache(expires_at,scope,key);
