CASE WHEN jsonb_typeof(__MANIFEST__)='array' THEN (
 jsonb_array_length(__MANIFEST__)<=20 AND NOT EXISTS (
 SELECT FROM jsonb_array_elements(__MANIFEST__) WITH ORDINALITY f(item,i)
 WHERE jsonb_typeof(item)<>'object' OR jsonb_typeof(item->'path') IS DISTINCT FROM 'string'
 OR jsonb_typeof(item->'display_name') IS DISTINCT FROM 'string'
 OR length(item->>'display_name') NOT BETWEEN 1 AND 255
 OR (item->>'display_name') ~ '[[:cntrl:]/\\]'
 OR (item->>'path') !~ ('^input_'||i||'\.(txt|md|csv|docx|pptx|xlsx|pdf|dwg|dxf|png|jpe?g)$')
 OR lower(regexp_replace(item->>'display_name','^.*\.', '')) <> split_part(item->>'path','.',2)
 )) ELSE false END
