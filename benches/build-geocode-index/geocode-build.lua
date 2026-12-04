-- geocode-build: the typed build-geocode-index workload, one child per
-- iteration. No cache preparation by default; --cache cold or warm has brokkr
-- put the input's page cache in that state before the child and refuse the
-- iteration otherwise (`brokkr man bench page-cache`), and the result is then
-- the child's wall alone. Always passes --force, matching the
-- typed runner's overwrite and allow-unindexed behavior on every revision.
-- The output directory is fresh; scratch and output live under the host's
-- scratch at bench-iterations and are removed when the iteration ends.
-- direct I/O is forwarded. Profiling and marker stops combine.
-- Build overrides, commits and iteration counts belong to the bench runner.
--
--   brokkr bench --dry-run geocode-build --variant raw --direct-io yes
--   brokkr bench --alloc geocode-build --stop -GEOCODE_PASS2

local stops = require("stop")
local profiling = require("profiling")

function validate(params)
    stops.resolve(params.stop)
end

function preflight(params)
    if params.cache ~= "none" then
        local why = page_cache(params.variant.file, params.cache)
        if why then fail(why) end
    end
end

function bench(params)
    local options = profiling.options("build-geocode-index", params.stop)
    if params.cache ~= "none" then
        options[params.cache] = { params.variant.file }
        options.measured = true
    end
    local r = binary_with(options, "build-geocode-index", params.variant.file, {
        ["output-dir"] = output("geocode-index"),
        ["tmp-dir"] = scratch("geocode"),
        force = true,
        ["direct-io"] = params["direct-io"] == "yes",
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
