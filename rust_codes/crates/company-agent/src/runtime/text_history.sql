SELECT ref.ord, prior.id, prior.engine_job,((prior.payload::jsonb->'manifest') || items.inputs) AS manifest, COALESCE(out.result::jsonb->'web_sources','[]'::jsonb) AS web_sources, out.result::jsonb->>'answer' AS answer,
       COALESCE(prior.id IS NOT NULL
         AND prior.status IN ('done','partial','error','needs_input','blocked','cancelled','interrupted')
         AND (__PRIOR_MANIFEST__)
         AND (prior.engine_job IS NULL OR (
           out.id IS NOT NULL AND jsonb_typeof(out.result::jsonb)='object'
           AND (__WEB_SOURCES__)
           AND (NOT (out.result::jsonb ? 'answer') OR jsonb_typeof(out.result::jsonb->'answer')='string')
           AND items.valid
         )), false) AS valid
FROM jsonb_array_elements_text(
  CASE WHEN jsonb_typeof(w.payload::jsonb->'references')='array' THEN w.payload::jsonb->'references'
       ELSE '[]'::jsonb END
) WITH ORDINALITY ref(id,ord)
LEFT JOIN web_jobs prior ON prior.id=ref.id AND prior.owner=w.owner AND prior.subject=w.subject
                       AND prior.chat=w.chat AND prior.kind='company'
LEFT JOIN jobs out ON out.owner=w.owner AND out.id=prior.engine_job

CROSS JOIN LATERAL (__HISTORY_ARTIFACTS__) items
