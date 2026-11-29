-- New artifacts and source-preserving CAD corrections supported by the delegated native graph.
w.payload::jsonb->>'instruction' ~* '\.(docx|xlsx|pptx|txt|md|csv|dxf)\M'
AND w.payload::jsonb->>'instruction' ~* '(另交|補交|另製|輸出|匯出|產[生製出]|生成|另存|建立|製作|製成|交付|新增|create|generat|deliver|export|write|produce|edit_spreadsheet|edit_cad_text|edit_text_run)'
AND w.payload::jsonb->>'instruction' !~* 'revise_artifact'
AND (w.payload::jsonb->>'instruction' !~* '(edit_spreadsheet|原簿|原工作簿|原活頁簿|原始活頁簿|保留原表|保留原檔|原檔修訂|preserve the original|edit the existing|revise the existing)'
 OR w.payload::jsonb->>'instruction' ~* 'edit_text_run'
 OR (jsonb_typeof(w.payload::jsonb->'mounted_roots')='object' AND w.payload::jsonb->'mounted_roots'<>'{}'::jsonb)
 OR w.payload::jsonb->'manifest'<>'[]'::jsonb OR COALESCE(w.payload::jsonb->'references','[]'::jsonb)<>'[]'::jsonb
 OR COALESCE(w.payload::jsonb->'nas_binding_revisions','[]'::jsonb)<>'[]'::jsonb OR w.payload::jsonb->>'nas_binding_revision' IS NOT NULL)
