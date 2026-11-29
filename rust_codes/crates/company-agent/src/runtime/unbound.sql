COALESCE(w.payload::jsonb->'nas_binding_revisions','[]'::jsonb)='[]'::jsonb
AND w.payload::jsonb->>'nas_binding_revision' IS NULL AND w.payload::jsonb->>'eip_binding_revision' IS NULL
