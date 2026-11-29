local raw = redis.call('GET',KEYS[1])
if not raw then return false end
local record = cjson.decode(raw)
if record.status ~= 'active' or record.username ~= ARGV[1] or record.family ~= ARGV[2]
    or record.session_epoch ~= (redis.call('GET',KEYS[3]) or '0')
    or redis.call('EXISTS',KEYS[2]) == 1 then return false end
return raw
