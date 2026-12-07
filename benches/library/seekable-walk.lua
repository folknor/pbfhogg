-- seekable-walk: one walk of the input from start to end through the public
-- BlobReader::seekable_from_path, the seekable reader a library user opens
-- from a path. Builds the pbfhogg-bench package's instruments, not the
-- pbfhogg CLI. --walk headers passes every payload with
-- next_header_skip_blob; --walk frames reads every frame whole through the
-- iterator. The instrument names only those calls, so under --commit it
-- measures whatever transport the constructor gives on that revision.
--
-- --cache cold or warm has brokkr put the input's page cache in that state
-- before the child and refuse the iteration otherwise (`brokkr man bench
-- page-cache`); the result is then the child's wall. Read the bytes the
-- walk took from the device in the sidecar (`--samples --fields t,rd`).
-- The child reports frames=, payload_bytes= (declared, headers walk only)
-- and elapsed_ms=; a frame error fails the run.
--
--   brokkr bench --dry-run seekable-walk --dataset germany --walk headers --cache cold

function preflight(params)
    if params.cache ~= "none" then
        local why = page_cache(params.variant.file, params.cache)
        if why then fail(why) end
    end
end

function bench(params)
    local options = { measured = true, reads = { params.variant.file } }
    if params.cache ~= "none" then
        options[params.cache] = { params.variant.file }
    end
    local r = binary_with(options, "seekable-walk", params.variant.file, {
        walk = params.walk,
    }):ok()

    local fields = { frames = true, payload_bytes = true, elapsed_ms = true }
    local child = {}
    for line in string.gmatch(r.stderr, "[^\r\n]+") do
        local key, value = string.match(line, "^([%w_]+)=(%d+)$")
        if key and fields[key] then
            if child[key] ~= nil then fail("duplicate field: " .. key) end
            child[key] = tonumber(value)
        end
    end
    for key in pairs(fields) do
        if child[key] == nil then fail("missing field: " .. key) end
    end
    if child.frames == 0 then fail("the walk read no frames") end
    record.child = child
end
