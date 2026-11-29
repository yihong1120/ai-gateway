CREATE TABLE IF NOT EXISTS clarification_output_reviews (
    id BIGSERIAL PRIMARY KEY, output_id TEXT NOT NULL REFERENCES clarification_outputs(id),
    owner TEXT NOT NULL, actor TEXT NOT NULL,
    method TEXT NOT NULL CHECK(method IN ('manual','webui_sha256')),
    outcome TEXT NOT NULL, payload BYTEA NOT NULL, created DOUBLE PRECISION NOT NULL);
CREATE INDEX IF NOT EXISTS clarification_reviews_owner ON clarification_output_reviews(owner,output_id,id DESC);
CREATE INDEX IF NOT EXISTS clarification_outputs_review_owner ON clarification_outputs(owner,state,updated DESC,id DESC);
