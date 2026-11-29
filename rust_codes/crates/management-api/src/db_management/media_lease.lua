-- Renew or revoke exactly one owned media session without a read/write race.
local token_key = redis.call('GET', KEYS[1])
if not token_key or string.sub(token_key,1,14) ~= 'media:session:' then return false end
local raw = redis.call('GET', token_key)
if not raw then redis.call('DEL',KEYS[1]); return false end
local data = cjson.decode(raw)
if data.parent ~= ARGV[1] or data.id ~= ARGV[5] then return false end
if ARGV[2] == 'delete' then
    redis.call('DEL',KEYS[1],token_key)
    redis.call('SREM',KEYS[2],token_key)
    return raw
end
local now = tonumber(ARGV[3])
if data.expires_at <= now then return false end
local ttl = tonumber(ARGV[4])
data.expires_at = now + ttl
local result = cjson.encode(data)
redis.call('SET',token_key,result,'EX',ttl)
redis.call('SET',KEYS[1],token_key,'EX',ttl)
for _,key in ipairs(data.demand_keys) do redis.call('SET',key,'1','EX',ttl) end
return result
