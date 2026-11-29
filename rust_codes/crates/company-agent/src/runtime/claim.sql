w.kind='company' AND (
 (w.engine_job IS NULL AND (__TEXT_JOB__))
 OR (w.payload::jsonb->>'operation'='resume' AND EXISTS (
   SELECT 1 FROM rust_agent_chat_v1 c WHERE c.owner=w.owner AND c.job=w.engine_job
 ))
)
