local raw = redis.call('GET',KEYS[1])
if not raw then return 0 end
local record = cjson.decode(raw)
if (redis.call('GET',record.skey) or '0') ~= record.session_epoch
    or (redis.call('GET',record.akey) or '0') ~= record.access_epoch
    or redis.call('EXISTS',record.fkey) == 1 then return 1 end
return 0
