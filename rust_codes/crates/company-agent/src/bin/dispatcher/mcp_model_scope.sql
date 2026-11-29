-- A confirmed operation may outlive its interactive workspace. Its grant, owner,
-- subject, source revision and selected operation still have to match at payment.
SELECT s.snapshot::jsonb ->> 'eip_generation'
FROM web_jobs w
JOIN mcp_operations o ON o.id=w.request_id AND o.web_job=w.id AND o.owner=w.owner
JOIN mcp_workspaces s ON s.id=o.workspace AND s.owner=o.owner AND s.subject=w.subject AND s.client=o.client
JOIN mcp_grants g ON g.owner=s.owner AND g.client=s.client AND g.revision=s.grant_revision
WHERE w.id=$1 AND w.owner=$2 AND w.subject=$3 AND w.kind='mcp_analysis' AND w.status='running'
  AND NOT w.cancel_requested AND w.engine_job=w.id AND g.enabled
  AND g.updated + 30*86400 > extract(epoch FROM clock_timestamp())
  AND o.client=ANY($4) AND w.chat='mcp:' || o.client
  AND w.payload::jsonb ->> 'operation'='mcp_analysis'
  AND w.payload::jsonb ->> 'workspace'=s.id AND w.payload::jsonb ->> 'mcp_client'=o.client
  AND (w.payload::jsonb - ARRAY['operation','workspace','mcp_client','nas_binding_revisions','eip_binding_revision'])=o.payload::jsonb
  AND w.payload::jsonb ->> 'eip_binding_revision'=s.snapshot::jsonb ->> 'eip_generation'
  AND w.payload::jsonb -> 'nas_binding_revisions'=s.snapshot::jsonb -> 'nas_revisions'
FOR SHARE OF w,o,s,g
