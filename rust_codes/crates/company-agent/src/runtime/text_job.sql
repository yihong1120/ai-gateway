w.payload::jsonb->>'operation'='run'
AND (__CURRENT_MANIFEST__)
AND jsonb_typeof(COALESCE(w.payload::jsonb->'references','[]'::jsonb))='array'
AND NOT EXISTS (SELECT FROM (__TEXT_HISTORY__) h WHERE NOT h.valid)
AND (__PINNED_BINDINGS__)
AND jsonb_typeof(w.payload::jsonb->'instruction')='string'
AND length(w.payload::jsonb->>'instruction') BETWEEN 1 AND 9900
AND (__FILE_INSTRUCTION__)
