-- Match the WebUI message branch accepted by the delegated checkpoint importer.
CASE WHEN jsonb_typeof(COALESCE(w.payload::jsonb->'conversation','[]'::jsonb))='array' THEN
  (SELECT count(*)<=150
     AND count(m->>'id')=count(DISTINCT m->>'id')
     AND COALESCE(bool_and(COALESCE(m->>'role' IN ('user','assistant')
       AND jsonb_typeof(m->'content')='string'
       AND (m->>'id' IS NULL OR jsonb_typeof(m->'id')='string'),false)),true)
   FROM jsonb_array_elements(COALESCE(w.payload::jsonb->'conversation','[]'::jsonb)) m)
ELSE false END
