-- id-select: the typed `brokkr getid` workload, one child per iteration.
-- Use dataset-level getid_ids even for snapshots, otherwise this script's
-- fixed Denmark IDs. Keep their order and canonicalize leading zeros without
-- converting 64-bit IDs to Lua numbers. The list is not a bound param, so it
-- does not split pairing; record.ids keeps the IDs a run used (empty when
-- --id-osm-file supplies them).
-- --ids-dataset and --id-osm-file select a PBF ID list instead.
-- --warm-inputs yes warms and checks both PBF inputs under the bench lock.
-- --cache cold or warm has brokkr put the selection target's page cache in
-- that state before the child; the result is then the child's wall alone.
-- Child wall matches the typed workload; iteration
-- wall also includes Lua bookkeeping. Output is iteration-owned under
-- bench-iterations on the host's resolved scratch.
-- Profiling and marker stops combine; a stop makes no complete-run claim.
-- io_uring is absent because typed getid refuses it too. Build features,
-- commit selection and iteration counts belong to the bench runner.
--
--   brokkr bench --dry-run id-select --add-referenced yes
--   brokkr bench --alloc id-select --invert yes --compression zstd:1

local DEFAULT_IDS = {
    "n115722", "n115723", "n115724", "w2080", "w2081", "w2082",
    "r174", "r213", "r339",
}

local function selected_ids(params)
    local ids = {}
    for _, id in ipairs(params.dataset.getid_ids or DEFAULT_IDS) do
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
    if params["ids-dataset"] and not params["id-osm-file"] then
        fail("--ids-dataset requires --id-osm-file")
    end
    if params["add-referenced"] == "yes" and params.invert == "yes" then
        fail("--add-referenced and --invert are mutually exclusive")
    end
    if params.cache ~= "none" and params["warm-inputs"] == "yes" then
        fail("--cache and --warm-inputs are mutually exclusive")
    end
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
    local id_pbf = params["id-osm-file"]
    local ids = id_pbf and {} or selected_ids(params)
    local args = { "getid", params.variant.file }
    for _, id in ipairs(ids) do table.insert(args, id) end
    table.insert(args, {
        output = output("selected.pbf"),
        ["id-osm-file"] = id_pbf and id_pbf.file or nil,
        ["add-referenced"] = params["add-referenced"] == "yes",
        invert = params.invert == "yes",
        ["direct-io"] = params["direct-io"] == "yes",
        force = params.force == "yes",
        compression = compression.parse(params.compression),
    })
    local options = profiling.options("getid", params.stop)
    if params["warm-inputs"] == "yes" then
        options.warm = { params.variant.file }
        if id_pbf then options.warm[2] = id_pbf.file end
    end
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
