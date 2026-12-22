-- Read-only theme and highlight inspection for the connected Neovim instance.
-- Every entry point projects only the fields it needs and never moves the
-- cursor, changes highlight groups, loads a parser or runs user expressions.
local params = vim.json.decode(...)
if type(params) ~= "table" then
    params = {}
end

local warnings = {}
local MAX_LINK_DEPTH = 16
local STYLE_KEYS = {
    "bold",
    "italic",
    "underline",
    "undercurl",
    "underdouble",
    "underdotted",
    "underdashed",
    "strikethrough",
    "reverse",
    "inverse",
    "standout",
    "nocombine",
    "blink",
    "dim",
}

local function opt(value)
    if value == nil or value == vim.NIL then
        return nil
    end
    return value
end

local function opt_id(value)
    value = opt(value)
    if type(value) ~= "number" then
        return nil
    end
    return math.floor(value)
end

local function fail(code, message)
    return { error = { code = code, message = message }, warnings = warnings }
end

local function to_hex(value)
    if type(value) ~= "number" then
        return nil
    end
    if value < 0 or value > 0xFFFFFF then
        return nil
    end
    return string.format("#%06X", math.floor(value))
end

local function is_color(value)
    return type(value) == "string"
end

-- Query an existing highlight definition without creating the group.
-- Neovim versions without `create = false` fall back to indexing the current
-- highlight table instead of calling the API with an unsupported option.
local all_groups_cache = nil
local function all_groups()
    if all_groups_cache == nil then
        local ok, all = pcall(vim.api.nvim_get_hl, 0, { link = true })
        if ok and type(all) == "table" then
            all_groups_cache = all
        else
            all_groups_cache = nil
        end
    end
    return all_groups_cache
end

local function query_hl(group, follow_link)
    if type(group) ~= "string" or group == "" then
        return false, nil, "highlight group name must be a non-empty string"
    end
    local ok, def = pcall(vim.api.nvim_get_hl, 0, {
        name = group,
        link = follow_link,
        create = false,
    })
    if ok then
        if type(def) ~= "table" then
            return false, nil, "nvim_get_hl returned a non-table value"
        end
        if next(def) == nil then
            local all = all_groups()
            if all and all[group] == nil then
                return true, nil, nil
            end
        end
        return true, def, nil
    end
    local all = all_groups()
    if all then
        return true, all[group], nil
    end
    return false, nil, tostring(def)
end

local function fmt_def(def)
    if def == nil then
        return nil
    end
    local styles = {}
    local out = {
        fg = to_hex(def.fg) or vim.NIL,
        bg = to_hex(def.bg) or vim.NIL,
        sp = to_hex(def.sp) or vim.NIL,
        cterm_fg = vim.NIL,
        cterm_bg = vim.NIL,
        styles = styles,
        reverse = false,
        source = "observed",
        basis = "nvim_get_hl(0, { create = false, link = true })",
    }
    local cterm = type(def.cterm) == "table" and def.cterm or {}
    local cfg = def.ctermfg or cterm.fg
    local cbg = def.ctermbg or cterm.bg
    if type(cfg) == "number" then
        out.cterm_fg = cfg
    end
    if type(cbg) == "number" then
        out.cterm_bg = cbg
    end
    for _, key in ipairs(STYLE_KEYS) do
        local value = def[key]
        if value == nil then
            value = cterm[key]
        end
        if value == true then
            out[key] = true
            table.insert(styles, key)
            if key == "reverse" or key == "inverse" then
                out.reverse = true
            end
        end
    end
    if type(def.blend) == "number" then
        out.blend = def.blend
    end
    if type(def.link) == "string" then
        out.link = def.link
    end
    return out
end

local function resolve_definition(group)
    local ok, raw, query_error = query_hl(group, true)
    if not ok then
        return {
            group = group,
            known = false,
            exists = vim.NIL,
            chain = { group },
            cycle = false,
            truncated = false,
            source = "unknown",
            basis = "nvim_get_hl query failed: " .. tostring(query_error),
            reason = "highlight group could not be queried: " .. tostring(query_error),
            definition = vim.NIL,
        }
    end
    if raw == nil then
        return {
            group = group,
            known = false,
            exists = false,
            chain = { group },
            cycle = false,
            truncated = false,
            source = "unknown",
            basis = "nvim_get_hl(create = false) and the existing highlight table",
            reason = string.format("highlight group '%s' is not defined", group),
            definition = vim.NIL,
        }
    end
    local chain = { group }
    local seen = { [group] = true }
    local current = raw
    local cycle = false
    local truncated = false
    local depth = 0
    while type(current.link) == "string" and current.link ~= "" do
        local target = current.link
        if seen[target] then
            table.insert(chain, target)
            cycle = true
            break
        end
        if depth >= MAX_LINK_DEPTH then
            truncated = true
            break
        end
        depth = depth + 1
        seen[target] = true
        table.insert(chain, target)
        local next_ok, next_raw, next_error = query_hl(target, true)
        if not next_ok then
            return {
                group = group,
                known = false,
                exists = true,
                link = target,
                chain = chain,
                cycle = false,
                truncated = false,
                source = "unknown",
                basis = "link chain could not be read: " .. tostring(next_error),
                reason = string.format("link target '%s' could not be queried", target),
                definition = vim.NIL,
            }
        end
        if next_raw == nil then
            return {
                group = group,
                known = false,
                exists = true,
                link = target,
                chain = chain,
                cycle = false,
                truncated = false,
                source = "unknown",
                basis = "nvim_get_hl(create = false) link lookup",
                reason = string.format("link target '%s' is not defined", target),
                definition = vim.NIL,
            }
        end
        current = next_raw
    end
    if cycle then
        return {
            group = group,
            known = false,
            exists = true,
            link = raw.link,
            chain = chain,
            cycle = true,
            truncated = false,
            source = "unknown",
            basis = "nvim_get_hl link chain",
            reason = "highlight link cycle detected; the final definition is unknown",
            definition = vim.NIL,
        }
    end
    if truncated then
        return {
            group = group,
            known = false,
            exists = true,
            link = raw.link,
            chain = chain,
            cycle = false,
            truncated = true,
            source = "unknown",
            basis = "nvim_get_hl link chain",
            reason = string.format("highlight link chain exceeds %d levels; the final definition is unknown", MAX_LINK_DEPTH),
            definition = vim.NIL,
        }
    end
    return {
        group = group,
        known = true,
        exists = true,
        link = raw.link or vim.NIL,
        chain = chain,
        cycle = false,
        truncated = false,
        definition = fmt_def(current),
        source = "observed",
        basis = "nvim_get_hl(0, { create = false, link = true }) followed to the final definition",
    }
end

local defaults_cache = nil
local function default_colors()
    if defaults_cache == nil then
        local defaults = {
            foreground = { color = vim.NIL, source = "unknown", basis = "no default foreground was observed" },
            background = { color = vim.NIL, source = "unknown", basis = "no default background was observed" },
            special = { color = vim.NIL, source = "unknown", basis = "no default special color is defined" },
            source = "unknown",
            basis = "Normal highlight group",
            known = false,
        }
        local normal = resolve_definition("Normal")
        if normal.known and normal.definition then
            local def = normal.definition
            local found = false
            if is_color(def.fg) then
                defaults.foreground = {
                    color = def.fg,
                    source = "observed",
                    basis = "Normal highlight group foreground",
                }
                found = true
            end
            if is_color(def.bg) then
                defaults.background = {
                    color = def.bg,
                    source = "observed",
                    basis = "Normal highlight group background",
                }
                found = true
            end
            if is_color(def.sp) then
                defaults.special = { color = def.sp, source = "observed", basis = "Normal highlight group special color" }
            end
            if found then
                defaults.source = "observed"
                defaults.known = true
            end
        end
        defaults_cache = defaults
    end
    return defaults_cache
end

local function field_value(definition, role)
    if role == "foreground" then
        return definition.fg
    elseif role == "background" then
        return definition.bg
    elseif role == "special" then
        return definition.sp
    end
    return vim.NIL
end

local function compute_display(definition)
    local defaults = default_colors()
    local reverse = definition.reverse == true
    local function build(role)
        local value = field_value(definition, role)
        if is_color(value) then
            return { color = value, source = "observed", basis = "resolved highlight definition" }
        end
        local fallback = defaults[role]
        if is_color(fallback.color) then
            return {
                color = fallback.color,
                source = "default",
                basis = fallback.basis,
            }
        end
        return {
            color = vim.NIL,
            source = "unknown",
            basis = string.format("definition has no %s and no default color is known", role),
        }
    end
    local foreground = build("foreground")
    local background = build("background")
    local special = build("special")
    if reverse then
        local fg = foreground
        local bg = background
        foreground = {
            color = bg.color,
            source = bg.source,
            basis = "reverse applied to " .. bg.basis,
        }
        background = {
            color = fg.color,
            source = fg.source,
            basis = "reverse applied to " .. fg.basis,
        }
    end
    return {
        foreground = foreground,
        background = background,
        special = special,
        reverse_applied = reverse,
        source = "inferred",
        basis = "resolved definition attributes with known defaults; reverse applied last",
    }
end

local function detailed_definition(group)
    local result = resolve_definition(group)
    if result.known and result.definition then
        result.display = compute_display(result.definition)
    else
        result.display = vim.NIL
    end
    return result
end

local function parse_winhighlight(raw)
    local map = {}
    if type(raw) ~= "string" then
        return map
    end
    for part in raw:gmatch("[^,]+") do
        local from, to = part:match("^%s*([^:]+)%s*:%s*([^:]+)%s*$")
        if from and to then
            map[from] = to
        end
    end
    return map
end

local function window_highlight(win)
    local ok, raw = pcall(function()
        return vim.wo[win].winhighlight
    end)
    if not ok then
        return "", {}
    end
    if type(raw) ~= "string" then
        raw = ""
    end
    return raw, parse_winhighlight(raw)
end

local function captures_for(parser, buf, row, col)
    local captures = {}
    local language = parser:lang()
    local ok, trees = pcall(function()
        return parser:parse()
    end)
    if not ok or type(trees) ~= "table" or not trees[1] then
        return captures
    end
    local query_ok, query = pcall(vim.treesitter.query.get, language, "highlights")
    if not query_ok or not query then
        return captures
    end
    local node = trees[1]:root():descendant_for_range(row, col, row, col)
    if not node or not node:named() then
        return captures
    end
    for id, capture_node in query:iter_captures(node, buf, row, col) do
        table.insert(captures, {
            capture = query.captures[id],
            lang = language,
            node = capture_node:type(),
            source = "observed",
            basis = "highlights query iterated at the position",
        })
    end
    return captures
end

local function captures_at(parser, buf, row, col, out_warnings)
    local captures = captures_for(parser, buf, row, col)
    local ok, children = pcall(function()
        return parser:children()
    end)
    if ok and type(children) == "table" then
        for _, child in pairs(children) do
            vim.list_extend(captures, captures_for(child, buf, row, col))
        end
    end
    if #captures == 0 then
        table.insert(out_warnings, "no highlights capture applies at this position")
    end
    return captures
end

local function collect_layers(buf, win, row, col)
    local layers = {}
    local windows = {}
    local win_map = {}
    for _, candidate in ipairs(vim.api.nvim_list_wins()) do
        if vim.api.nvim_win_get_buf(candidate) == buf then
            local raw, map = window_highlight(candidate)
            table.insert(windows, {
                window = candidate,
                current = candidate == win,
                winhighlight = raw,
                mapping = vim.tbl_isempty(map) and vim.empty_dict() or map,
                source = "observed",
                basis = "vim.wo[win].winhighlight",
            })
            if candidate == win then
                win_map = map
            end
        end
    end

    local syntax_priority = vim.hl_priority or 50
    local stack_ok, stack = pcall(vim.api.nvim_win_call, win, function()
        local ids = vim.fn.synstack(row + 1, col + 1)
        local names = {}
        for _, id in ipairs(ids) do
            table.insert(names, vim.fn.synIDattr(id, "name"))
        end
        return names
    end)
    if stack_ok then
        for _, name in ipairs(stack) do
            if type(name) == "string" and name ~= "" then
                table.insert(layers, {
                    kind = "syntax",
                    group = name,
                    effective_group = win_map[name] or name,
                    priority = syntax_priority,
                    source = "observed",
                    basis = "vim.fn.synstack in the inspected window",
                })
            end
        end
    else
        table.insert(warnings, "syntax groups could not be read: " .. tostring(stack))
    end

    local map_ok, active = pcall(function()
        return vim.treesitter.highlighter.active[buf]
    end)
    local parser = nil
    if map_ok and type(active) == "table" then
        parser = active.tree or active._parser
    end
    local captures = {}
    if parser then
        captures = captures_at(parser, buf, row, col, warnings)
    else
        table.insert(layers, {
            kind = "treesitter",
            available = false,
            groups = {},
            source = "unknown",
            basis = "no treesitter parser is attached to the buffer; the probe never creates one",
        })
        table.insert(warnings, "no treesitter parser is attached to the buffer; treesitter layers are unknown")
    end
    if #captures > 0 then
        local hl_map = nil
        if map_ok and active then
            hl_map = active.hl_map and active.hl_map[buf] or nil
        end
        for _, capture in ipairs(captures) do
            local mapped = nil
            if hl_map and hl_map[capture.lang] then
                mapped = hl_map[capture.lang][capture.capture]
            end
            if type(mapped) == "string" then
                mapped = { mapped }
            end
            if type(mapped) ~= "table" then
                mapped = {}
            end
            local effective = {}
            for _, group in ipairs(mapped) do
                table.insert(effective, win_map[group] or group)
            end
            table.insert(layers, {
                kind = "treesitter",
                capture = capture.capture,
                language = capture.lang,
                groups = mapped,
                effective_groups = effective,
                priority = 100,
                source = "observed",
                basis = "the active treesitter highlighter map at the position",
                group_source = #mapped > 0 and "observed" or "unknown",
            })
        end
    end

    local sem_ok, token = pcall(vim.lsp.semantic_tokens.get_at_pos, buf, row, col)
    if sem_ok and token then
        table.insert(layers, {
            kind = "semantic_token",
            token_type = token.type,
            modifiers = token.modifiers,
            groups = {},
            priority = 125,
            source = "observed",
            basis = "vim.lsp.semantic_tokens.get_at_pos",
            group_source = "unknown",
        })
    end

    local namespaces = vim.api.nvim_get_namespaces()
    local total_marks = 0
    for name, ns_id in pairs(namespaces) do
        if total_marks < 100 then
            local marks_ok, marks = pcall(vim.api.nvim_buf_get_extmarks, buf, ns_id, { row, col }, { row, col }, {
                details = true,
                overlap = true,
                limit = 100 - total_marks,
            })
            if marks_ok then
                for _, mark in ipairs(marks) do
                    local details = mark[4] or {}
                    total_marks = total_marks + 1
                    local group = details.hl_group
                    local effective = type(group) == "string" and (win_map[group] or group) or nil
                    table.insert(layers, {
                        kind = "extmark",
                        id = mark[1],
                        namespace = name,
                        start = { row = mark[2], col = mark[3] },
                        ["end"] = { row = details.end_row, col = details.end_col },
                        hl_group = group or vim.NIL,
                        effective_group = effective or vim.NIL,
                        priority = type(details.priority) == "number" and details.priority
                            or (group ~= nil and syntax_priority or vim.NIL),
                        sign_text = details.sign_text or vim.NIL,
                        sign_hl_group = details.sign_hl_group or vim.NIL,
                        source = "observed",
                        basis = "nvim_buf_get_extmarks with details",
                        group_source = type(group) == "string" and "observed" or "unknown",
                    })
                end
            end
        end
    end
    if total_marks >= 100 then
        table.insert(warnings, "extmark listing was limited to 100 marks")
    end
    return layers, windows, win_map
end

local function layer_groups(layer)
    if layer.kind == "syntax" then
        return layer.effective_group and { layer.effective_group } or {}
    elseif layer.kind == "extmark" then
        if type(layer.effective_group) == "string" then
            return { layer.effective_group }
        end
        return {}
    elseif layer.kind == "treesitter" and type(layer.effective_groups) == "table" then
        return layer.effective_groups
    end
    return {}
end

local function add_group_name(names, win_map, group)
    if type(group) ~= "string" or group == "" then
        return
    end
    names[group] = true
    if type(win_map[group]) == "string" then
        names[win_map[group]] = true
    end
end

local function collect_definition_names(layers, win_map)
    local names = {}
    for _, layer in ipairs(layers) do
        for _, group in ipairs(layer_groups(layer)) do
            add_group_name(names, win_map, group)
        end
        if type(layer.group) == "string" then
            add_group_name(names, win_map, layer.group)
        end
        if type(layer.hl_group) == "string" then
            add_group_name(names, win_map, layer.hl_group)
        end
        local raw_groups = type(layer.groups) == "table" and layer.groups or {}
        for _, group in ipairs(raw_groups) do
            add_group_name(names, win_map, group)
        end
    end
    local sorted = {}
    for name in pairs(names) do
        table.insert(sorted, name)
    end
    table.sort(sorted)
    return sorted
end

local function resolve_attribute(layers, definitions, role)
    local candidates = {}
    local unknown_layers = {}
    local saw_unknown_priority = false
    for index, layer in ipairs(layers) do
        local groups = layer_groups(layer)
        if #groups == 0 then
            if layer.priority == nil or layer.priority == vim.NIL then
                if layer.kind ~= "treesitter" or layer.available ~= false then
                    saw_unknown_priority = true
                    table.insert(unknown_layers, { index = index, layer = layer.kind })
                end
            end
        else
            local priority = type(layer.priority) == "number" and layer.priority or nil
            if priority == nil then
                saw_unknown_priority = true
                table.insert(unknown_layers, { index = index, layer = layer.kind })
            end
            for _, group in ipairs(groups) do
                local definition = definitions[group]
                if not definition then
                    table.insert(candidates, {
                        layer = layer.kind,
                        index = index,
                        group = group,
                        priority = priority or vim.NIL,
                        color = vim.NIL,
                        source = "unknown",
                        basis = "highlight group was not resolved",
                    })
                elseif not definition.known then
                    table.insert(candidates, {
                        layer = layer.kind,
                        index = index,
                        group = group,
                        priority = priority or vim.NIL,
                        color = vim.NIL,
                        source = "unknown",
                        basis = definition.reason or "highlight group definition is unknown",
                    })
                else
                    local value = definition.display and definition.display[role]
                    if value and is_color(value.color) then
                        table.insert(candidates, {
                            layer = layer.kind,
                            index = index,
                            group = group,
                            priority = priority or vim.NIL,
                            color = value.color,
                            source = value.source,
                            basis = value.basis,
                        })
                    end
                end
            end
        end
    end

    local max_priority = nil
    for _, candidate in ipairs(candidates) do
        if type(candidate.priority) == "number" then
            if max_priority == nil or candidate.priority > max_priority then
                max_priority = candidate.priority
            end
        end
    end
    if max_priority == nil then
        local defaults = default_colors()
        local fallback = defaults[role]
        if is_color(fallback.color) then
            return {
                color = fallback.color,
                source = "default",
                basis = fallback.basis,
                candidates = {},
            }
        end
        return {
            color = vim.NIL,
            source = "unknown",
            basis = "no highlight layer defines this attribute and no default color is known",
            reason = "default color is unknown",
            candidates = {},
        }
    end

    local top = {}
    local conflicts = {}
    local conflicting_layers = {}
    for _, candidate in ipairs(candidates) do
        if candidate.priority == max_priority then
            table.insert(top, candidate)
            if is_color(candidate.color) then
                local seen = false
                for _, existing in ipairs(conflicts) do
                    if existing == candidate.color then
                        seen = true
                        break
                    end
                end
                if not seen then
                    table.insert(conflicts, candidate.color)
                end
            else
                table.insert(conflicting_layers, candidate.layer)
            end
        end
    end

    if saw_unknown_priority or #conflicting_layers > 0 then
        return {
            color = vim.NIL,
            source = "unknown",
            basis = "a layer with unknown priority or an unresolved definition competes for this attribute",
            reason = "competing layers cannot be ordered",
            candidates = candidates,
        }
    end
    if #conflicts == 1 then
        return {
            color = conflicts[1],
            source = "inferred",
            basis = "highest-priority layer(s) agree on this attribute",
            candidates = candidates,
        }
    end
    if #conflicts > 1 then
        return {
            color = vim.NIL,
            source = "unknown",
            basis = string.format("several layers share the highest priority %s and disagree", tostring(max_priority)),
            reason = "conflicting colors at equal priority",
            candidates = candidates,
        }
    end
    local defaults = default_colors()
    local fallback = defaults[role]
    if is_color(fallback.color) then
        return {
            color = fallback.color,
            source = "default",
            basis = fallback.basis,
            candidates = candidates,
        }
    end
    return {
        color = vim.NIL,
        source = "unknown",
        basis = "no candidate defines this attribute and no default color is known",
        reason = "default color is unknown",
        candidates = candidates,
    }
end

local function char_at(line, col)
    if col >= #line then
        return ""
    end
    local ok, char_index = pcall(vim.str_utfindex, line, col)
    if not ok or type(char_index) ~= "number" then
        return ""
    end
    local ok_start, start_byte = pcall(vim.str_byteindex, line, char_index)
    local ok_stop, stop_byte = pcall(vim.str_byteindex, line, char_index + 1)
    if not ok_start or not ok_stop then
        return ""
    end
    return line:sub(start_byte + 1, stop_byte)
end

local function word_at(line, col)
    local pattern = [[\k\+]]
    local init = 0
    while init <= #line do
        local ok, result = pcall(vim.fn.matchstrpos, line, pattern, init)
        if not ok or type(result) ~= "table" or result[1] == nil then
            break
        end
        local match = result[1]
        local start_byte = result[2]
        local end_byte = result[3]
        if type(start_byte) ~= "number" or start_byte < 0 then
            break
        end
        if col >= start_byte and col < end_byte then
            return match
        end
        if start_byte > col then
            break
        end
        init = end_byte + 1
    end
    return ""
end

local function inspect_cursor()
    local win = vim.api.nvim_get_current_win()
    if not vim.api.nvim_win_is_valid(win) then
        return fail("invalid_window", "current window is no longer valid")
    end
    local buf = vim.api.nvim_win_get_buf(win)
    if not vim.api.nvim_buf_is_valid(buf) then
        return fail("invalid_buffer", "current buffer is no longer valid")
    end
    local cursor = vim.api.nvim_win_get_cursor(win)
    local row = math.max((cursor[1] or 1) - 1, 0)
    local col = cursor[2] or 0
    if row >= vim.api.nvim_buf_line_count(buf) then
        return fail("invalid_position", "cursor row is outside the buffer")
    end
    local line = vim.api.nvim_buf_get_lines(buf, row, row + 1, false)[1] or ""
    local char = char_at(line, col)
    local word = word_at(line, col)

    local screen = vim.NIL
    local screen_available = false
    local screen_basis
    local uis = vim.api.nvim_list_uis()
    if #uis == 0 then
        screen_basis = "no UI is attached; screen coordinates are unavailable"
    else
        local ok, pos = pcall(vim.fn.screenpos, win, row + 1, col + 1)
        if ok and type(pos) == "table" and (pos.row or 0) > 0 and (pos.col or 0) > 0 then
            screen = {
                row = pos.row - 1,
                col = pos.col - 1,
                cursor_col = (pos.curscol or pos.col) - 1,
                end_col = (pos.endcol or pos.col) - 1,
                coordinate_system = "zero_based_display_cells_1_based_display_width",
                source = "observed",
                basis = "vim.fn.screenpos for the pinned window",
            }
            screen_available = true
            screen_basis = "vim.fn.screenpos"
        else
            screen_basis = "the cursor position is not visible on the current screen"
        end
    end

    local layers, windows, win_map = collect_layers(buf, win, row, col)
    local names = collect_definition_names(layers, win_map)
    local definitions_list = {}
    local definitions = {}
    for _, name in ipairs(names) do
        local resolved = detailed_definition(name)
        definitions[name] = resolved
        table.insert(definitions_list, resolved)
    end
    local foreground = resolve_attribute(layers, definitions, "foreground")
    local background = resolve_attribute(layers, definitions, "background")
    local special = resolve_attribute(layers, definitions, "special")

    local data = {
        theme = {
            name = vim.g.colors_name or vim.NIL,
            background = vim.o.background,
            source = vim.g.colors_name and "observed" or "unknown",
            basis = "vim.g.colors_name and vim.o.background",
        },
        window = {
            id = win,
            tabpage = vim.api.nvim_win_get_tabpage(win),
            winhighlight = window_highlight(win),
            mapping = vim.tbl_isempty(win_map) and vim.empty_dict() or win_map,
            source = "observed",
            basis = "nvim_win_get_tabpage and vim.wo[win].winhighlight",
        },
        buffer = {
            id = buf,
            name = vim.api.nvim_buf_get_name(buf),
            filetype = vim.bo[buf].filetype,
            changedtick = vim.b[buf].changedtick,
            line_count = vim.api.nvim_buf_line_count(buf),
            source = "observed",
            basis = "nvim_buf_get_name, filetype and changedtick",
        },
        cursor = {
            buffer_position = {
                row = row,
                col = col,
                char = char,
                word = word,
                coordinate_system = "zero_based_row_and_utf8_byte_column",
                source = "observed",
                basis = "nvim_win_get_cursor and the current line at that position",
            },
            screen_position = screen,
            screen_available = screen_available,
            screen_basis = screen_basis,
        },
        windows = windows,
        layers = layers,
        definitions = definitions_list,
        resolved = {
            foreground = foreground,
            background = background,
            special = special,
            source = (foreground.source == "unknown" or background.source == "unknown") and "unknown" or "inferred",
            basis = "layers at the pinned cursor position with per-attribute priority resolution",
        },
        default_colors = default_colors(),
        source = "observed",
        basis = "one read-only Lua probe pinned to the current window and explicit position",
    }
    return { data = data, warnings = warnings }
end

local op = opt(params.op) or "inspect_cursor"
if op == "inspect_cursor" then
    return inspect_cursor()
end
return fail("invalid_params", "unknown op: " .. tostring(op))
