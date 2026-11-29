WITH RECURSIVE branch AS (
    SELECT m.*, ARRAY[m.id] AS visited FROM chat_message m WHERE m.chat_id=$1 AND m.id=$1||'-'||$2
    UNION ALL
    SELECT p.*, b.visited||p.id FROM branch b JOIN chat_message p
        ON p.chat_id=$1 AND p.id=$1||'-'||b.parent_id WHERE NOT (p.id=ANY(b.visited))
)
SELECT coalesce(data::jsonb,'{}'::jsonb) || jsonb_strip_nulls(jsonb_build_object(
    'id',substr(id,length($1)+2),'role',role,'parentId',parent_id,'timestamp',created_at,
    'content',coalesce(content::jsonb,to_jsonb(''::text)),'done',done,'files',files,'output',output,'contextSummary',context_summary))
FROM branch ORDER BY cardinality(visited) DESC
