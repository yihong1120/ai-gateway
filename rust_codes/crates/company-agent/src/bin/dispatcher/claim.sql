WITH active AS (
  -- This dispatcher holds the schema's worker lease. Keep active tasks in scope
  -- through cancellation and cleanup, even if their DB status has already changed.
  SELECT * FROM unnest($2::text[], $3::text[], $4::boolean[]) a(id,owner,concurrent_read)
), next AS (
  SELECT w.id, scope.concurrent_read
  FROM web_jobs w
  CROSS JOIN LATERAL (SELECT (__CONCURRENT_READ__) IS TRUE AS concurrent_read) scope
  WHERE w.status='queued' AND NOT w.cancel_requested AND w.kind=ANY($1)
    AND (__ELIGIBLE__)
    AND (SELECT count(*) < 2 AND coalesce(bool_and(
           a.id<>w.id AND a.concurrent_read AND scope.concurrent_read), true)
         FROM active a WHERE a.owner=w.owner)
    -- An unknown runner (including a legacy job) always owns its account exclusively.
    AND NOT EXISTS (SELECT FROM web_jobs busy WHERE busy.owner=w.owner AND busy.status='running'
                    AND NOT EXISTS (SELECT FROM active a WHERE a.id=busy.id))
    AND NOT EXISTS (SELECT 1 FROM web_jobs earlier WHERE earlier.owner=w.owner AND earlier.status='queued'
                    AND (earlier.created,earlier.id)<(w.created,w.id))
  ORDER BY COALESCE((SELECT MAX(prior.started) FROM web_jobs prior WHERE prior.owner=w.owner),0),w.created,w.id
  LIMIT 1 FOR UPDATE OF w SKIP LOCKED
)
UPDATE web_jobs w SET status='running',progress='正在執行',started=extract(epoch from clock_timestamp())
FROM next WHERE w.id=next.id RETURNING w.id,w.owner,w.kind,next.concurrent_read,(__NATIVE__) AS native
