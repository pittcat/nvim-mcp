local params_raw = ...
local function sanitize(value)
    if value == vim.NIL then
        return nil
    end
    if type(value) == "table" then
        local result = {}
        for key, item in pairs(value) do
            local cleaned = sanitize(item)
            if cleaned ~= nil then
                result[key] = cleaned
            end
        end
        return result
    end
    return value
end
local params = sanitize(vim.json.decode(params_raw))
local uv = vim.uv or vim.loop

local MAX_BATCHES = 32
local MAX_MARKS_PER_BATCH = 500
local MAX_DIFF_LINES = 2000
local MAX_DIFF_CELLS = 250000
local MAX_MESSAGE_BYTES = 300
local DEFAULT_HL = {
    added = "DiffAdd",
    changed = "DiffChange",
    deleted = "DiffDelete",
}
local SEVERITY_HL = {
    E = "DiagnosticError",
    ERROR = "DiagnosticError",
    W = "DiagnosticWarn",
    WARN = "DiagnosticWarn",
    WARNING = "DiagnosticWarn",
    I = "DiagnosticInfo",
    INFO = "DiagnosticInfo",
    INFORMATION = "DiagnosticInfo",
    N = "DiagnosticNote",
    NOTE = "DiagnosticNote",
    HINT = "DiagnosticHint",
}
local SEVERITY_LABEL = {
    E = "E",
    ERROR = "E",
    W = "W",
    WARN = "W",
    WARNING = "W",
    I = "I",
    INFO = "I",
    INFORMATION = "I",
    N = "N",
    NOTE = "N",
    HINT = "N",
}

local function encode(value)
    return vim.json.encode(value)
end

local function ok(result)
    return encode({ ok = true, result = result })
end

local function fail(code, message, observed)
    return encode({
        ok = false,
        error = { code = code, message = message, observed = observed },
    })
end

local function utf8_truncate(text, max_bytes)
    if #text <= max_bytes then
        return text
    end
    local limit = max_bytes
    while limit > 0 do
        local next_byte = text:byte(limit + 1)
        if next_byte == nil or next_byte < 0x80 or next_byte > 0xBF then
            break
        end
        limit = limit - 1
    end
    return text:sub(1, limit)
end

local function abspath(path)
    if path == nil or path == "" then
        return nil
    end
    return vim.fn.fnamemodify(path, ":p")
end

local function realpath(path)
    local abs = abspath(path)
    if abs == nil then
        return nil
    end
    local resolved_ok, resolved = pcall(uv.fs_realpath, abs)
    if resolved_ok and resolved ~= nil then
        return resolved
    end
    return abs
end

local function find_buffer(path)
    local abs = abspath(path)
    local real = realpath(path)
    for _, buf in ipairs(vim.api.nvim_list_bufs()) do
        if vim.api.nvim_buf_is_valid(buf) then
            local name = vim.api.nvim_buf_get_name(buf)
            if name ~= "" then
                local buf_abs = abspath(name)
                if buf_abs == abs or realpath(buf_abs) == real then
                    return buf
                end
            end
        end
    end
    return nil
end

local function buffer_lines(buf)
    local lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    if #lines == 0 then
        lines = { "" }
    end
    return lines
end

local function validate_column(text, col)
    if col == nil then
        return nil
    end
    if type(col) ~= "number" or col % 1 ~= 0 then
        return "character must be an integer"
    end
    if col < 0 or col > #text then
        return ("character %d is outside line (0..%d bytes)"):format(col, #text)
    end
    if col < #text then
        local byte = text:byte(col + 1)
        if byte >= 0x80 and byte <= 0xBF then
            return "character splits a multibyte character"
        end
    end
    return nil
end

local function now_ms()
    return math.floor((uv.hrtime() / 1000000) + 0)
end

local function ensure_state()
    local state = package.loaded["nvim_mcp.review_state"]
    if state ~= nil then
        return state
    end
    state = {
        namespace = vim.api.nvim_create_namespace("nvim-mcp-review"),
        batches = {},
        order = {},
        next_id = 1,
        augroup_configured = false,
    }
    package.loaded["nvim_mcp.review_state"] = state
    return state
end

local function remove_extmark(buf, ns, mark_id)
    if vim.api.nvim_buf_is_valid(buf) then
        pcall(vim.api.nvim_buf_del_extmark, buf, ns, mark_id)
    end
end

local function remove_batch(batch)
    local state = ensure_state()
    local ns = state.namespace
    for buf, marks in pairs(batch.buffers) do
        for mark_id in pairs(marks) do
            remove_extmark(buf, ns, mark_id)
        end
    end
    batch.buffers = {}
    batch.mark_count = 0
    state.batches[batch.id] = nil
    for index, id in ipairs(state.order) do
        if id == batch.id then
            table.remove(state.order, index)
            break
        end
    end
end

local function new_batch(source, attribution)
    local state = ensure_state()
    while #state.order >= MAX_BATCHES do
        local oldest = state.batches[state.order[1]]
        if oldest == nil then
            table.remove(state.order, 1)
        else
            remove_batch(oldest)
        end
    end
    local id = state.next_id
    state.next_id = id + 1
    local batch = {
        id = id,
        source = source,
        attribution = attribution,
        created_at_ms = now_ms(),
        buffers = {},
        mark_count = 0,
    }
    state.batches[id] = batch
    table.insert(state.order, id)
    return batch
end

local function add_mark(batch, buf, row, col, end_row, end_col, kind, extra)
    local state = ensure_state()
    local ns = state.namespace
    local line_count = vim.api.nvim_buf_line_count(buf)
    if row < 0 or row >= line_count then
        return nil
    end
    if end_row ~= nil and end_col ~= nil then
        end_row = math.max(row, math.min(end_row, line_count - 1))
        local end_line = vim.api.nvim_buf_get_lines(buf, end_row, end_row + 1, false)[1] or ""
        end_col = math.max(0, math.min(end_col, #end_line))
    end
    local hl = extra.hl_group
    local label = extra.label
    if hl == nil then
        if kind == "review" then
            local severity = (extra.severity or "I"):upper()
            hl = SEVERITY_HL[severity] or "DiagnosticInfo"
        else
            hl = DEFAULT_HL[kind] or "Visual"
        end
    end
    if label == nil then
        if kind == "review" then
            local severity = (extra.severity or "I"):upper()
            label = SEVERITY_LABEL[severity] or "!"
        elseif kind == "added" then
            label = "+"
        elseif kind == "changed" then
            label = "~"
        elseif kind == "deleted" then
            label = "-"
        else
            label = "*"
        end
    end
    local opts = {
        hl_group = hl,
        virt_text = { { label, hl } },
        virt_text_pos = "eol",
        priority = 10,
    }
    if kind ~= "deleted" and end_row ~= nil and end_col ~= nil then
        opts.end_row = end_row
        opts.end_col = end_col
    end
    local set_ok, mark_id = pcall(vim.api.nvim_buf_set_extmark, buf, ns, row, col, opts)
    if not set_ok or mark_id == nil then
        return nil
    end
    local meta = {
        mark_id = mark_id,
        kind = kind,
        attribution = extra.attribution or batch.attribution,
        severity = extra.severity,
        message = extra.message and utf8_truncate(extra.message, MAX_MESSAGE_BYTES) or nil,
        original_line = extra.original_line,
        buffer_id = buf,
        path = vim.api.nvim_buf_get_name(buf),
    }
    batch.buffers[buf] = batch.buffers[buf] or {}
    if batch.buffers[buf][mark_id] ~= nil then
        return mark_id
    end
    batch.buffers[buf][mark_id] = meta
    batch.mark_count = batch.mark_count + 1
    return mark_id
end

local function verify_attribution(verification, old_lines, new_lines)
    if verification == nil or type(verification) ~= "table" then
        return "external"
    end
    local old_text = table.concat(old_lines, "\n")
    local new_text = table.concat(new_lines, "\n")
    local kind = verification.kind
    if kind == "edit" then
        local old_piece = verification.old
        local new_piece = verification.new
        if type(old_piece) ~= "string" or type(new_piece) ~= "string" then
            return "external"
        end
        if old_piece == "" and new_piece == "" then
            return "external"
        end
        local old_ok = old_piece == "" or old_text:find(old_piece, 1, true) ~= nil
        local new_ok = new_piece == "" or new_text:find(new_piece, 1, true) ~= nil
        if old_ok and new_ok then
            return "agent"
        end
        return "external"
    elseif kind == "write" then
        if type(verification.content) == "string" and new_text == verification.content then
            return "agent"
        end
        return "external"
    elseif kind == "patch" then
        local removed = verification.removed or {}
        local added = verification.added or {}
        if #removed == 0 and #added == 0 then
            return "external"
        end
        for _, line in ipairs(removed) do
            if old_text:find(line, 1, true) == nil then
                return "external"
            end
        end
        for _, line in ipairs(added) do
            if new_text:find(line, 1, true) == nil then
                return "external"
            end
        end
        return "agent"
    end
    return "external"
end

local function diff_marks(old_lines, new_lines)
    local old_n = #old_lines
    local new_n = #new_lines
    if old_n > MAX_DIFF_LINES or new_n > MAX_DIFF_LINES or old_n * new_n > MAX_DIFF_CELLS then
        return nil, "diff_budget_exceeded"
    end
    local marks = {}
    -- Deleting all content to an empty file has no representative new line;
    -- anchor a deletion marker at line 0 instead of fabricating an added line.
    if new_n == 1 and new_lines[1] == "" and not (old_n == 1 and old_lines[1] == "") then
        table.insert(marks, {
            kind = "deleted",
            start_line = 0,
            end_line = 0,
            anchor_line = 0,
            original_line = 0,
        })
        return marks, nil
    end
    if old_n == 1 and old_lines[1] == "" and new_n == 1 and new_lines[1] == "" then
        return marks, nil
    end
    local dp = {}
    for i = 1, old_n + 1 do
        dp[i] = {}
        for j = 1, new_n + 1 do
            dp[i][j] = 0
        end
    end
    for i = old_n, 1, -1 do
        for j = new_n, 1, -1 do
            if old_lines[i] == new_lines[j] then
                dp[i][j] = dp[i + 1][j + 1] + 1
            else
                local down = dp[i + 1][j]
                local right = dp[i][j + 1]
                dp[i][j] = down >= right and down or right
            end
        end
    end
    local i, j = 1, 1
    local new_cursor = 1
    while i <= old_n or j <= new_n do
        if i <= old_n and j <= new_n and old_lines[i] == new_lines[j] then
            i = i + 1
            j = j + 1
            new_cursor = j
        else
            local dels = 0
            local ins = 0
            local block_new_start = new_cursor
            local original_line = i - 1
            while i <= old_n or j <= new_n do
                if i <= old_n and j <= new_n and old_lines[i] == new_lines[j] then
                    break
                end
                if j <= new_n and (i > old_n or dp[i][j + 1] >= dp[i + 1][j]) then
                    ins = ins + 1
                    j = j + 1
                    new_cursor = new_cursor + 1
                elseif i <= old_n then
                    dels = dels + 1
                    i = i + 1
                else
                    break
                end
            end
            if dels > 0 or ins > 0 then
                local paired = math.min(dels, ins)
                if paired > 0 then
                    local start = block_new_start
                    local last = start + paired - 1
                    table.insert(marks, {
                        kind = "changed",
                        start_line = start - 1,
                        end_line = last - 1,
                        anchor_line = start - 1,
                        original_line = original_line,
                    })
                end
                if ins > paired then
                    local start = block_new_start + paired
                    local last = block_new_start + ins - 1
                    table.insert(marks, {
                        kind = "added",
                        start_line = start - 1,
                        end_line = last - 1,
                        anchor_line = start - 1,
                    })
                end
                if dels > paired then
                    local anchor = math.max(0, math.min(block_new_start - 1 + paired, new_n - 1))
                    table.insert(marks, {
                        kind = "deleted",
                        start_line = anchor,
                        end_line = anchor,
                        anchor_line = anchor,
                        original_line = original_line,
                    })
                end
            end
        end
    end
    return marks, nil
end

local function create_diff_batch(buf, old_lines, new_lines, attribution, source)
    if attribution == nil then
        attribution = "external"
    end
    local marks, err = diff_marks(old_lines, new_lines)
    if marks == nil then
        return {
            batch_id = nil,
            marks_created = 0,
            counts = { added = 0, changed = 0, deleted = 0 },
            attribution = attribution,
            skipped_reason = err,
        }
    end
    if #marks == 0 then
        return {
            batch_id = nil,
            marks_created = 0,
            counts = { added = 0, changed = 0, deleted = 0 },
            attribution = attribution,
        }
    end
    if #marks > MAX_MARKS_PER_BATCH then
        return {
            batch_id = nil,
            marks_created = 0,
            counts = { added = 0, changed = 0, deleted = 0 },
            attribution = attribution,
            skipped_reason = "mark_limit_exceeded",
        }
    end
    local batch = new_batch(source or "hook", attribution)
    local counts = { added = 0, changed = 0, deleted = 0 }
    local created = 0
    for _, mark in ipairs(marks) do
        local anchor_line = mark.anchor_line or mark.start_line
        if anchor_line < 0 then
            anchor_line = 0
        end
        local last_row = mark.end_line
        local end_col = nil
        if vim.api.nvim_buf_is_valid(buf) then
            local line_count = vim.api.nvim_buf_line_count(buf)
            anchor_line = math.min(anchor_line, line_count - 1)
            last_row = math.max(anchor_line, math.min(last_row, line_count - 1))
            local line_text = vim.api.nvim_buf_get_lines(buf, last_row, last_row + 1, false)[1] or ""
            end_col = #line_text
        end
        local mark_id = add_mark(batch, buf, anchor_line, 0, last_row, end_col, mark.kind, {
            attribution = attribution,
            original_line = mark.original_line,
        })
        if mark_id ~= nil then
            created = created + 1
            counts[mark.kind] = (counts[mark.kind] or 0) + 1
        end
    end
    if created == 0 then
        remove_batch(batch)
        return {
            batch_id = nil,
            marks_created = 0,
            counts = counts,
            attribution = attribution,
            skipped_reason = "no_marks_created",
        }
    end
    return {
        batch_id = batch.id,
        marks_created = created,
        counts = counts,
        attribution = attribution,
    }
end

local function create_diff_marks_batch(specs, source)
    local results = {}
    local prepared = {}
    local total = 0
    for index, spec in ipairs(specs) do
        local marks, err = diff_marks(spec.old_lines, spec.new_lines)
        results[index] = {
            batch_id = nil,
            marks_created = 0,
            counts = { added = 0, changed = 0, deleted = 0 },
            attribution = spec.attribution or "external",
        }
        if marks == nil then
            results[index].skipped_reason = err
        elseif #marks == 0 then
            -- No mark needed for an unchanged file.
        elseif #marks > MAX_MARKS_PER_BATCH then
            results[index].skipped_reason = "mark_limit_exceeded"
        else
            total = total + #marks
            table.insert(prepared, { index = index, spec = spec, marks = marks })
        end
    end
    if total == 0 then
        return results
    end
    if total > MAX_MARKS_PER_BATCH then
        for _, entry in ipairs(prepared) do
            results[entry.index].skipped_reason = "mark_limit_exceeded"
        end
        return results
    end
    local attribution = nil
    for _, entry in ipairs(prepared) do
        local current = entry.spec.attribution or "external"
        if attribution == nil then
            attribution = current
        elseif attribution ~= current then
            attribution = "mixed"
        end
    end
    local batch = new_batch(source or "hook", attribution or "external")
    for _, entry in ipairs(prepared) do
        local result = results[entry.index]
        local counts = { added = 0, changed = 0, deleted = 0 }
        local created = 0
        local spec_attribution = entry.spec.attribution or "external"
        local buf = entry.spec.buf
        for _, mark in ipairs(entry.marks) do
            local anchor_line = mark.anchor_line or mark.start_line
            if anchor_line < 0 then
                anchor_line = 0
            end
            local last_row = mark.end_line
            local end_col = nil
            if vim.api.nvim_buf_is_valid(buf) then
                local line_count = vim.api.nvim_buf_line_count(buf)
                anchor_line = math.min(anchor_line, line_count - 1)
                last_row = math.max(anchor_line, math.min(last_row, line_count - 1))
                local line_text = vim.api.nvim_buf_get_lines(buf, last_row, last_row + 1, false)[1] or ""
                end_col = #line_text
            end
            local mark_id = add_mark(batch, buf, anchor_line, 0, last_row, end_col, mark.kind, {
                attribution = spec_attribution,
                original_line = mark.original_line,
            })
            if mark_id ~= nil then
                created = created + 1
                counts[mark.kind] = (counts[mark.kind] or 0) + 1
            end
        end
        if created > 0 then
            result.batch_id = batch.id
            result.marks_created = created
            result.counts = counts
        else
            result.skipped_reason = "no_marks_created"
        end
    end
    if batch.mark_count <= 0 then
        remove_batch(batch)
    end
    return results
end

local function publish_review_batch(findings, source)
    if type(findings) ~= "table" or #findings == 0 then
        return fail("invalid_params", "findings must be a non-empty array")
    end
    local batch = nil
    local created = 0
    local skipped = 0
    local skipped_reasons = {}
    local counts = { review = 0 }
    local review_attribution = "agent"
    for _, finding in ipairs(findings) do
        local path = finding.path
        local buf = path and find_buffer(path) or nil
        if buf == nil or not vim.api.nvim_buf_is_valid(buf) or not vim.api.nvim_buf_is_loaded(buf) then
            skipped = skipped + 1
            skipped_reasons.not_loaded = (skipped_reasons.not_loaded or 0) + 1
        else
            local lines = buffer_lines(buf)
            local line = finding.line
            local character = finding.character or 0
            local line_ok = type(line) == "number" and line % 1 == 0 and line >= 0 and line < #lines
            local text = line_ok and lines[line + 1] or ""
            local char_err = validate_column(text, character)
            if not line_ok or char_err ~= nil then
                skipped = skipped + 1
                skipped_reasons.invalid_range = (skipped_reasons.invalid_range or 0) + 1
            else
                if batch == nil then
                    batch = new_batch(source or "findings", review_attribution)
                end
                if batch.mark_count >= MAX_MARKS_PER_BATCH then
                    skipped = skipped + 1
                    skipped_reasons.mark_limit = (skipped_reasons.mark_limit or 0) + 1
                else
                    local end_line = finding.end_line
                    local end_character = finding.end_character
                    local end_row = line
                    local end_col = character
                    if type(end_line) == "number" then
                        end_row = math.max(line, math.min(end_line, #lines - 1))
                        if type(end_character) == "number" then
                            local end_text = lines[end_row + 1] or ""
                            end_col = math.max(0, math.min(end_character, #end_text))
                        else
                            end_col = #(lines[end_row + 1] or "")
                        end
                    else
                        end_col = #text
                    end
                    local mark_id = add_mark(batch, buf, line, character, end_row, end_col, "review", {
                        attribution = review_attribution,
                        severity = finding.severity,
                        message = finding.message,
                        original_line = line,
                    })
                    if mark_id ~= nil then
                        created = created + 1
                        counts.review = counts.review + 1
                    else
                        skipped = skipped + 1
                        skipped_reasons.invalid_range = (skipped_reasons.invalid_range or 0) + 1
                    end
                end
            end
        end
    end
    if batch ~= nil and created == 0 then
        remove_batch(batch)
        batch = nil
    end
    return ok({
        batch_id = batch and batch.id or nil,
        created = created,
        skipped = skipped,
        counts = counts,
        skipped_reasons = skipped_reasons,
        attribution = review_attribution,
    })
end

local function mark_view(buf, mark_id, meta, extmark)
    local row = extmark[1]
    local col = extmark[2]
    local details = extmark[3] or {}
    local path = vim.api.nvim_buf_is_valid(buf) and vim.api.nvim_buf_get_name(buf) or meta.path
    local view = {
        mark_id = mark_id,
        batch_id = meta.batch_id,
        buffer_id = buf,
        path = path,
        kind = meta.kind,
        line = row,
        character = col,
        attribution = meta.attribution,
        severity = meta.severity,
        message = meta.message,
        original_line = meta.original_line,
    }
    if meta.kind ~= "deleted" then
        if type(details.end_row) == "number" then
            view.end_line = details.end_row
        else
            view.end_line = row
        end
        if type(details.end_col) == "number" then
            view.end_character = details.end_col
        else
            view.end_character = col
        end
    end
    return view
end

local function list_marks(buffer_filter, batch_filter)
    local state = ensure_state()
    local ns = state.namespace
    local marks = {}
    local batches = {}
    local empty_batches = {}
    for _, batch_id in ipairs(state.order) do
        local batch = state.batches[batch_id]
        if batch ~= nil then
            local batch_marks = 0
            for buf, metas in pairs(batch.buffers) do
                if buffer_filter == nil or buffer_filter == buf then
                    local stale = {}
                    if not vim.api.nvim_buf_is_valid(buf) then
                        stale = vim.tbl_keys(metas)
                    else
                        for mark_id, meta in pairs(metas) do
                            local get_ok, extmark = pcall(
                                vim.api.nvim_buf_get_extmark_by_id,
                                buf,
                                ns,
                                mark_id,
                                { details = true }
                            )
                            if get_ok and extmark ~= nil and #extmark > 0 then
                                if batch_filter == nil or batch_id == batch_filter then
                                    local view = mark_view(buf, mark_id, meta, extmark)
                                    view.batch_id = batch.id
                                    table.insert(marks, view)
                                    batch_marks = batch_marks + 1
                                end
                            else
                                table.insert(stale, mark_id)
                            end
                        end
                    end
                    for _, mark_id in ipairs(stale) do
                        metas[mark_id] = nil
                        batch.mark_count = math.max(0, batch.mark_count - 1)
                    end
                    if next(metas) == nil then
                        batch.buffers[buf] = nil
                    end
                end
            end
            if batch.mark_count <= 0 then
                table.insert(empty_batches, batch_id)
            elseif batch_filter == nil or batch.id == batch_filter then
                table.insert(batches, {
                    id = batch.id,
                    source = batch.source,
                    attribution = batch.attribution,
                    mark_count = batch.mark_count,
                })
            end
        end
    end
    for _, batch_id in ipairs(empty_batches) do
        local batch = state.batches[batch_id]
        if batch ~= nil then
            remove_batch(batch)
        else
            for index, id in ipairs(state.order) do
                if id == batch_id then
                    table.remove(state.order, index)
                    break
                end
            end
        end
    end
    table.sort(marks, function(a, b)
        if a.buffer_id ~= b.buffer_id then
            return a.buffer_id < b.buffer_id
        end
        if a.line ~= b.line then
            return a.line < b.line
        end
        if a.character ~= b.character then
            return a.character < b.character
        end
        if a.batch_id ~= b.batch_id then
            return a.batch_id < b.batch_id
        end
        return a.mark_id < b.mark_id
    end)
    return { marks = marks, batches = batches, total = #marks }
end

local function target_mark(action, buffer_filter, batch_filter, mark_id)
    local buf = buffer_filter or vim.api.nvim_get_current_buf()
    local listing = list_marks(buf, batch_filter)
    local marks = listing.marks
    if mark_id ~= nil then
        for _, mark in ipairs(marks) do
            if mark.mark_id == mark_id then
                return mark
            end
        end
        return nil, "mark_not_found"
    end
    if #marks == 0 then
        return nil, "no_marks"
    end
    local cursor_row, cursor_col = 0, 0
    local current_win = vim.api.nvim_get_current_win()
    if vim.api.nvim_win_get_buf(current_win) == buf then
        local pos = vim.api.nvim_win_get_cursor(current_win)
        cursor_row = pos[1] - 1
        cursor_col = pos[2]
    end
    local function after(mark)
        return mark.line > cursor_row or (mark.line == cursor_row and mark.character > cursor_col)
    end
    if action == "next" then
        for _, mark in ipairs(marks) do
            if after(mark) then
                return mark
            end
        end
        return marks[1]
    elseif action == "prev" then
        for index = #marks, 1, -1 do
            local mark = marks[index]
            if mark.line < cursor_row or (mark.line == cursor_row and mark.character < cursor_col) then
                return mark
            end
        end
        return marks[#marks]
    end
    return marks[1]
end

local function clear_marks(batch_filter, buffer_filter, all)
    local state = ensure_state()
    local ns = state.namespace
    local cleared = 0
    local removed_batches = 0
    if batch_filter == nil and not all then
        return fail("invalid_params", "batch_id is required unless all=true")
    end
    local ids = {}
    if batch_filter ~= nil then
        table.insert(ids, batch_filter)
    else
        for _, id in ipairs(state.order) do
            table.insert(ids, id)
        end
    end
    for _, batch_id in ipairs(ids) do
        local batch = state.batches[batch_id]
        if batch ~= nil then
            local buffers = vim.tbl_keys(batch.buffers)
            for _, buf in ipairs(buffers) do
                if buffer_filter == nil or buffer_filter == buf then
                    local metas = batch.buffers[buf] or {}
                    for mark_id in pairs(metas) do
                        remove_extmark(buf, ns, mark_id)
                        metas[mark_id] = nil
                        batch.mark_count = math.max(0, batch.mark_count - 1)
                        cleared = cleared + 1
                    end
                    batch.buffers[buf] = nil
                end
            end
            if batch.mark_count <= 0 then
                remove_batch(batch)
                removed_batches = removed_batches + 1
            end
        end
    end
    return ok({
        cleared_marks = cleared,
        removed_batches = removed_batches,
        remaining_batches = #state.order,
    })
end

local function clear_buffer_modification_marks(buf)
    local state = ensure_state()
    local ns = state.namespace
    local removed = 0
    local empty = {}
    for _, batch_id in ipairs(state.order) do
        local batch = state.batches[batch_id]
        if batch ~= nil and batch.buffers[buf] ~= nil then
            local metas = batch.buffers[buf]
            for mark_id, meta in pairs(metas) do
                if meta.kind ~= "review" then
                    remove_extmark(buf, ns, mark_id)
                    metas[mark_id] = nil
                    batch.mark_count = math.max(0, batch.mark_count - 1)
                    removed = removed + 1
                end
            end
            if next(metas) == nil then
                batch.buffers[buf] = nil
            end
            if batch.mark_count <= 0 then
                table.insert(empty, batch_id)
            end
        end
    end
    for _, batch_id in ipairs(empty) do
        local batch = state.batches[batch_id]
        if batch ~= nil then
            remove_batch(batch)
        end
    end
    return removed
end

local function drop_buffer_marks(buf)
    local state = ensure_state()
    for _, batch_id in ipairs(vim.deepcopy(state.order)) do
        local batch = state.batches[batch_id]
        if batch ~= nil and batch.buffers[buf] ~= nil then
            local metas = batch.buffers[buf]
            for mark_id in pairs(metas) do
                batch.mark_count = math.max(0, batch.mark_count - 1)
                metas[mark_id] = nil
            end
            batch.buffers[buf] = nil
            if batch.mark_count <= 0 then
                remove_batch(batch)
            end
        end
    end
end

local function ensure_autocmds()
    local state = ensure_state()
    if state.augroup_configured then
        return
    end
    local group = vim.api.nvim_create_augroup("NvimMcpReview", { clear = false })
    vim.api.nvim_create_autocmd("BufWritePost", {
        group = group,
        callback = function(event)
            clear_buffer_modification_marks(event.buf)
        end,
    })
    vim.api.nvim_create_autocmd("BufWipeout", {
        group = group,
        callback = function(event)
            drop_buffer_marks(event.buf)
        end,
    })
    state.augroup_configured = true
end

ensure_autocmds()
_G.__nvim_mcp_review_lib = {
    ensure_state = ensure_state,
    verify_attribution = verify_attribution,
    create_diff_batch = create_diff_batch,
    create_diff_marks_batch = create_diff_marks_batch,
    publish_review_batch = publish_review_batch,
    list_marks = list_marks,
    target_mark = target_mark,
    clear_marks = clear_marks,
    clear_buffer_modification_marks = clear_buffer_modification_marks,
}

if params.op == "__define" then
    return ok({ defined = true })
elseif params.op == "publish" then
    return publish_review_batch(params.findings, params.source)
elseif params.op == "list" then
    return ok(list_marks(params.buffer, params.batch_id))
elseif params.op == "target" then
    local action = params.action or "next"
    local mark, err = target_mark(action, params.buffer, params.batch_id, params.mark_id)
    if mark == nil then
        return ok({ action = action, target = nil, status = err or "no_marks" })
    end
    return ok({ action = action, target = mark, status = "found" })
elseif params.op == "clear" then
    return clear_marks(params.batch_id, params.buffer, params.all == true)
end
return fail("invalid_params", "unknown op: " .. tostring(params.op))
