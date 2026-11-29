local se = redis.call('GET',KEYS[5]) or '0'
local ae = redis.call('GET',KEYS[6]) or '0'
if se ~= ARGV[1] or ae ~= ARGV[2] or redis.call('EXISTS',KEYS[4]) == 1
    or (ARGV[7] == 'rotate' and redis.call('EXISTS',KEYS[8]) == 0) then return 0 end
if ARGV[7] == 'rotate' then
    local raw = redis.call('GET',KEYS[7])
    local old = raw and cjson.decode(raw) or nil
    if not old or old.status ~= 'active' or old.username ~= ARGV[8] or old.family ~= ARGV[9]
        or old.session_epoch ~= se then
        redis.call('SET',KEYS[4],'1','EX',ARGV[4])
        redis.call('INCR',KEYS[6])
        return -1
    end
    old.status = 'used'
    local ttl = redis.call('TTL',KEYS[7])
    if ttl > 0 then redis.call('SET',KEYS[7],cjson.encode(old),'EX',ttl) end
end
if ARGV[7] == 'issue' then redis.call('SET',KEYS[8],ARGV[10],'EX',ARGV[4]) else redis.call('EXPIRE',KEYS[8],ARGV[4]) end
redis.call('SET',KEYS[1],ARGV[3],'EX',ARGV[4])
redis.call('SET',KEYS[2],ARGV[5],'EX',ARGV[6])
local record = cjson.decode(ARGV[5])
redis.call('ZADD',KEYS[3],record.exp,KEYS[2])
local ttl = redis.call('TTL',KEYS[3])
if ttl < tonumber(ARGV[6]) then redis.call('EXPIRE',KEYS[3],ARGV[6]) end
return 1
