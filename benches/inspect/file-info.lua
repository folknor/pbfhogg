-- file-info: the typed `brokkr inspect` workload, one child per iteration.
-- Metadata, extended metadata, nodes and tags share the typed defaults;
-- tags always uses --min-count 999999999 to avoid sorting/printing rows.
-- --warm-inputs yes warms and checks the PBF under the bench lock.
-- --cache cold or warm has brokkr put the input's page cache in that state
-- before the child and refuse the iteration otherwise (`brokkr man bench
-- page-cache`), and the result is then the child's wall alone.
-- Child wall matches the typed workload; iteration
-- wall also includes Lua bookkeeping. Profiling and marker stops combine.
--
-- --expr takes one whole expression per flag, commas included, in order.
-- --force-nodes yes runs node statistics on input without indexdata.
-- Features live in the registry; unsupported writer flags are refused.
--
--   brokkr bench --dry-run file-info --mode tags --expr 'a=b,c'
--   brokkr bench --alloc file-info --mode tags --expr 'a=b,c'

local stops = require("stop")
local profiling = require("profiling")

function validate(params)
    if params.mode ~= "tags" and (params.type or params.expr) then
        fail("--type and expressions require --mode tags")
    end
    -- --jobs is a u64 by its typed domain in the registry.
    if params.jobs and params.mode ~= "nodes" and params.mode ~= "tags" then
        fail("--jobs requires --mode nodes or tags")
    end
    if params["force-nodes"] == "yes" and params.mode ~= "nodes" then
        fail("--force-nodes yes requires --mode nodes")
    end
    for _, expr in ipairs(params.expr or {}) do
        if type(expr) ~= "string" or expr:sub(1, 1) == "-" or expr:find("%z") then
            fail("expressions must be strings without NUL and must not start with '-'")
        end
    end
    if params.cache ~= "none" and params["warm-inputs"] == "yes" then
        fail("--cache refuses --warm-inputs yes")
    end
    stops.resolve(params.stop)
end

function preflight(params)
    if params.cache ~= "none" then
        local why = page_cache(params.variant.file, params.cache)
        if why then fail(why) end
    end
end

function bench(params)
    -- Before 9c4d6c81 a bare `inspect tags` and every expression without `=`
    -- counted key=value pairs, not keys, so under --commit the same params
    -- would pair two workloads. Only pair expressions (`*=*` is the bare pair
    -- count) mean the same on both sides; anything else is refused there.
    if params.mode == "tags" and not since("9c4d6c81") then
        local exprs = params.expr or {}
        if #exprs == 0 then
            fail("before 9c4d6c81 a bare inspect tags counted key=value pairs, not keys; use --expr '*=*'")
        end
        for _, expr in ipairs(exprs) do
            if not expr:find("=", 1, true) then
                fail("before 9c4d6c81 an expression without = counted key=value pairs, not keys: " .. expr)
            end
        end
    end
    local args = { "inspect" }
    if params.mode == "tags" then table.insert(args, "tags") end
    table.insert(args, params.variant.file)
    if params.mode == "tags" then
        for _, expr in ipairs(params.expr or {}) do table.insert(args, expr) end
        table.insert(args, { type = params.type, ["min-count"] = "999999999" })
    end
    table.insert(args, {
        nodes = params.mode == "nodes",
        extended = params.mode == "extended",
        jobs = params.jobs,
        force = params["force-nodes"] == "yes",
        ["direct-io"] = params["direct-io"] == "yes",
    })
    local options = profiling.options("inspect", params.stop)
    if params["warm-inputs"] == "yes" then options.warm = { params.variant.file } end
    if params.cache ~= "none" then
        options[params.cache] = { params.variant.file }
        options.measured = true
    end
    local r = binary_with(options, table.unpack(args)):ok()
    record.summary = r.stderr
    if r.stopped_at then
        record.stopped_at = r.stopped_at
        return "stopped"
    end
end
