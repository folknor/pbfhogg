-- apply-backlog: merge consecutive OSCs into one gzip OSC, then apply it.
-- The merge retains every change. Both measured commands use their defaults.
-- With --prepare-osc, one earlier apply advances the registered base before
-- the catch-up starts. Brokkr's block wall includes this setup child. Read
-- the merge and final apply child walls and start offsets for catch-up wall.
-- The final apply's APPLY_OSC_INGEST span covers parsing and sorting the OSC.
-- All files are iteration-owned. A marker stop leaves incomplete output.
--
--   brokkr bench --iterations 1 apply-backlog --dataset planet --prepare-osc 4913 --osc 4914..4920

local osc_keys = require("osc")
local stops = require("stop")
local profiling = require("profiling")

function validate(params, keys)
    osc_keys.validate(keys["prepare-osc"])
    osc_keys.validate(keys.osc)
    stops.resolve(params.stop)
    local seq = params.variant.seq
    if type(seq) ~= "number" then fail("--variant must have a configured replication sequence (seq)") end
    if keys["prepare-osc"] then
        seq = seq + 1
        if tonumber(keys["prepare-osc"]) ~= seq then fail("--prepare-osc must select sequence " .. seq) end
    end
    if #keys.osc < 2 then fail("--osc must select at least two sequences") end
    for i, key in ipairs(keys.osc) do
        local expected = seq + i
        if tonumber(key) ~= expected then
            fail("--osc must be consecutive and in order: expected " .. expected .. ", got " .. key)
        end
    end
end

function bench(params, keys)
    local base = params.variant.file
    if params["prepare-osc"] then
        local prepared = output("prepared.osm.pbf")
        binary("apply-changes", base, params["prepare-osc"].file, {
            output = prepared,
            ["output-header"] = "osmosis_replication_sequence_number=" .. keys["prepare-osc"],
        }):ok()
        base = prepared
    end

    local merged = output("merged.osc.gz")
    local args = { "merge-changes" }
    for _, osc in ipairs(params.osc) do args[#args + 1] = osc.file end
    args[#args + 1] = { output = merged, ["tmp-dir"] = scratch("merge") }
    binary_with({ hotpath = "merge" }, table.unpack(args)):ok()

    local out = output("applied.osm.pbf")
    local options = profiling.options("apply", params.stop)
    options.reads = { base, merged }
    local applied = binary_with(options, "apply-changes", base, merged, { output = out }):ok()
    if applied.stopped_at then
        record.stopped_at = applied.stopped_at
        return "stopped"
    end
    record.output_bytes = filesize(out)
end
