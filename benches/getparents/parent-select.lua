-- parent-select: the typed `brokkr getparents` workload, one child per iteration.
-- Use dataset-level getparents_ids even for snapshots, otherwise this
-- script's fixed Denmark IDs. Preserve their order and canonicalize leading
-- zeros without converting 64-bit IDs to Lua numbers. The list is not a bound
-- param, so it does not split pairing; record.ids keeps the IDs a run used.
-- No cache preparation by default; --cache cold or warm has brokkr put the
-- input's page cache in that state before the child and refuse the iteration
-- otherwise (`brokkr man bench page-cache`), and the result is then the
-- child's wall alone. Child wall matches the typed workload; with --cache
-- none the result is the iteration wall, which includes Lua bookkeeping. Output is iteration-owned under
-- bench-iterations on the host's resolved scratch.
-- Profiling and marker stops combine; a stop makes no complete-run claim.
-- io_uring is absent because typed getparents refuses it too. Build features,
-- commit selection and iteration counts belong to the bench runner.
--
--   brokkr bench --dry-run parent-select --direct-io yes
--   brokkr bench --alloc parent-select --compression zstd:1

local DEFAULT_IDS = { "n115722", "n115723", "w2080" }

local function selected_ids(params)
    local ids = {}
    for _, id in ipairs(params.dataset.getparents_ids or DEFAULT_IDS) do
        local digits = id:sub(2):gsub("^0+", "")
        if digits == "" then digits = "0" end
        table.insert(ids, id:sub(1, 1) .. digits)
    end
    return ids
end

local compression = require("compression")
local stops = require("stop")
local profiling = require("profiling")

function validate(params)
    compression.parse(params.compression)
    stops.resolve(params.stop)
end

function preflight(params)
    if params.cache ~= "none" then
        local why = page_cache(params.variant.file, params.cache)
        if why then fail(why) end
    end
end

function bench(params)
    local ids = selected_ids(params)
    local args = { "getparents", params.variant.file }
    for _, id in ipairs(ids) do table.insert(args, id) end
    table.insert(args, {
        output = output("parents.pbf"),
        ["direct-io"] = params["direct-io"] == "yes",
        ["add-self"] = params["add-self"] == "yes",
        compression = compression.parse(params.compression),
    })
    local options = profiling.options("getparents", params.stop)
    if params.cache ~= "none" then
        options[params.cache] = { params.variant.file }
        options.measured = true
    end
    local r = binary_with(options, table.unpack(args)):ok()
    record.ids = ids
    record.summary = r.stderr
    if params.verbose == "yes" then
        print(r.stdout)
        print(r.stderr)
    end
    if r.stopped_at then
        record.stopped_at = r.stopped_at
        return "stopped"
    end
end
