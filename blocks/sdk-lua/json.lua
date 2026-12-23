-- Minimal, dependency-free JSON encoder/decoder for Lua 5.1-5.4 & LuaJIT.
local json = {}

local escape_map = {
  ['"'] = '\\"',
  ['\\'] = '\\\\',
  ['\b'] = '\\b',
  ['\f'] = '\\f',
  ['\n'] = '\\n',
  ['\r'] = '\\r',
  ['\t'] = '\\t',
}

local function escape_char(c)
  return escape_map[c] or string.format("\\u%04x", c:byte())
end

local function is_array(t)
  if type(t) ~= "table" then return false end
  local max_i = 0
  local count = 0
  for k, _ in pairs(t) do
    if type(k) == "number" and k > 0 and math.floor(k) == k then
      if k > max_i then max_i = k end
      count = count + 1
    else
      return false
    end
  end
  if count == 0 then
    -- Treat empty table with metatable.__jsontype == "array" as []
    local mt = getmetatable(t)
    return mt and mt.__jsontype == "array" or false
  end
  return max_i == count
end

function json.array(t)
  return setmetatable(t or {}, { __jsontype = "array" })
end

function json.encode(val)
  local ty = type(val)
  if val == nil then
    return "null"
  elseif ty == "boolean" then
    return val and "true" or "false"
  elseif ty == "number" then
    if val ~= val or val == math.huge or val == -math.huge then
      return "null"
    end
    return tostring(val)
  elseif ty == "string" then
    return '"' .. val:gsub('[%z\1-\31\\"]', escape_char) .. '"'
  elseif ty == "table" then
    if is_array(val) then
      local parts = {}
      for i = 1, #val do
        parts[i] = json.encode(val[i])
      end
      return "[" .. table.concat(parts, ",") .. "]"
    else
      local parts = {}
      for k, v in pairs(val) do
        if type(k) == "string" or type(k) == "number" then
          parts[#parts + 1] = json.encode(tostring(k)) .. ":" .. json.encode(v)
        end
      end
      return "{" .. table.concat(parts, ",") .. "}"
    end
  end
  return "null"
end

-- Decoder
local function skip_ws(s, i)
  local _, j = s:find("^[ \t\r\n]*", i)
  return (j or i - 1) + 1
end

local parse_val

local function parse_str(s, i)
  i = i + 1 -- skip opening quote
  local out = {}
  local len = #s
  while i <= len do
    local c = s:sub(i, i)
    if c == '"' then
      return table.concat(out), i + 1
    elseif c == "\\" then
      local n = s:sub(i + 1, i + 1)
      if n == '"' or n == "\\" or n == "/" then
        out[#out + 1] = n
        i = i + 2
      elseif n == "b" then out[#out + 1] = "\b"; i = i + 2
      elseif n == "f" then out[#out + 1] = "\f"; i = i + 2
      elseif n == "n" then out[#out + 1] = "\n"; i = i + 2
      elseif n == "r" then out[#out + 1] = "\r"; i = i + 2
      elseif n == "t" then out[#out + 1] = "\t"; i = i + 2
      elseif n == "u" then
        local hex = s:sub(i + 2, i + 5)
        local cp = tonumber(hex, 16) or 32
        if cp < 128 then
          out[#out + 1] = string.char(cp)
        elseif cp < 2048 then
          out[#out + 1] = string.char(192 + math.floor(cp / 64), 128 + (cp % 64))
        else
          out[#out + 1] = string.char(
            224 + math.floor(cp / 4096),
            128 + (math.floor(cp / 64) % 64),
            128 + (cp % 64)
          )
        end
        i = i + 6
      else
        error("invalid escape \\" .. n)
      end
    else
      local next_special = s:find('[\\"]', i)
      if not next_special then error("unterminated string") end
      out[#out + 1] = s:sub(i, next_special - 1)
      i = next_special
    end
  end
  error("unterminated string")
end

local function parse_num(s, i)
  local _, j = s:find("^-?%d+%.?%d*[eE]?[+-]?%d*", i)
  local num = tonumber(s:sub(i, j))
  if not num then error("invalid number at " .. i) end
  return num, j + 1
end

local function parse_arr(s, i)
  i = skip_ws(s, i + 1)
  local arr = json.array({})
  if s:sub(i, i) == "]" then return arr, i + 1 end
  while true do
    local v
    v, i = parse_val(s, i)
    arr[#arr + 1] = v
    i = skip_ws(s, i)
    local c = s:sub(i, i)
    if c == "]" then return arr, i + 1 end
    if c ~= "," then error("expected ',' or ']' at " .. i) end
    i = skip_ws(s, i + 1)
  end
end

local function parse_obj(s, i)
  i = skip_ws(s, i + 1)
  local obj = {}
  if s:sub(i, i) == "}" then return obj, i + 1 end
  while true do
    if s:sub(i, i) ~= '"' then error("expected string key at " .. i) end
    local k, v
    k, i = parse_str(s, i)
    i = skip_ws(s, i)
    if s:sub(i, i) ~= ":" then error("expected ':' at " .. i) end
    i = skip_ws(s, i + 1)
    v, i = parse_val(s, i)
    obj[k] = v
    i = skip_ws(s, i)
    local c = s:sub(i, i)
    if c == "}" then return obj, i + 1 end
    if c ~= "," then error("expected ',' or '}' at " .. i) end
    i = skip_ws(s, i + 1)
  end
end

parse_val = function(s, i)
  i = skip_ws(s, i)
  local c = s:sub(i, i)
  if c == '"' then return parse_str(s, i)
  elseif c == "{" then return parse_obj(s, i)
  elseif c == "[" then return parse_arr(s, i)
  elseif c == "t" and s:sub(i, i + 3) == "true" then return true, i + 4
  elseif c == "f" and s:sub(i, i + 4) == "false" then return false, i + 5
  elseif c == "n" and s:sub(i, i + 3) == "null" then return nil, i + 4
  else return parse_num(s, i) end
end

function json.decode(s)
  if type(s) ~= "string" or s:match("^%s*$") then return {} end
  local v = parse_val(s, 1)
  return v
end

return json
