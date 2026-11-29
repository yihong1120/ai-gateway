WITH due AS (
    SELECT id,owner,chat,request_id,request_aliases,chat_version AS revision,
           created,chat_last_attempt,
           row_number() OVER(PARTITION BY owner ORDER BY chat_last_attempt NULLS FIRST,created,id) AS turn
    FROM web_jobs
    WHERE chat_delivered_version<chat_version AND kind IN ('company','document')
      AND chat_next_attempt<=extract(epoch from clock_timestamp())
)
SELECT * FROM due ORDER BY turn,chat_last_attempt NULLS FIRST,created,id LIMIT 32
