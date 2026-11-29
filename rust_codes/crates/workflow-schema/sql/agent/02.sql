ALTER TABLE web_jobs ADD COLUMN chat_version BIGINT NOT NULL DEFAULT 1;
ALTER TABLE web_jobs ADD COLUMN chat_delivered_version BIGINT NOT NULL DEFAULT 0;
CREATE INDEX web_jobs_chat_pending ON web_jobs(created,id)
  WHERE chat_delivered_version < chat_version AND kind IN ('company','document');
CREATE INDEX web_jobs_engine ON web_jobs(engine_job,owner);
CREATE FUNCTION bump_web_job_chat_version() RETURNS trigger LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
  IF ROW(NEW.status,NEW.progress,NEW.engine_job,NEW.request_aliases,NEW.document_result)
     IS DISTINCT FROM ROW(OLD.status,OLD.progress,OLD.engine_job,OLD.request_aliases,OLD.document_result) THEN
    NEW.chat_version := OLD.chat_version + 1;
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER web_job_chat_changed BEFORE UPDATE OF status,progress,engine_job,request_aliases,document_result
  ON web_jobs FOR EACH ROW EXECUTE FUNCTION bump_web_job_chat_version();
CREATE FUNCTION notify_web_job_result() RETURNS trigger LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
  IF NEW.result IS DISTINCT FROM OLD.result THEN
    UPDATE web_jobs SET chat_version=chat_version+1 WHERE engine_job=NEW.id AND owner=NEW.owner;
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER job_result_changed AFTER UPDATE OF result ON jobs
  FOR EACH ROW EXECUTE FUNCTION notify_web_job_result();
-- Adopt the previous content hash once, without replaying results that
-- were already delivered. Future polling uses only the indexed version.
WITH delivered AS (
  SELECT w.id FROM web_jobs w LEFT JOIN jobs j ON j.id=w.engine_job AND j.owner=w.owner
  WHERE w.chat_revision=md5(jsonb_build_array(w.status,w.progress,w.engine_job,
    w.request_aliases,j.result,w.document_result)::text)
) UPDATE web_jobs w SET chat_delivered_version=w.chat_version
  FROM delivered d WHERE d.id=w.id;
