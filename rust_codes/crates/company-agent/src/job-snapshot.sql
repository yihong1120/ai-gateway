WITH selected AS (
                    SELECT id,owner,status,progress,created,engine_job,kind,document_result,error_code FROM web_jobs
                    WHERE owner=$1 AND ($2::text IS NULL OR id=$2)
                    ORDER BY created DESC LIMIT 100
                )
                SELECT w.*,j.result,b.step_limit,COALESCE(m.attempts,0) AS attempts,
                    q.running,q.earlier,
                    COALESCE(f.files,'[]'::json) AS files,
                    COALESCE(f.artifact_history,'[]'::json) AS artifact_history
                FROM selected w
                LEFT JOIN LATERAL (
                    SELECT count(*) FILTER (WHERE a.status='running') AS running,
                           count(*) FILTER (WHERE a.status='queued') AS earlier
                    FROM web_jobs a WHERE w.status='queued' AND a.owner=w.owner
                      AND (a.status='running' OR
                           (a.status='queued' AND (a.created,a.id)<(w.created,w.id)))
                ) q ON true
                LEFT JOIN jobs j ON j.id=w.engine_job AND j.owner=w.owner
                LEFT JOIN job_budgets b ON b.job=j.id AND b.owner=w.owner
                LEFT JOIN model_attempts m ON m.job=j.id
                LEFT JOIN LATERAL (
                    SELECT json_agg(json_build_object(
                        'id',a.id,'name',a.name,'sha256',a.sha,
                        'calendar_preview',c.artifact IS NOT NULL,'lifecycle',a.lifecycle
                    )) FILTER (WHERE a.lifecycle <> 'superseded') AS files,
                    json_agg(json_build_object(
                        'id',a.id,'name',a.name,'sha256',a.sha,
                        'lifecycle',a.lifecycle,'superseded_by',a.superseded_by
                    )) FILTER (WHERE a.lifecycle = 'superseded') AS artifact_history
                    FROM artifacts a LEFT JOIN eip_calendar_sources c
                        ON c.owner=a.owner AND c.job=a.job AND c.artifact=a.id
                    WHERE a.owner=w.owner AND a.job=j.id
                ) f ON true
                ORDER BY w.created DESC
