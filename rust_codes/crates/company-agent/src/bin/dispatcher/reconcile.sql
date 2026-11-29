UPDATE web_jobs w
SET status=j.status, progress='執行已結束，請查看結果與限制',
    payload=(w.payload::jsonb-'conversation')::text, error_code=NULL
FROM jobs j
WHERE w.kind='company' AND w.status IN ('running','interrupted') AND NOT w.cancel_requested
  AND j.id=w.engine_job AND j.owner=w.owner AND j.result::jsonb->>'graph_version'='31'
  AND (
    (j.status IN ('done','needs_input','blocked') AND j.result::jsonb->'resumable'='false'::jsonb
     AND jsonb_typeof(j.result::jsonb->'answer')='string')
    OR
    (j.status='awaiting_approval' AND w.payload::jsonb->>'operation'='run'
     AND j.result::jsonb->'resumable'='true'::jsonb AND
     CASE WHEN jsonb_typeof(j.result::jsonb->'proposals')='array'
          THEN jsonb_array_length(j.result::jsonb->'proposals')>0 ELSE false END)
  )
