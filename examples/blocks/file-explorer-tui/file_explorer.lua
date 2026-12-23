-- Regina Custom Block Example: Terminal (TUI) File Explorer in Lua.
--
-- Features:
--   - Real filesystem browsing (directories first, sorted alphabetically)
--   - Navigation: j/k/ArrowUp/ArrowDown, Enter/l (enter dir or preview file),
--     Backspace/h (parent dir), g/G (top/bottom), . (toggle hidden), r (refresh)
--   - Inline prompts: / (filter), n (create new file), N (create new directory)
--   - Persistent `cwd`, `selected`, `filter`, `show_hidden` across server restarts

local Explorer = regina.block_type{
  name = "file-explorer-tui-lua",
  title = "File Explorer (Lua TUI)",
  description = "Interactive terminal file explorer written in Lua",
  icon = "folder",
  paradigms = { "tui" },
  key_docs = {
    j = "Move down",
    k = "Move up",
    Enter = "Open directory or preview file",
    Backspace = "Go to parent directory",
    ["/"] = "Filter entries",
    n = "Create new file",
    N = "Create new directory",
    ["."] = "Toggle hidden files",
    r = "Refresh listing",
  },
}

local function shell_quote(s)
  return "'" .. tostring(s):gsub("'", "'\\''") .. "'"
end

local function parent_dir(p)
  if p == "/" or p == "" then return "/" end
  local trimmed = p:gsub("/+$", "")
  local parent = trimmed:match("^(.*)/[^/]+$")
  if not parent or parent == "" then return "/" end
  return parent
end

local function join_path(dir, name)
  if dir == "/" then return "/" .. name end
  return dir:gsub("/+$", "") .. "/" .. name
end

local function list_dir(cwd, show_hidden, filter)
  local flag = show_hidden and "-Ap" or "-p"
  local cmd = "ls -1 " .. flag .. " -- " .. shell_quote(cwd) .. " 2>/dev/null"
  local pipe = io.popen(cmd, "r")
  if not pipe then return {} end
  local dirs, files = {}, {}
  local flt = (filter or ""):lower()
  for line in pipe:lines() do
    local is_dir = line:sub(-1) == "/"
    local name = is_dir and line:sub(1, -2) or line
    if name ~= "" and name ~= "." and name ~= ".." then
      if flt == "" or name:lower():find(flt, 1, true) then
        local entry = {
          name = name,
          is_dir = is_dir,
          path = join_path(cwd, name),
        }
        if is_dir then dirs[#dirs + 1] = entry else files[#files + 1] = entry end
      end
    end
  end
  pipe:close()
  table.sort(dirs, function(a, b) return a.name:lower() < b.name:lower() end)
  table.sort(files, function(a, b) return a.name:lower() < b.name:lower() end)
  local out = {}
  for _, d in ipairs(dirs) do out[#out + 1] = d end
  for _, f in ipairs(files) do out[#out + 1] = f end
  return out
end

local function read_preview(path, max_lines)
  local f = io.open(path, "r")
  if not f then return { "(cannot open file)" } end
  local lines = {}
  local count = 0
  for line in f:lines() do
    count = count + 1
    if count > (max_lines or 16) then
      lines[#lines + 1] = "... (truncated)"
      break
    end
    lines[#lines + 1] = line:sub(1, 120)
  end
  f:close()
  if #lines == 0 then lines[1] = "(empty file)" end
  return lines
end

local function ensure_state(self)
  local st = self.state
  if not st.cwd or st.cwd == "" then
    st.cwd = os.getenv("PWD") or os.getenv("HOME") or "/"
  end
  if st.selected == nil then st.selected = 1 end
  if st.show_hidden == nil then st.show_hidden = false end
  if st.filter == nil then st.filter = "" end
  if st.mode == nil then st.mode = "browse" end -- "browse" | "filter" | "new_file" | "new_dir"
  if st.prompt_value == nil then st.prompt_value = "" end
  if st.message == nil then st.message = "" end
  return st
end

function Explorer:init(params)
  local cwd = (params and params.cwd) or os.getenv("PWD") or os.getenv("HOME") or "/"
  self:set_title("Files: " .. cwd)
  return {
    cwd = cwd,
    selected = 1,
    show_hidden = false,
    filter = "",
    mode = "browse",
    prompt_value = "",
    preview_path = nil,
    message = "",
  }
end

local function open_selected(self)
  local st = ensure_state(self)
  local entries = list_dir(st.cwd, st.show_hidden, st.filter)
  local item = entries[st.selected]
  if not item then return end
  if item.is_dir then
    st.cwd = item.path
    st.selected = 1
    st.filter = ""
    st.preview_path = nil
    st.message = ""
    self:set_title("Files: " .. st.cwd)
  else
    if st.preview_path == item.path then
      st.preview_path = nil
    else
      st.preview_path = item.path
    end
  end
end

local function go_parent(self)
  local st = ensure_state(self)
  st.cwd = parent_dir(st.cwd)
  st.selected = 1
  st.filter = ""
  st.preview_path = nil
  st.message = ""
  self:set_title("Files: " .. st.cwd)
end

function Explorer:on_key(ev)
  local st = ensure_state(self)
  local key = ev.key or ""

  -- Handle inline prompt modes (filter, new_file, new_dir)
  if st.mode ~= "browse" then
    if key == "Escape" then
      if st.mode == "filter" then st.filter = "" end
      st.mode = "browse"
      st.prompt_value = ""
      return true
    elseif key == "Enter" then
      local val = st.prompt_value
      if st.mode == "filter" then
        st.filter = val
        st.selected = 1
      elseif st.mode == "new_file" and val ~= "" then
        local target = join_path(st.cwd, val)
        local f = io.open(target, "a")
        if f then
          f:close()
          st.message = "Created file: " .. val
        else
          st.message = "Error creating file: " .. val
        end
      elseif st.mode == "new_dir" and val ~= "" then
        local target = join_path(st.cwd, val)
        os.execute("mkdir -p " .. shell_quote(target))
        st.message = "Created directory: " .. val
      end
      st.mode = "browse"
      st.prompt_value = ""
      return true
    elseif key == "Backspace" then
      st.prompt_value = st.prompt_value:sub(1, math.max(0, #st.prompt_value - 1))
      if st.mode == "filter" then st.filter = st.prompt_value end
      return true
    elseif #key == 1 then
      st.prompt_value = st.prompt_value .. key
      if st.mode == "filter" then
        st.filter = st.prompt_value
        st.selected = 1
      end
      return true
    end
    return true
  end

  local entries = list_dir(st.cwd, st.show_hidden, st.filter)
  if key == "j" or key == "ArrowDown" then
    if #entries > 0 then st.selected = math.min(#entries, st.selected + 1) end
    return true
  elseif key == "k" or key == "ArrowUp" then
    st.selected = math.max(1, st.selected - 1)
    return true
  elseif key == "g" then
    st.selected = 1
    return true
  elseif key == "G" then
    st.selected = math.max(1, #entries)
    return true
  elseif key == "Enter" or key == "l" or key == "ArrowRight" then
    open_selected(self)
    return true
  elseif key == "Backspace" or key == "h" or key == "ArrowLeft" then
    go_parent(self)
    return true
  elseif key == "." then
    st.show_hidden = not st.show_hidden
    st.selected = 1
    st.message = st.show_hidden and "Showing hidden files" or "Hiding dotfiles"
    return true
  elseif key == "/" then
    st.mode = "filter"
    st.prompt_value = st.filter or ""
    return true
  elseif key == "n" then
    st.mode = "new_file"
    st.prompt_value = ""
    return true
  elseif key == "N" then
    st.mode = "new_dir"
    st.prompt_value = ""
    return true
  elseif key == "r" then
    st.message = "Refreshed"
    return true
  end
  return false
end

Explorer.methods = {
  cd = function(self, params)
    local st = ensure_state(self)
    local target = params and params.path or "/"
    st.cwd = target
    st.selected = 1
    st.filter = ""
    st.preview_path = nil
    self:set_title("Files: " .. st.cwd)
    return { cwd = st.cwd }
  end,
  pwd = function(self)
    local st = ensure_state(self)
    return { cwd = st.cwd }
  end,
  refresh = function(self)
    local st = ensure_state(self)
    local entries = list_dir(st.cwd, st.show_hidden, st.filter)
    return { cwd = st.cwd, count = #entries }
  end,
}

function Explorer:draw(frame)
  local st = ensure_state(self)
  local entries = list_dir(st.cwd, st.show_hidden, st.filter)
  if #entries > 0 and st.selected > #entries then st.selected = #entries end
  if st.selected < 1 then st.selected = 1 end

  frame:spans({
    { text = " FILE EXPLORER ", bold = true, inverse = true },
    { text = "  " .. st.cwd, bold = true },
  })
  if st.filter ~= "" then
    frame:line("Filter: " .. st.filter, { dim = true })
  end
  frame:divider()

  local max_rows = math.max(5, (frame.rows or 24) - 6)
  if st.preview_path then
    max_rows = math.max(4, math.floor(max_rows / 2))
  end

  if #entries == 0 then
    frame:line("  (empty directory)", { dim = true })
  else
    local start_idx = math.max(1, st.selected - math.floor(max_rows / 2))
    local end_idx = math.min(#entries, start_idx + max_rows - 1)
    for i = start_idx, end_idx do
      local e = entries[i]
      local prefix = e.is_dir and "[DIR] " or "      "
      local label = prefix .. e.name .. (e.is_dir and "/" or "")
      if i == st.selected then
        frame:line("> " .. label, { bold = true, inverse = true })
      else
        frame:line("  " .. label, e.is_dir and { bold = true } or nil)
      end
    end
  end

  if st.preview_path then
    frame:divider()
    frame:line("Preview: " .. st.preview_path, { bold = true })
    for _, pl in ipairs(read_preview(st.preview_path, 8)) do
      frame:line("  " .. pl, { dim = true })
    end
  end

  if st.mode == "filter" then
    frame:prompt("/", st.prompt_value, "type to filter...")
  elseif st.mode == "new_file" then
    frame:prompt("New file:", st.prompt_value, "filename.txt")
  elseif st.mode == "new_dir" then
    frame:prompt("New dir:", st.prompt_value, "folder-name")
  end

  local msg = st.message ~= "" and (" | " .. st.message) or ""
  frame:status_bar(
    string.format(
      " %d items | j/k:move  Enter:open  Bksp:up  /:filter  n:file  N:dir  .:hidden%s ",
      #entries,
      msg
    )
  )
end
