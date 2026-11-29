ALTER TABLE web_jobs ADD COLUMN error_code TEXT;
CREATE OR REPLACE FUNCTION bump_web_job_chat_version() RETURNS trigger
  LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
  IF ROW(NEW.status,NEW.progress,NEW.engine_job,NEW.request_aliases,NEW.document_result,NEW.error_code)
     IS DISTINCT FROM ROW(OLD.status,OLD.progress,OLD.engine_job,OLD.request_aliases,OLD.document_result,OLD.error_code) THEN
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
  request_aliases,document_result,chat_version,error_code ON web_jobs
  FOR EACH ROW EXECUTE FUNCTION bump_web_job_chat_version();
