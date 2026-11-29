SELECT DISTINCT ON (requested.url) requested.url,
    left(item->>'content', 720)
FROM tool_receipts r
CROSS JOIN LATERAL jsonb_array_elements(
    CASE WHEN jsonb_typeof(r.result::jsonb->'results')='array'
    THEN r.result::jsonb->'results' ELSE '[]'::jsonb END
) AS item
JOIN unnest($1::text[], $2::text[], $3::text[]) AS requested(url, receipt, retrieved_at)
    ON requested.url=item->>'url' AND requested.receipt=r.name
WHERE r.owner=$4 AND r.job=$5 AND r.name IN ('search_web', 'fetch_url')
    AND jsonb_typeof(item->'content')='string'
    AND btrim(item->>'content')<>''
ORDER BY requested.url, (item->>'retrieved_at'=requested.retrieved_at) DESC NULLS LAST,
    item->>'retrieved_at' DESC NULLS LAST, r.call_id DESC
