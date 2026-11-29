w.kind='company' AND w.engine_job IS NULL AND w.payload::jsonb->>'operation'='run'
AND w.payload::jsonb->>'decision' IS NULL
AND (w.payload::jsonb->>'nas_binding_revision' IS NOT NULL
     OR coalesce(w.payload::jsonb->'nas_binding_revisions','[]'::jsonb)<>'[]'::jsonb
     OR coalesce(w.payload::jsonb->'manifest','[]'::jsonb)<>'[]'::jsonb
     OR (jsonb_typeof(w.payload::jsonb->'mounted_roots')='object'
         AND w.payload::jsonb->'mounted_roots'<>'{}'::jsonb))
-- Only a standalone content question or a direct read command for a single file.
AND btrim(w.payload::jsonb->>'instruction') ~* $question$(?x)^(
     __PATH__ [[:space:]]* 的? [[:space:]]*
       (內容|內文|重點|主旨|大意|裡面|裏面) [[:space:]]* (是|有|包含)? [[:space:]]* (什麼|甚麼|啥|哪些)?
   | (請[[:space:]]*)? (幫我[[:space:]]*)? (讀取|閱讀|讀|檢視|查閱|摘要|概述|總結|說明)
       [[:space:]]* __PATH__
   | (please[[:space:]]+)? (read|inspect|review|summari[sz]e|describe|explain) [[:space:]]+ __PATH__
   | what('s|’s|[[:space:]]+is) [[:space:]]+ (in|inside) [[:space:]]+ __PATH__
   | what [[:space:]]+ does [[:space:]]+ __PATH__ [[:space:]]+ (say|contain|cover)
   ) [[:space:]]* [。？?！!.]? $ $question$
AND w.payload::jsonb->>'instruction' !~* '__SUFFIX__.*__SUFFIX__'
AND NOT (__WRITE_REQUEST__)
-- A prefix inside an unquoted path can also be a request for another workflow.
AND w.payload::jsonb->>'instruction' !~* '(再幫|然後|接著|另外|順便|並且|並|同時|根據|參照|EIP|公文|行事曆|行程|日曆|外部工具|網路|上網|視覺|圖片|影像|寄|發送|傳送|上傳|發布|發佈|核[准可]|提案|存[入到檔]|\m(and|then|also)\M|e-?mail|send|upload|publish|approv|calendar|web search|image|vision|external|\.(jpe?g|png|gif|webp))'
