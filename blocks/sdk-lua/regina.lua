-- Regina Custom Blocks Lua SDK & persistent VM runtime (`regina-block/1`).
--
-- Usage (driven by blocks/sdk-lua/host.ts over NDJSON stdio):
--   luajit blocks/sdk-lua/regina.lua <block1.lua> [block2.lua ...]

local script_dir = debug.getinfo(1, "S").source:sub(2):match("^(.*)[/\\]") or "."
package.path = script_dir .. "/?.lua;" .. package.path
local json = require("json")

-- Global `regina` SDK namespace exposed to every Lua block file.
local block_types = {}
local block_type_order = {}
local instances = {}
local current_commands = nil

local function push_cmd(cmd)
  if current_commands then
    current_commands[#current_commands + 1] = cmd
  end
end

local regina = {}

function regina.array(t)
  return json.array(t or {})
end

--- Declare a custom block type.
--- Example:
---   local Board = regina.block_type{ name = "agents", title = "Agents", paradigms = { "tui", "gui" } }
---   Board.on["terminal.status"] = function(self, ev) ... end
---   Board.keys = { j = function(self) ... end }
---   function Board:draw(frame) ... end
function regina.block_type(spec)
  assert(type(spec) == "table" and type(spec.name) == "string", "regina.block_type requires { name = '...' }")
  local cls = {
    name = spec.name,
    title = spec.title or spec.name,
    description = spec.description or "",
    icon = spec.icon,
    paradigms = spec.paradigms or { "tui" },
    default_paradigm = spec.default_paradigm,
    on = {},
    keys = {},
    key_docs = spec.key_docs or {},
    methods = {},
    events = spec.events or {},
  }
  cls.__index = cls
  if not block_types[cls.name] then
    block_type_order[#block_type_order + 1] = cls.name
  end
  block_types[cls.name] = cls
  return cls
end

--- Target another block instance for cross-block interaction.
--- Example: regina.block(id):input("continue\n")
function regina.block(target_id)
  return {
    input = function(_, text)
      push_cmd({ op = "block.input", target = tostring(target_id), text = tostring(text) })
    end,
    call = function(_, method, params)
      push_cmd({
        op = "block.call",
        target = tostring(target_id),
        method = tostring(method),
        params = params or {},
      })
    end,
  }
end

--- Target a Regina terminal session.
function regina.terminal(term_id)
  return {
    send = function(_, text, enter)
      push_cmd({
        op = "terminal.send",
        terminal = tostring(term_id),
        text = tostring(text),
        enter = enter == true,
      })
    end,
  }
end

--- Emit a custom event to other subscribed blocks.
function regina.emit(event_name, data)
  push_cmd({ op = "block.emit", event = tostring(event_name), data = data or {} })
end

_G.regina = regina

-- FrameBuilder for `Block:draw(frame)`
local function new_frame_builder(cols, rows, focused)
  local fb = {
    cols = cols or 80,
    rows = rows or 24,
    focused = focused ~= false,
    _lines = json.array({}),
    _prompt = nil,
    _status = nil,
    _cursor = nil,
  }
  function fb:line(text, style)
    if type(style) == "table" then
      local sp = { text = tostring(text or "") }
      for k, v in pairs(style) do sp[k] = v end
      self._lines[#self._lines + 1] = { spans = json.array({ sp }) }
    else
      self._lines[#self._lines + 1] = { text = tostring(text or "") }
    end
    return self
  end
  function fb:spans(list)
    self._lines[#self._lines + 1] = { spans = json.array(list) }
    return self
  end
  function fb:blank()
    self._lines[#self._lines + 1] = { text = "" }
    return self
  end
  function fb:divider(ch)
    local c = ch or "-"
    self._lines[#self._lines + 1] = {
      spans = json.array({ { text = string.rep(c, math.max(1, self.cols)), dim = true } }),
    }
    return self
  end
  function fb:prompt(label, value, placeholder)
    self._prompt = { label = tostring(label), value = tostring(value or ""), placeholder = placeholder }
    return self
  end
  function fb:status_bar(text)
    self._status = tostring(text or "")
    return self
  end
  function fb:cursor(row, col, visible)
    self._cursor = { row = row, col = col, visible = visible ~= false }
    return self
  end
  function fb:build()
    local out = {
      cols = self.cols,
      rows = self.rows,
      lines = self._lines,
    }
    if self._prompt then out.prompt = self._prompt end
    if self._status then out.status_bar = self._status end
    if self._cursor then out.cursor = self._cursor end
    return out
  end
  return fb
end

local function make_instance(cls, id, paradigm, title, state)
  local inst = {
    id = id,
    type = cls.name,
    paradigm = paradigm or cls.default_paradigm or cls.paradigms[1] or "tui",
    title = title or cls.title,
    state = type(state) == "table" and state or {},
  }
  function inst:input(text)
    push_cmd({ op = "block.input", target = self.id, text = tostring(text) })
  end
  function inst:set_title(t)
    self.title = tostring(t)
  end
  return setmetatable(inst, { __index = cls })
end

local function build_manifest()
  local types = json.array({})
  for _, name in ipairs(block_type_order) do
    local cls = block_types[name]
    if cls then
      local methods = json.array({})
      for mname, _ in pairs(cls.methods or {}) do
        methods[#methods + 1] = { name = mname, description = "" }
      end
      local ev_seen = {}
      local events = json.array({})
      for _, e in ipairs(cls.events or {}) do
        if not ev_seen[e] then ev_seen[e] = true; events[#events + 1] = e end
      end
      for e, _ in pairs(cls.on or {}) do
        if not ev_seen[e] then ev_seen[e] = true; events[#events + 1] = e end
      end
      local keys = json.array({})
      for k, _ in pairs(cls.keys or {}) do
        keys[#keys + 1] = { key = k, description = (cls.key_docs and cls.key_docs[k]) or "" }
      end
      types[#types + 1] = {
        type = cls.name,
        title = cls.title,
        description = cls.description,
        icon = cls.icon,
        paradigms = json.array(cls.paradigms),
        default_paradigm = cls.default_paradigm,
        methods = methods,
        events = events,
        keys = keys,
        supports_reload = true,
      }
    end
  end
  return {
    protocol = "regina-block/1",
    name = "regina-lua-runner",
    version = "0.1.0",
    runtime = jit and "luajit" or _VERSION,
    types = types,
  }
end

local block_files = {}
for i = 1, #arg do
  block_files[#block_files + 1] = arg[i]
end

local function load_files()
  block_types = {}
  block_type_order = {}
  for _, f in ipairs(block_files) do
    dofile(f)
  end
end

load_files()

local function handle(req)
  local op = req.op
  local body = req.body or {}

  if op == "manifest" then
    return { status = 200, body = build_manifest() }
  end

  if op == "reload" then
    load_files()
    local incoming = body.instances or {}
    for _, item in ipairs(incoming) do
      local cls = block_types[item.type]
      if cls then
        instances[item.id] = make_instance(cls, item.id, item.paradigm, item.title, item.state)
      end
    end
    local m = build_manifest()
    return { status = 200, body = { ok = true, types = m.types } }
  end

  if op == "create" then
    local cls = block_types[body.type]
    if not cls then
      return { status = 404, body = { error = "unknown block type " .. tostring(body.type) } }
    end
    local restored = type(body.state) == "table"
    local inst = make_instance(cls, body.id, body.paradigm, body.title, restored and body.state or {})
    current_commands = json.array({})
    if not restored and cls.init then
      local init_state = cls.init(inst, body.params or {})
      if type(init_state) == "table" then
        inst.state = init_state
      end
    end
    local cmds = current_commands
    current_commands = nil
    instances[body.id] = inst
    return {
      status = 200,
      body = {
        id = inst.id,
        title = inst.title,
        paradigm = inst.paradigm,
        state = inst.state,
        commands = cmds,
      },
    }
  end

  local inst = instances[body.id]
  if not inst then
    return { status = 404, body = { error = "unknown block instance " .. tostring(body.id) } }
  end
  local cls = block_types[inst.type]
  if not cls then
    return { status = 404, body = { error = "block type not loaded: " .. tostring(inst.type) } }
  end

  if op == "destroy" then
    if cls.destroy then cls.destroy(inst) end
    instances[body.id] = nil
    return { status = 200, body = { ok = true } }
  end

  if op == "draw" then
    if not cls.draw then
      return { status = 400, body = { error = "block does not implement draw()" } }
    end
    local fb = new_frame_builder(body.cols, body.rows, body.focused)
    local custom = cls.draw(inst, fb)
    return { status = 200, body = custom or fb:build() }
  end

  if op == "render" then
    if not cls.render then
      return { status = 400, body = { error = "block does not implement render()" } }
    end
    local view = cls.render(inst, { width = body.width, height = body.height })
    return { status = 200, body = view }
  end

  current_commands = json.array({})
  local res_body

  if op == "key" then
    local handled = false
    local key_name = tostring(body.key or "")
    if cls.on_key then
      local r = cls.on_key(inst, {
        key = key_name,
        modifiers = body.modifiers or {},
        text = body.text,
      })
      if r ~= false then handled = true end
    end
    if not handled and cls.keys and cls.keys[key_name] then
      cls.keys[key_name](inst, body)
      handled = true
    end
    res_body = {
      handled = handled,
      dirty = handled,
      title = inst.title,
      state = inst.state,
      commands = current_commands,
    }
  elseif op == "input" then
    local handled = false
    if cls.on_input then
      local r = cls.on_input(inst, tostring(body.text or ""))
      handled = r ~= false
    end
    res_body = {
      handled = handled,
      dirty = handled,
      title = inst.title,
      state = inst.state,
      commands = current_commands,
    }
  elseif op == "action" then
    if not cls.on_action then
      current_commands = nil
      return { status = 400, body = { error = "block does not implement on_action()" } }
    end
    local result = cls.on_action(inst, tostring(body.action or ""), body.payload or {})
    res_body = {
      ok = true,
      dirty = true,
      result = result,
      title = inst.title,
      state = inst.state,
      commands = current_commands,
    }
  elseif op == "event" then
    local ev = body.event or {}
    local handled = false
    if cls.on and ev.type and cls.on[ev.type] then
      cls.on[ev.type](inst, ev)
      handled = true
    end
    if cls.on and cls.on["*"] then
      cls.on["*"](inst, ev)
      handled = true
    end
    res_body = {
      handled = handled,
      dirty = handled,
      title = inst.title,
      state = inst.state,
      commands = current_commands,
    }
  elseif op == "call" then
    local mname = tostring(body.method or "")
    local fn = cls.methods and cls.methods[mname]
    if not fn then
      current_commands = nil
      return { status = 404, body = { error = "unknown method " .. mname } }
    end
    local result = fn(inst, body.params or {})
    res_body = {
      result = result,
      dirty = true,
      title = inst.title,
      state = inst.state,
      commands = current_commands,
    }
  else
    current_commands = nil
    return { status = 404, body = { error = "unknown op " .. tostring(op) } }
  end

  current_commands = nil
  return { status = 200, body = res_body }
end

-- NDJSON stdin/stdout main loop.
while true do
  local line = io.read("*l")
  if not line then break end
  if not line:match("^%s*$") then
    local ok, req = pcall(json.decode, line)
    local resp
    if not ok then
      resp = { status = 400, body = { error = "invalid json: " .. tostring(req) } }
    else
      local hok, hres = pcall(handle, req)
      if hok then
        resp = hres
      else
        resp = { status = 500, body = { error = tostring(hres) } }
      end
    end
    io.write(json.encode(resp) .. "\n")
    io.flush()
  end
end
