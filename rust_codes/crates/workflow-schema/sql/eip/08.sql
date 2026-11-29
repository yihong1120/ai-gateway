ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS next_review DOUBLE PRECISION NOT NULL DEFAULT 0;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS review_until DOUBLE PRECISION NOT NULL DEFAULT 0;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS review_token TEXT;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS review_failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS projection_pending BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE clarification_outputs DROP CONSTRAINT IF EXISTS clarification_outputs_state_check;
ALTER TABLE clarification_outputs ADD CONSTRAINT clarification_outputs_state_check
    CHECK(state IN ('writing','not_written','unknown','stored','deleting','delete_unknown','deleted'));
UPDATE clarification_outputs SET projection_pending=TRUE
    WHERE job_id IS NOT NULL AND state IN ('stored','deleted');
CREATE INDEX IF NOT EXISTS clarification_outputs_review_due
    ON clarification_outputs(next_review,updated,id)
    WHERE state IN ('writing','unknown','deleting','delete_unknown') OR projection_pending;
