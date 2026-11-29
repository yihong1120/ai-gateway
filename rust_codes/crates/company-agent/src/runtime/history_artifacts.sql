SELECT COALESCE(jsonb_agg(jsonb_build_object('path',a.id || lower(substring(a.name from '(\.[^.]+)$')), 'display_name',a.name) ORDER BY a.id), '[]'::jsonb) AS inputs,
 COALESCE(bool_and(a.id ~ '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
 AND a.sha ~ '^[a-f0-9]{64}$' AND a.name ~* '\.(docx|pptx|xlsx|pdf|dwg|dxf|txt|md|csv|png|jpe?g)$'
 AND a.name !~ '[/\\[:cntrl:]]' AND length(a.name)<=255 AND octet_length(a.data) BETWEEN 1 AND 20000000),true)
 AND count(*)<=20 AND COALESCE(sum(octet_length(a.data)),0)<=50000000 AS valid
FROM artifacts a WHERE a.owner=prior.owner AND a.job=prior.engine_job
