CREATE TABLE IF NOT EXISTS accounts (
  owner TEXT PRIMARY KEY, identity TEXT UNIQUE NOT NULL, secret BYTEA,
  generation TEXT NOT NULL, enabled BOOLEAN NOT NULL,
  next_run DOUBLE PRECISION NOT NULL, last_run DOUBLE PRECISION,
  message TEXT NOT NULL DEFAULT '', failures INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS tasks (
  id TEXT PRIMARY KEY, owner TEXT NOT NULL, identity TEXT NOT NULL,
  document_id TEXT NOT NULL, phase TEXT NOT NULL, payload BYTEA NOT NULL,
  updated DOUBLE PRECISION NOT NULL, UNIQUE(owner,identity,document_id));
CREATE TABLE IF NOT EXISTS scan_origins (
  owner TEXT NOT NULL, identity TEXT NOT NULL, scan_start DOUBLE PRECISION NOT NULL,
  PRIMARY KEY(owner,identity));
CREATE INDEX IF NOT EXISTS tasks_owner_history ON tasks(owner,updated DESC,id DESC);
CREATE TABLE IF NOT EXISTS task_timeline (
  task_id TEXT PRIMARY KEY, first_detected_at REAL, last_processed_at REAL);
CREATE TABLE IF NOT EXISTS writes (
  key TEXT PRIMARY KEY, status TEXT NOT NULL, updated DOUBLE PRECISION NOT NULL);
CREATE TABLE IF NOT EXISTS event_receipts (
  key TEXT PRIMARY KEY, event_id TEXT NOT NULL, updated DOUBLE PRECISION NOT NULL);
CREATE TABLE IF NOT EXISTS source_manifests (key TEXT PRIMARY KEY, manifest TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS processing_chunks (
  owner TEXT NOT NULL, key TEXT NOT NULL, payload BYTEA NOT NULL,
  updated DOUBLE PRECISION NOT NULL, PRIMARY KEY(owner,key));
ALTER TABLE accounts ADD COLUMN IF NOT EXISTS scan_start DOUBLE PRECISION;
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS retry_at DOUBLE PRECISION NOT NULL DEFAULT 0;
ALTER TABLE accounts ADD COLUMN IF NOT EXISTS calendar_attach_renamed_pdf BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE accounts DROP COLUMN IF EXISTS calendar_project_member_sharing;
DO $migration$
DECLARE
    enabled_type text;
BEGIN
    SELECT data_type INTO STRICT enabled_type FROM information_schema.columns
        WHERE table_schema=current_schema() AND table_name='accounts' AND column_name='enabled';
    IF enabled_type <> 'boolean' THEN
        ALTER TABLE accounts ALTER COLUMN enabled TYPE BOOLEAN USING CASE WHEN enabled::text IN ('1','t','true') THEN TRUE ELSE FALSE END;
    END IF;
END $migration$;
INSERT INTO task_timeline(task_id) SELECT id FROM tasks ON CONFLICT DO NOTHING;
