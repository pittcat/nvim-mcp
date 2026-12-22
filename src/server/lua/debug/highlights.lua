-- Highlight sources at a position. Read-only: nothing is drawn or changed.
local params = vim.json.decode(...)
local warnings = {}

local MAX_LINK_DEPTH = 16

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
    return { error = { code = code, message = message } }
end

local function resolve_buffer(request)
    local buf = opt_id(request.buffer) or vim.api.nvim_get_current_buf()
    if not vim.api.nvim_buf_is_valid(buf) then
        return nil, "buffer is not valid: " .. tostring(buf)
    end
    return buf, nil
end

local function resolve_position(request, buf)
    local row = opt_id(request.row)
    local col = opt_id(request.col)
    if row == nil then
        local win = nil
        for _, candidate in ipairs(vim.api.nvim_list_wins()) do
            if vim.api.nvim_win_get_buf(candidate) == buf then
                win = candidate
                break
            end
        end
        if not win then
            return nil, nil, "the buffer is not shown in any window; pass row and col"
        end
        local cursor = vim.api.nvim_win_get_cursor(win)
        row = cursor[1] - 1
        col = cursor[2]
    end
    col = col or 0
    local line_count = vim.api.nvim_buf_line_count(buf)
    if row < 0 or row >= line_count then
        return nil, nil, ("row %d is outside the buffer (0..%d)"):format(row, line_count - 1)
    end
    local line = vim.api.nvim_buf_get_lines(buf, row, row + 1, false)[1] or ""
    if col < 0 or col > #line then
        return nil, nil, ("col %d is outside line %d (0..%d bytes); columns are byte offsets"):format(col, row, #line)
    end
    return row, col, nil
end

local function existing_hl_table()
    local ok, all = pcall(vim.api.nvim_get_hl, 0, { link = true })
    if ok and type(all) == "table" then
        return all
    end
    return nil
end

local function query_hl(group)
    local ok, hl = pcall(vim.api.nvim_get_hl, 0, { name = group, link = true, create = false })
    if ok then
        if type(hl) == "table" and next(hl) == nil then
            local all = existing_hl_table()
            if all and all[group] == nil then
                return false, hl
            end
        end
        return true, hl
    end
    local all = existing_hl_table()
    if all then
        local existing = all[group]
        if existing == nil then
            return false, existing
        end
        return true, existing
    end
    return false, hl
end

local function definition(group)
    local ok, hl = query_hl(group)
    if not ok then
        return { group = group, known = false, basis = tostring(hl) }
    end
    local chain = { group }
    local seen = { [group] = true }
    local current = hl
    local link = current.link
    local cycle = false
    local depth = 0
    while link and depth < MAX_LINK_DEPTH do
        depth = depth + 1
        if seen[link] then
            cycle = true
            break
        end
        seen[link] = true
        table.insert(chain, link)
        local link_ok, next_hl = query_hl(link)
        if not link_ok then
            break
        end
        current = next_hl
        link = current.link
    end
    return {
        group = group,
        known = true,
        links_to = hl.link,
        chain = chain,
        cycle = cycle or (link ~= nil and depth >= MAX_LINK_DEPTH),
        definition = current,
        source = "observed",
        basis = "nvim_get_hl with link following",
    }
end

-- Captures of the highlights query at a position, for the root language and
-- every injected language.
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
            language = language,
            node = capture_node:type(),
            source = "observed",
            basis = "highlights query iterated at the position",
        })
    end
    return captures
end

local function captures_at(parser, buf, row, col, warnings)
    local captures = captures_for(parser, buf, row, col)
    local ok, children = pcall(function()
        return parser:children()
    end)
    if ok and type(children) == "table" then
        for _, child in ipairs(children) do
            vim.list_extend(captures, captures_for(child, buf, row, col))
        end
    end
    if #captures == 0 then
        table.insert(warnings, "no highlights capture applies at this position")
    end
    return captures
end

local function highlight(request)
    local buf, err = resolve_buffer(request)
    if err then
        return fail("invalid_params", err)
    end
    local row, col, pos_err = resolve_position(request, buf)
    if pos_err then
        return fail("invalid_position", pos_err)
    end

    local line = vim.api.nvim_buf_get_lines(buf, row, row + 1, false)[1] or ""
    local syntax_priority = vim.hl_priority or 50
    local data = {
        buffer = { id = buf, name = vim.api.nvim_buf_get_name(buf), filetype = vim.bo[buf].filetype },
        position = { row = row, col = col, line = line },
        layers = {},
        windows = {},
        source = "observed",
        basis = "synstack, treesitter captures, semantic tokens and extmarks at the position",
    }

    local groups = {}
    local function remember(group)
        if type(group) == "string" and group ~= "" then
            groups[group] = true
        end
    end

    local windows = {}
    for _, win in ipairs(vim.api.nvim_list_wins()) do
        if vim.api.nvim_win_get_buf(win) == buf then
            table.insert(windows, win)
            table.insert(data.windows, {
                window = win,
                winhighlight = vim.wo[win].winhighlight,
                source = "observed",
                basis = "vim.wo[win].winhighlight",
            })
        end
    end

    -- Syntax groups, evaluated in a window that already shows the buffer.
    if #windows > 0 then
        local ok, stack = pcall(vim.api.nvim_win_call, windows[1], function()
            local ids = vim.fn.synstack(row + 1, col + 1)
            local names = {}
            for _, id in ipairs(ids) do
                table.insert(names, vim.fn.synIDattr(id, "name"))
            end
            return names
        end)
        if ok then
            for _, name in ipairs(stack) do
                table.insert(data.layers, {
                    kind = "syntax",
                    group = name,
                    priority = syntax_priority,
                    source = "observed",
                    basis = "vim.fn.synstack in the first window showing the buffer",
                })
                remember(name)
            end
        else
            table.insert(warnings, "syntax groups could not be read: " .. tostring(stack))
        end
    else
        table.insert(warnings, "the buffer is not shown in any window; syntax groups are unknown")
    end

    -- Treesitter captures and the highlight groups they map to. Only an
    -- already attached parser is used; the probe never creates one.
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
        data.treesitter = {
            available = false,
            source = "unknown",
            basis = "no treesitter parser is attached to the buffer; the read-only probe never creates one",
        }
        table.insert(
            warnings,
            "no treesitter parser is attached to the buffer; treesitter layers are unknown"
        )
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
            local layer = {
                kind = "treesitter",
                capture = capture.capture,
                language = capture.lang,
                groups = mapped or {},
                priority = 100,
                source = "observed",
                basis = "vim.treesitter.get_captures_at_pos and the active highlighter map",
            }
            if not mapped then
                layer.group_source = "unknown"
            end
            for _, group in ipairs(layer.groups) do
                remember(group)
            end
            table.insert(data.layers, layer)
        end
    end

    -- Semantic tokens.
    local sem_ok, token = pcall(vim.lsp.semantic_tokens.get_at_pos, buf, row, col)
    if sem_ok and token then
        table.insert(data.layers, {
            kind = "semantic_token",
            token_type = token.type,
            modifiers = token.modifiers,
            priority = 125,
            source = "observed",
            basis = "vim.lsp.semantic_tokens.get_at_pos",
        })
    end

    -- Extmarks, signs and their namespaces.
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
                    local layer = {
                        kind = "extmark",
                        id = mark[1],
                        namespace = name,
                        start = { row = mark[2], col = mark[3] },
                        ["end"] = { row = details.end_row, col = details.end_col },
                        hl_group = details.hl_group,
                        priority = details.priority,
                        sign_text = details.sign_text,
                        sign_hl_group = details.sign_hl_group,
                        source = "observed",
                        basis = "nvim_buf_get_extmarks with details",
                    }
                    if details.hl_group then
                        layer.priority = details.priority or syntax_priority
                        remember(details.hl_group)
                    end
                    if details.sign_hl_group then
                        remember(details.sign_hl_group)
                    end
                    table.insert(data.layers, layer)
                end
            end
        end
    end
    if total_marks >= 100 then
        table.insert(warnings, "extmark listing was limited to 100 marks")
    end

    local definitions = {}
    for group in pairs(groups) do
        table.insert(definitions, definition(group))
    end
    table.sort(definitions, function(a, b)
        return a.group < b.group
    end)
    data.definitions = definitions

    -- The final pixel is only stated when one layer clearly wins.
    local best = nil
    local tie = false
    for _, layer in ipairs(data.layers) do
        local priority = layer.priority
        if type(priority) == "number" then
            if not best or priority > best.priority then
                best = { layer = layer, priority = priority }
                tie = false
            elseif priority == best.priority then
                tie = true
            end
        else
            tie = true
        end
    end
    if best and not tie then
        data.final = {
            layer = best.layer.kind,
            priority = best.priority,
            source = "inferred",
            basis = "the only layer with the highest known priority",
        }
    else
        data.final = {
            layer = vim.NIL,
            source = "unknown",
            basis = "several layers share the highest priority or have unknown priority",
        }
    end

    return { data = data, warnings = warnings }
end

local function collect_highlights()
    local ok, all = pcall(vim.api.nvim_get_hl, 0, {})
    if not ok then
        return fail("collect_failed", tostring(all))
    end
    local records = {}
    local names = {}
    for name in pairs(all) do
        table.insert(names, name)
    end
    table.sort(names)
    for _, name in ipairs(names) do
        table.insert(records, {
            group = name,
            scope = "global",
            definition = all[name],
            source = "observed",
            basis = "nvim_get_hl(0, {})",
        })
    end
    return { data = records, warnings = warnings }
end

local op = opt(params.op) or "highlight"
if op == "highlight" then
    return highlight(params)
elseif op == "collect_highlights" then
    return collect_highlights()
end
return fail("invalid_params", "unknown op: " .. tostring(op))
