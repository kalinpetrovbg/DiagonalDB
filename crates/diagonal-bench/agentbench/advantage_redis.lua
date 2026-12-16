-- One canonical benchmark command per script. Full journal and receipts,
-- two per-agent conflict projections, and a bounded stream per endpoint.
local db = redis.call
local function words(s)
    local p = {}
    for w in s:gmatch('%S+') do p[#p+1] = w end
    return p
end
local function stream_id(n)
    return tostring(n)..'-0'
end
local function revision(item)
    return item[1]:match('^%d+')
end
local function show(key, start, stop, header, include_revision)
    local rows = {header}
    for _, item in ipairs(db('XRANGE', key, start, stop)) do
        local prefix = include_revision and revision(item)..' ' or ''
        rows[#rows+1] = prefix..item[2][2]
    end
    return table.concat(rows, '|')
end
local function publish(agent, peer, c, body, event, delta)
    local index = 'open:'..agent
    if delta == -1 then
        db('ZREM', index, c[2])
    else
        db('ZADD', index, 0, c[2])
    end
    if delta ~= 0 and db('HINCRBY', 'peer:'..agent, peer, delta) == 0 then
        db('HDEL', 'peer:'..agent, peer)
    end
    local key = 'feed:'..agent
    if db('XLEN', key) == 64 then
        local evicted = db('XRANGE', key, '-', '+', 'COUNT', 1)[1]
        db('HSET', 'floors', agent, revision(evicted))
    end
    db('XADD', key, 'MAXLEN', '=', 64, stream_id(c[1]), 'row', event..' '..body)
end

local line = ARGV[1]
local p = words(line)
local op, actor, verb = p[1], p[2], p[4]
local rev = tonumber(db('GET', 'rev') or '0')
local registered = db('HGET', 'actors', actor)
if op == 'LOG' then
    return show('log', stream_id(p[2]), stream_id(p[3]), 'OK', true)
elseif op == 'REGISTER' then
    if registered then return 'OK '..registered end
elseif op ~= 'TICK' and not registered then
    return 'ERR UNREGISTERED'
end
if op == 'COUNT' then
    return 'OK '..rev..' '..db('ZCARD', 'open:'..actor)..' '..db('HLEN', 'peer:'..actor)
elseif op == 'READ' then
    local rows = {'OK '..rev..' '..db('HLEN', 'peer:'..actor)}
    for _, id in ipairs(db('ZRANGE', 'open:'..actor, 0, -1)) do
        rows[#rows+1] = db('HGET', 'tasks', id)
    end
    return table.concat(rows, '|')
elseif op == 'WATCH' then
    local cursor = tonumber(p[3])
    if cursor > rev or cursor < tonumber(db('HGET', 'floors', actor) or '0') then
        return 'ERR RESYNC'
    end
    return show('feed:'..actor, '('..stream_id(cursor), '+', 'OK '..rev, false)
elseif op == 'GET' then
    local row = db('HGET', 'tasks', p[3])
    if row then
        local c = words(row)
        if c[3] == actor or c[4] == actor then return row end
    end
    return 'ERR NOT_FOUND'
end

local c, token
local was_open = false
if op == 'TICK' then
    local id = db('ZRANGEBYSCORE', 'deadlines', '-inf', actor, 'LIMIT', 0, 1)[1]
    if not id then return 'OK' end
    c = words(db('HGET', 'tasks', id))
    c[9], c[10] = 'OVERDUE', 'DEADLINE'
    line = 'DUE '..id..' '..actor
elseif op == 'EDIT' then
    token = actor..':'..p[3]
    local receipt = db('HGET', 'receipts', token)
    if receipt then
        local id = stream_id(receipt)
        local old = db('XRANGE', 'log', id, id)[1][2][2]
        return old == line and 'OK '..receipt or 'ERR KEY_REUSE'
    end
    local old = db('HGET', 'tasks', p[5])
    if verb == 'EXPECT' then
        if p[6] == actor or db('HEXISTS', 'actors', p[6]) == 0 then return 'ERR EXECUTOR' end
        if old then return 'ERR ID_IN_USE' end
        c = {'', p[5], actor, p[6], p[7], 'MISSING', p[8], 'exact-v1', 'PENDING', '-'}
    else
        if not old then return 'ERR NOT_FOUND' end
        c = words(old)
        if actor ~= c[3] and actor ~= c[4] then return 'ERR NOT_FOUND' end
        if (verb == 'WITHDRAW') ~= (actor == c[3]) then return 'ERR ACCESS' end
        if c[9] == 'WITHDRAWN' then return 'ERR WITHDRAWN' end
        was_open = c[9] == 'MISMATCHED' or c[9] == 'OVERDUE'
        if verb == 'WITHDRAW' then
            c[9], c[10] = 'WITHDRAWN', '-'
        else
            if verb == 'REPORT' then
                if c[6] ~= 'MISSING' then return 'ERR STALE' end
                c[6] = p[6]
            elseif verb == 'CORRECT' then
                if c[6] == 'MISSING' or p[6] ~= c[1] then return 'ERR STALE' end
                c[6] = p[7]
            else
                return 'ERR SYNTAX'
            end
            c[9], c[10] = 'MISMATCHED', 'VALUE'
            if c[5] == c[6] then
                c[9], c[10] = 'RESOLVED', '-'
            elseif c[6] == 'FAILED' or c[6] == 'UNKNOWN' then
                c[10] = c[6]
            elseif c[5]:match('^[^:]+') ~= c[6]:match('^[^:]+') then
                c[10] = 'TYPE'
            end
        end
    end
elseif op ~= 'REGISTER' then
    return 'ERR SYNTAX'
end

rev = db('INCR', 'rev')
db('XADD', 'log', stream_id(rev), 'cmd', line)
if op == 'REGISTER' then db('HSET', 'actors', actor, rev) end
if token then db('HSET', 'receipts', token, rev) end
if c then
    c[1] = tostring(rev)
    local body = table.concat(c, ' ')
    db('HSET', 'tasks', c[2], body)
    if c[7] ~= '-' then
        if c[9] == 'PENDING' then
            db('ZADD', 'deadlines', c[7], c[2])
        else
            db('ZREM', 'deadlines', c[2])
        end
    end
    local event
    if c[9] == 'OVERDUE' then
        event = 'OVERDUE'
    elseif c[9] == 'MISMATCHED' then
        event = was_open and 'CHANGED' or 'OPENED'
    elseif was_open then
        event = 'RESOLVED'
    end
    if event then
        local delta = event == 'RESOLVED' and -1 or (was_open and 0 or 1)
        publish(c[3], c[4], c, body, event, delta)
        publish(c[4], c[3], c, body, event, delta)
        db('PUBLISH', 'ab_events', rev..' '..c[3]..' '..c[4])
    end
end
return op == 'TICK' and 'OK' or 'OK '..rev
