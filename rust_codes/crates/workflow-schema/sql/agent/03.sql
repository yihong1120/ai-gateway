ALTER TABLE web_jobs ADD COLUMN chat_failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE web_jobs ADD COLUMN chat_next_attempt DOUBLE PRECISION NOT NULL DEFAULT 0;
ALTER TABLE web_jobs ADD COLUMN chat_last_attempt DOUBLE PRECISION;
CREATE INDEX web_jobs_chat_due ON web_jobs(chat_next_attempt,chat_last_attempt,created,id)
  WHERE chat_delivered_version < chat_version AND kind IN ('company','document');
CREATE OR REPLACE FUNCTION bump_web_job_chat_version() RETURNS trigger
  LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
  IF ROW(NEW.status,NEW.progress,NEW.engine_job,NEW.request_aliases,NEW.document_result)
     IS DISTINCT FROM ROW(OLD.status,OLD.progress,OLD.engine_job,OLD.request_aliases,OLD.document_result) THEN
    NEW.chat_version := OLD.chat_version + 1;
  END IF;
  IF NEW.chat_version IS DISTINCT FROM OLD.chat_version THEN
    NEW.chat_failures := 0;
    NEW.chat_next_attempt := 0;
    NEW.chat_last_attempt := NULL;
  END IF;
  RETURN NEW;
END $$;
DROP TRIGGER web_job_chat_changed ON web_jobs;
CREATE TRIGGER web_job_chat_changed BEFORE UPDATE OF status,progress,engine_job,
  request_aliases,document_result,chat_version ON web_jobs
  FOR EACH ROW EXECUTE FUNCTION bump_web_job_chat_version();
