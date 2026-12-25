-- merge-workload: typed merge's synthetic workload, without cache preparation.
-- Builds the pbfhogg-bench package's instruments and runs their merge, the
-- library's apply-changes merge; a --commit before that package existed
-- fails at the build. Each selected matrix value is an arm with one
-- measured child: --io picks the output backend, and a comma list fans it,
-- one arm per backend. A matched backend comparison interleaves them as
-- brokkr --rounds competitors, so neither backend always runs second on
-- the drive state the other left (nothing here prepares the page cache or
-- the drive, so it is interleaved under the host state the run finds):
--
--   brokkr bench --rounds 4 --versus io merge-workload --osc-seq N --io buffered,uring
--
-- Child elapsed_ms (which stops where publication begins) is retained
-- separately; the child's wall, publication included, is the iteration
-- result.
-- Outputs and staging live under host scratch's bench-iterations directory.
-- Stops return a stopped verdict; their outputs are incomplete.
-- Build overrides, commits and iteration counts belong to the bench runner.
-- The default build enables linux-io-uring even for buffered-only arms.
-- Override bench features in config when matching a typed non-uring build.
-- OSC selection is primary-only, as in the typed merge runner.
--
--   brokkr bench --dry-run merge-workload
--   brokkr bench --alloc merge-workload

local osc_keys = require("osc")
local workload = require("workload")
local profiling = require("profiling")
local compression = require("compression")

function validate(params, keys)
    osc_keys.validate(keys["osc-seq"])
    workload.validate(params)
    if #params["osc-seq"] ~= 1 then fail("--osc-seq must select exactly one sequence") end
end

function bench(params)
    local mode = params.io
    local out = output(mode .. ".osm.pbf")
    local options = profiling.options(mode, params.stop)
    options.measured = true
    local r = binary_with(options,
        "merge", params.variant.file, params["osc-seq"][1].file,
        { output = out, compression = compression.parse(params.compressions),
          ["io-mode"] = mode, ["staging-dir"] = scratch(mode) }):ok()
    local cell = workload.result(r, params)
    cell.io = mode
    if not r.stopped_at then cell.output_bytes = filesize(out) end
    -- One cell, kept as a list so readers of earlier records keep their shape.
    record.cells = { cell }
    if r.stopped_at then return "stopped" end
end
