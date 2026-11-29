-- The `hc` table scripts see. Every call is the API method of the same name
-- (`hc.call`); the wrappers are made from the method table, so they cannot drift.
local raw = ...
local hc = { null = raw.null, on = raw.on, sleep = raw.sleep, json = raw.json }

-- A core error: `kind`, `message`, `hint` and `code`, as the CLI prints them.
local Error = {}
Error.__index = Error
Error.__tostring = function(e)
    if e.hint ~= nil and e.hint ~= "" then
        return e.kind .. ": " .. e.message .. " (" .. e.hint .. ")"
    end
    return e.kind .. ": " .. e.message
end
hc.Error = Error

local function check(result, err, ...)
    if err ~= nil then
        error(setmetatable(err, Error))
    end
    return result, ...
end

--- A table that is sent as a JSON array even when empty.
function hc.array(t)
    return setmetatable(t or {}, raw.array_mt)
end

--- Whether `want` (a value, a table of wanted fields, or a predicate) holds for `got`.
local function same(want, got)
    if type(want) == "function" then
        return want(got) and true or false
    end
    if type(want) == "table" then
        if type(got) ~= "table" then
            return false
        end
        for k, v in pairs(want) do
            if not same(v, got[k]) then
                return false
            end
        end
        return true
    end
    return want == got
end

--- Whether an event matches a filter: every field of the filter is a field of
--- the event (`kind`, `terminal`, `machine`, `seq`) or else of its `data`.
--- A filter may also be a function of the event.
function hc.match(filter, event)
    if filter == nil then
        return true
    end
    if type(filter) == "function" then
        return filter(event) and true or false
    end
    for k, want in pairs(filter) do
        local got = event[k]
        if got == nil and type(event.data) == "table" then
            got = event.data[k]
        end
        if not same(want, got) then
            return false
        end
    end
    return true
end

local Stream = {}
Stream.__index = Stream

--- A filter whose `terminal` is a name (or any form the core accepts) with
--- it as the address events carry, so it matches what it names.
local function resolved(filter)
    if type(filter) ~= "table" or type(filter.terminal) ~= "string" then
        return filter
    end
    local ok, t = pcall(hc.call, "terminal.get", { terminal = filter.terminal })
    if not ok or type(t) ~= "table" or type(t.address) ~= "string" or t.address == filter.terminal then
        return filter
    end
    local copy = {}
    for k, v in pairs(filter) do
        copy[k] = v
    end
    copy.terminal = t.address
    return copy
end

--- The next event matching this stream's filter and `filter`, or nil and why: "missed"
--- (it fell behind; the third value is the `missed` event with a fresh snapshot),
--- "timeout" (after `timeout` seconds) or "closed" (the core went away).
function Stream:wait(filter, timeout)
    if timeout ~= nil and (type(timeout) ~= "number" or timeout ~= timeout or math.abs(timeout) == math.huge) then
        error("timeout must be a finite number of seconds", 2)
    end
    local deadline = timeout and raw.now() + timeout
    filter = resolved(filter)
    while true do
        local left = deadline and math.max(0, deadline - raw.now())
        local event, why = self.sub:recv(left)
        if event == nil then
            return nil, why
        end
        event.kind = event.type
        -- Falling behind concerns the whole stream, whatever it selects: events it
        -- wanted may be gone. A wait for something else ends with it as the reason.
        if event.kind == "missed" then
            if filter == nil or hc.match(filter, event) then
                return event
            end
            return nil, "missed", event
        end
        if hc.match(self.filter, event) and hc.match(filter, event) then
            return event
        end
        -- Events that keep coming must not hold a wait past its deadline.
        if deadline and raw.now() >= deadline then
            return nil, "timeout"
        end
    end
end

function Stream:next(timeout)
    return self:wait(nil, timeout)
end

function Stream:close()
    self.sub:close()
end

-- `for event in stream do`: until the core goes away.
Stream.__call = function(self)
    return (self:next())
end

local function subscribe(params, filter)
    local sub, snapshot = check(raw.subscribe(params or {}))
    return setmetatable({ sub = sub, snapshot = snapshot, filter = filter }, Stream)
end

--- One API call: its result, or a raised `hc.Error`. `events.subscribe`
--- returns a stream (its result is `stream.snapshot`).
function hc.call(method, params)
    if method == "events.subscribe" then
        return subscribe(params)
    end
    return check(raw.call(method, params))
end

for _, name in ipairs(raw.methods) do
    local call = function(params)
        return hc.call(name, params)
    end
    local space, leaf = name:match("^([^.]+)%.(.+)$")
    if space then
        hc[space] = hc[space] or {}
        hc[space][leaf] = call
    else
        hc[name] = call
    end
end
for alias, name in pairs(raw.aliases) do
    hc[alias] = function(params)
        return hc.call(name, params)
    end
end

--- Live events matching `filter`, from now on. Subscribe before doing what
--- you wait for, or it may happen before you listen.
hc.events = hc.events or {}
setmetatable(hc.events, {
    __call = function(_, filter)
        local params = {}
        filter = resolved(filter)
        if type(filter) == "table" and type(filter.terminal) == "string" then
            params.terminal = filter.terminal
        end
        return subscribe(params, filter)
    end,
})

--- The first event matching `filter` within `timeout` seconds (nil: forever),
--- or nil and why not.
function hc.wait_event(filter, timeout)
    local stream = hc.events(filter)
    local event, why, missed = stream:wait(filter, timeout)
    stream:close()
    return event, why, missed
end

-- Runs the script; returns nothing, or the error's kind, message and hint.
local function run(main, ...)
    local ok, err = xpcall(main, function(e)
        if getmetatable(e) == Error then
            return e
        end
        return { kind = "script", message = raw.traceback(tostring(e)), hint = "" }
    end, ...)
    if not ok then
        return err.kind, err.message, err.hint
    end
end

return hc, run
