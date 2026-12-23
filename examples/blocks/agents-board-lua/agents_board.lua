-- Regina Custom Block Example: Agents Board in Lua (modeled after Rex's Lua example).
--
-- Subscribes to terminal/agent status events, tracks each agent's status in
-- persistent `self.state`, lets you navigate with j/k, and sends "continue\n"
-- to the selected agent terminal or block on Enter!

local Board = regina.block_type{
  name = "agents-board",
  title = "Agents",
  description = "Live coding agents status board with one-key continue",
  icon = "status-running",
  paradigms = { "tui", "gui" },
  key_docs = {
    j = "Next agent",
    k = "Previous agent",
    Enter = "Send continue to selected agent",
  },
}

Board.on["terminal.status"] = function(self, ev)
  self.state.agents = self.state.agents or {}
  local id = ev.terminal or (ev.data and ev.data.id) or "unknown"
  self.state.agents[id] = {
    id = id,
    status = (ev.data and ev.data.status) or "working",
    detail = (ev.data and ev.data.detail) or "",
  }
end

Board.on["terminal.exited"] = function(self, ev)
  self.state.agents = self.state.agents or {}
  local id = ev.terminal or (ev.data and ev.data.id)
  if id and self.state.agents[id] then
    self.state.agents[id].status = "done"
  end
end

local function sorted_agents(self)
  local list = {}
  for _, a in pairs(self.state.agents or {}) do
    list[#list + 1] = a
  end
  table.sort(list, function(a, b) return a.id < b.id end)
  return list
end

Board.keys = {
  j = function(self)
    local list = sorted_agents(self)
    self.state.sel = math.min(math.max(1, #list), (self.state.sel or 1) + 1)
  end,
  k = function(self)
    self.state.sel = math.max(1, (self.state.sel or 1) - 1)
  end,
  Enter = function(self)
    local a = sorted_agents(self)[self.state.sel or 1]
    if a then
      regina.terminal(a.id):send("continue", true)
    end
  end,
}

function Board:on_action(action, payload)
  if action == "continue" and payload and payload.id then
    regina.terminal(payload.id):send("continue", true)
    return { sent = payload.id }
  end
  return { ok = true }
end

function Board:draw(frame)
  local list = sorted_agents(self)
  frame:line(" AGENTS BOARD ", { bold = true, inverse = true })
  frame:divider()
  if #list == 0 then
    frame:line("  No agents reporting yet.", { dim = true })
  else
    for i, a in ipairs(list) do
      local mark = (i == (self.state.sel or 1)) and "> " or "  "
      local text = string.format("%s%-10s [%-7s] %s", mark, a.id, a.status, a.detail or "")
      frame:line(text, i == (self.state.sel or 1) and { bold = true, inverse = true } or nil)
    end
  end
  frame:status_bar(string.format(" %d agent(s) | j/k:select  Enter:continue ", #list))
end

function Board:render()
  local list = sorted_agents(self)
  local items = regina.array({})
  for i, a in ipairs(list) do
    items[#items + 1] = {
      id = a.id,
      label = a.id,
      detail = a.detail or "",
      badge = a.status,
      selected = i == (self.state.sel or 1),
      payload = { id = a.id },
    }
  end
  return {
    title = "Agents Board",
    subtitle = string.format("%d tracked agent(s)", #list),
    toolbar = regina.array({}),
    root = #items > 0
      and { kind = "list", items = items, on_select = "select", on_activate = "continue" }
      or { kind = "empty", title = "No active agents", subtitle = "Waiting for terminal.status events" },
  }
end
