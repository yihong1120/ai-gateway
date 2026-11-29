CREATE TABLE IF NOT EXISTS document_analysis_results (
    scope TEXT NOT NULL, key TEXT NOT NULL, revision TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('ready','failed','unknown')), payload BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY(scope,key));
CREATE INDEX IF NOT EXISTS document_analysis_created ON document_analysis_results(created_at DESC);
CREATE INDEX IF NOT EXISTS document_analysis_state ON document_analysis_results(state,created_at DESC);
CREATE TABLE IF NOT EXISTS document_analysis_uses (
    scope TEXT NOT NULL, key TEXT NOT NULL, owner TEXT NOT NULL, job TEXT NOT NULL,
    first_used_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY(scope,key,owner,job),
    FOREIGN KEY(scope,key) REFERENCES document_analysis_results(scope,key));
CREATE TABLE IF NOT EXISTS document_analysis_resolutions (
    id BIGSERIAL PRIMARY KEY, scope TEXT NOT NULL, key TEXT NOT NULL,
    actor TEXT NOT NULL, reason TEXT NOT NULL, previous_payload_sha256 TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    FOREIGN KEY(scope,key) REFERENCES document_analysis_results(scope,key));
