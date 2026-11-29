CREATE TABLE IF NOT EXISTS jobs(id TEXT PRIMARY KEY,owner TEXT,status TEXT,result TEXT,created DOUBLE PRECISION);
            ALTER TABLE jobs ADD COLUMN IF NOT EXISTS delivery_finalized BOOLEAN NOT NULL DEFAULT FALSE;
            CREATE TABLE IF NOT EXISTS artifacts(id TEXT PRIMARY KEY,job TEXT,owner TEXT,name TEXT,sha TEXT,data BYTEA);
            CREATE INDEX IF NOT EXISTS artifacts_owner_job ON artifacts(owner,job);
            ALTER TABLE artifacts ADD COLUMN IF NOT EXISTS lifecycle TEXT NOT NULL DEFAULT 'draft';
            ALTER TABLE artifacts ADD COLUMN IF NOT EXISTS superseded_by TEXT;
            CREATE TABLE IF NOT EXISTS analysis_evidence(owner TEXT,job TEXT,id TEXT,payload TEXT NOT NULL,
              PRIMARY KEY(owner,job,id));
            CREATE TABLE IF NOT EXISTS artifact_validations(owner TEXT,job TEXT,artifact TEXT,sha TEXT,payload TEXT NOT NULL,
              PRIMARY KEY(owner,job,artifact,sha));
            CREATE TABLE IF NOT EXISTS delivery_plans(owner TEXT,job TEXT,payload TEXT NOT NULL,
              PRIMARY KEY(owner,job));
            CREATE TABLE IF NOT EXISTS assignment_claims(sequence BIGSERIAL PRIMARY KEY,
              owner TEXT NOT NULL,job TEXT NOT NULL,work_key TEXT NOT NULL,call_id TEXT NOT NULL,
              payload TEXT NOT NULL,UNIQUE(owner,job,work_key),UNIQUE(owner,job,call_id));
            CREATE TABLE IF NOT EXISTS proposals(id TEXT PRIMARY KEY,job TEXT,owner TEXT,artifact TEXT,root TEXT,path TEXT,status TEXT);
            CREATE TABLE IF NOT EXISTS audit(job TEXT,owner TEXT,action TEXT,status TEXT,created DOUBLE PRECISION);
            CREATE TABLE IF NOT EXISTS model_attempts(job TEXT PRIMARY KEY,attempts INTEGER);
            CREATE TABLE IF NOT EXISTS job_budgets(job TEXT PRIMARY KEY,owner TEXT NOT NULL,step_limit INTEGER NOT NULL CHECK(step_limit BETWEEN 1 AND 80));
            CREATE TABLE IF NOT EXISTS eip_calendar_sources(owner TEXT,job TEXT,artifact TEXT,revision TEXT,
                csv_format TEXT NOT NULL DEFAULT 'plain',
                PRIMARY KEY(owner,job,artifact));
            ALTER TABLE eip_calendar_sources ADD COLUMN IF NOT EXISTS csv_format TEXT NOT NULL DEFAULT 'plain';
            CREATE TABLE IF NOT EXISTS tool_receipts(owner TEXT,job TEXT,call_id TEXT,name TEXT,args_hash TEXT,result TEXT,
              PRIMARY KEY(owner,job,call_id));
            CREATE TABLE IF NOT EXISTS eip_sources(owner TEXT NOT NULL,job TEXT NOT NULL,handle TEXT NOT NULL,
              revision TEXT NOT NULL,payload TEXT NOT NULL,PRIMARY KEY(owner,job,handle));
            CREATE TABLE IF NOT EXISTS eip_read_inputs(owner TEXT,job TEXT,handle TEXT,sha TEXT,data BYTEA,
              PRIMARY KEY(owner,job,handle));
            CREATE TABLE IF NOT EXISTS nas_bindings(owner TEXT PRIMARY KEY,account_hash TEXT UNIQUE NOT NULL,
              ciphertext BYTEA NOT NULL,revision TEXT NOT NULL,updated DOUBLE PRECISION NOT NULL,usable BOOLEAN NOT NULL);
            CREATE TABLE IF NOT EXISTS nas_login_limits(owner TEXT PRIMARY KEY,next_at DOUBLE PRECISION NOT NULL,request_token TEXT);
            ALTER TABLE nas_login_limits ADD COLUMN IF NOT EXISTS request_token TEXT;

CREATE TABLE IF NOT EXISTS web_jobs (
                id TEXT PRIMARY KEY,owner TEXT NOT NULL,subject TEXT NOT NULL,chat TEXT NOT NULL,
                request_id TEXT NOT NULL,request_hash TEXT NOT NULL,status TEXT NOT NULL,
                payload TEXT NOT NULL,engine_job TEXT,progress TEXT NOT NULL,created DOUBLE PRECISION NOT NULL,
                UNIQUE(owner,chat,request_id));
ALTER TABLE web_jobs ADD COLUMN IF NOT EXISTS request_aliases TEXT[] NOT NULL DEFAULT '{}';
ALTER TABLE web_jobs ADD COLUMN IF NOT EXISTS kind TEXT NOT NULL DEFAULT 'company';
ALTER TABLE web_jobs ADD COLUMN IF NOT EXISTS document_result TEXT NOT NULL DEFAULT '{}';
ALTER TABLE web_jobs ADD COLUMN IF NOT EXISTS started DOUBLE PRECISION;
ALTER TABLE web_jobs ADD COLUMN IF NOT EXISTS cancel_requested BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE web_jobs ADD COLUMN IF NOT EXISTS chat_revision TEXT NOT NULL DEFAULT '';
CREATE INDEX IF NOT EXISTS web_jobs_owner_created ON web_jobs(owner,created DESC);
CREATE INDEX IF NOT EXISTS web_jobs_owner_started ON web_jobs(owner,started DESC) WHERE started IS NOT NULL;
CREATE INDEX IF NOT EXISTS web_jobs_dispatch ON web_jobs(status,owner,started,created);
