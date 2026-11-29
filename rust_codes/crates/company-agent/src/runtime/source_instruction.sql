-- A file may be the subject of a question without an imperative such as "read".
w.payload::jsonb->>'instruction' ~* '(讀|查|檢視|比對|摘要|分析|整理|搜尋|擷取|列出|解釋|說明|概述|總結|read|inspect|review|summari[sz]e|search|compare|extract|explain|describe)'
OR w.payload::jsonb->>'instruction' ~* '(內容|內文|重點|主旨|大意|裡面|裏面)[[:space:]]*(是|有|在|包含)?[[:space:]]*(什麼|甚麼|啥|哪些|如何)|有何(內容|重點)|[講說寫][了的]?(些)?(什麼|甚麼|啥)|包含哪|提到哪|(內容|內文|重點|主旨|大意)[[:space:]？?。.!！]*$'
OR w.payload::jsonb->>'instruction' ~* '\mwhat(''s|’s| is| are)[[:space:]]+(in|inside|the (contents?|subject|main points?))\M|\mwhat\M.+\m(about|say|contain|cover)(s)?\M'
