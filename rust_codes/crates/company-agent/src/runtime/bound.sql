-- Accept legacy singleton NAS pins and explicitly pinned multi-binding jobs.
CASE WHEN jsonb_typeof(COALESCE(w.payload::jsonb->'nas_binding_revisions','[]'::jsonb))='array' THEN
  jsonb_array_length(COALESCE(w.payload::jsonb->'nas_binding_revisions','[]'::jsonb)) <= 16
  AND (SELECT count(*)=count(DISTINCT left(r #>> '{}',8)) AND COALESCE(bool_and(jsonb_typeof(r)='string' AND (r #>> '{}') ~ '^[0-9a-f]{32}$'), true)
       FROM jsonb_array_elements(COALESCE(w.payload::jsonb->'nas_binding_revisions','[]'::jsonb)) r)
  AND (w.payload::jsonb->>'nas_binding_revision' IS NULL OR
       (w.payload::jsonb->>'nas_binding_revision' ~ '^[0-9a-f]{32}$'
        AND (COALESCE(w.payload::jsonb->'nas_binding_revisions','[]'::jsonb)='[]'::jsonb
          OR w.payload::jsonb->'nas_binding_revisions'=jsonb_build_array(w.payload::jsonb->'nas_binding_revision'))))
  AND (w.payload::jsonb->>'eip_binding_revision' IS NULL OR (jsonb_typeof(w.payload::jsonb->'eip_binding_revision')='string'
       AND w.payload::jsonb->>'eip_binding_revision' ~ '^[A-Za-z0-9_-]{1,128}$'))
ELSE false END
