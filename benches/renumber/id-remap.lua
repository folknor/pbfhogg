-- id-remap: the typed `brokkr renumber` workload, one child per iteration.
-- Use the binary's default start IDs and external renumber path, as the
-- typed runner does; it exposes no start-ID or scratch-directory option.
-- No cache preparation by default; --cache cold or warm has brokkr put the
-- input's page cache in that state before the child and refuse the iteration
-- otherwise (`brokkr man bench page-cache`), and the result is then the
-- child's wall alone. Child wall matches the typed workload; with --cache
-- none the result is the iteration wall, which includes Lua bookkeeping.
-- Output is iteration-owned under
-- bench-iterations on the host's resolved scratch. Compression is omitted by
-- default so the built revision chooses its own default. Explicit
-- compression values are forwarded unchanged.
-- Profiling and marker stops combine; a stop makes no complete-run claim.
-- io_uring is absent because the typed command refuses it. Build features,
-- commit selection and iteration counts belong to the bench runner.
--
--   brokkr bench --dry-run id-remap --direct-io yes
--   brokkr bench --alloc id-remap --compression zstd:1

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
    local options = profiling.options("renumber", params.stop)
    if params.cache ~= "none" then
        options[params.cache] = { params.variant.file }
        options.measured = true
    end
    local r = binary_with(options, "renumber", params.variant.file, {
        output = output("renumbered.pbf"),
        ["direct-io"] = params["direct-io"] == "yes",
        compression = compression.parse(params.compression),
    }):ok()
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
