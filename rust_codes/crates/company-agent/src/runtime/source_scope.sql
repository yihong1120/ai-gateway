COALESCE(w.payload::jsonb->'nas_binding_revisions','[]'::jsonb)<>'[]'::jsonb
OR w.payload::jsonb->>'nas_binding_revision' IS NOT NULL OR w.payload::jsonb->>'eip_binding_revision' IS NOT NULL
OR (jsonb_typeof(w.payload::jsonb->'mounted_roots')='object' AND w.payload::jsonb->'mounted_roots'<>'{}'::jsonb)
OR COALESCE(w.payload::jsonb->'manifest','[]'::jsonb)<>'[]'::jsonb
OR COALESCE(w.payload::jsonb->'references','[]'::jsonb)<>'[]'::jsonb
