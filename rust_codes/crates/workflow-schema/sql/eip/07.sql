ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS job_id TEXT;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS kind TEXT NOT NULL DEFAULT 'calendar_csv_pending_reminder';
ALTER TABLE clarification_outputs DROP CONSTRAINT IF EXISTS clarification_outputs_state_check;
ALTER TABLE clarification_outputs ADD CONSTRAINT clarification_outputs_state_check
    CHECK(state IN ('writing','not_written','unknown','stored','deleted'));
CREATE INDEX IF NOT EXISTS clarification_outputs_job ON clarification_outputs(owner,job_id) WHERE job_id IS NOT NULL;
