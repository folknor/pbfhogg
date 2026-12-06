-- embed-locations: typed add-locations-to-ways. No cache preparation by
-- default; --cache cold or warm has brokkr put the input's page cache in that
-- state before the child and refuse the iteration otherwise (`brokkr man
-- bench page-cache`), and the result is then the child's wall alone.
-- Omitted index type and compression keep the built revision's defaults.
-- sparse, external and auto share the same flags; pbfhogg judges unsupported
-- combinations and input eligibility, just as it does for the typed runner.
-- inject-prepass emits the opt-in, osmium-incompatible wire extensions.
-- ignore-missing-nodes additionally exposes pbfhogg's missing-reference policy;
-- the typed runner does not currently expose it. Omit it for older commits.
-- Output and declared --tmp-dir scratch live under the host scratch's
-- bench-iterations, isolated per iteration, including planet external joins.
-- Profiling and marker stops combine; stopped output is not a complete PBF.
-- FOO, -FOO and -FOO_END resolve to FOO_END; FOO_END stays verbatim.
-- Build overrides, commits and iteration counts belong to the bench runner.
-- --fstrim yes trims the scratch filesystem before every iteration, outside
-- the wall (brokkr's fstrim hook). A planet external join writes about
-- 315 GB of scratch per iteration and the next iteration's wall follows the
-- drive state that leaves; reference/performance/add-locations-to-ways.md
-- has the measured chain. Every competitor of a --rounds workload must
-- answer alike, so the param is explicit, never derived from --index-type.
--
--   brokkr bench --dry-run embed-locations --index-type sparse,external,auto
--   brokkr bench --iterations 1 embed-locations --dataset planet --index-type external --fstrim yes
--   brokkr bench --alloc embed-locations --index-type external --stop -ALTW_EXT
--   prlimit --nofile=1024:1024 -- brokkr bench embed-locations --index-type external --nofile 1024

local compression = require("compression")
local stops = require("stop")
local profiling = require("profiling")

function validate(params)
    compression.parse(params.compression)
    stops.resolve(params.stop)
    if params.nofile and params["index-type"] ~= "external" then
        fail("--nofile requires --index-type external")
    end
end

function fstrim(params)
    return params.fstrim == "yes"
end

function preflight(params)
    if params.cache ~= "none" then
        local why = page_cache(params.variant.file, params.cache)
        if why then fail(why) end
    end
    if not params.nofile then return end
    local r = binary_with({program = "sh"}, "-c", "ulimit -Hn"):ok()
    local limit = r.stdout:match("%S+") or "unknown"
    if tonumber(limit) ~= tonumber(params.nofile) then
        local n = tostring(params.nofile)
        fail("--nofile " .. n .. " requires matching inherited hard limit (have " .. limit
            .. "); launch brokkr with prlimit --nofile=" .. n .. ":" .. n .. " -- brokkr bench ...")
    end
end

function bench(params)
    local options = profiling.options("altw", params.stop)
    if params.cache ~= "none" then
        options[params.cache] = { params.variant.file }
        options.measured = true
    end
    local out = output("locations.osm.pbf")
    local r = binary_with(options, "add-locations-to-ways", params.variant.file, {
        output = out,
        overwrite = true,
        force = params["force-altw"] == "yes",
        ["index-type"] = params["index-type"],
        ["inject-prepass"] = params["inject-prepass"] == "yes",
        ["keep-untagged-nodes"] = params["keep-untagged-nodes"] == "yes",
        ["ignore-missing-nodes"] = params["ignore-missing-nodes"] == "yes",
        ["tmp-dir"] = scratch("altw"),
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
    record.output_bytes = filesize(out)
end
