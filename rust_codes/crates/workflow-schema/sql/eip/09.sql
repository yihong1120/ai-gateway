ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS review_required BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS review_outcome TEXT;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS review_reason TEXT;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS review_evidence BYTEA;
ALTER TABLE clarification_outputs ADD COLUMN IF NOT EXISTS mismatch_count INTEGER NOT NULL DEFAULT 0;
DROP INDEX IF EXISTS clarification_outputs_review_due;
CREATE INDEX clarification_outputs_review_due ON clarification_outputs(next_review,updated,id)
    WHERE (NOT review_required AND state IN ('writing','unknown','deleting','delete_unknown')) OR projection_pending;
