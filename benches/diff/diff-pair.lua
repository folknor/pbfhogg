-- This snapshot workload does not exercise verbose sequence budgeting;
-- diff-verbose-budget does, on synthetic ways.
--
-- diff-pair: typed diff-snapshots, two independently resolved inputs, with
-- no merge, and cache preparation only with --cache. Text suppresses common lines; OSC uses
-- iteration scratch. --output-name selects the filename, including the
-- suffix that selects gzip for OSC. Same-file pairs are allowed.
-- Both variant params must match; supply both for non-indexed input because
-- param defaults cannot depend on another param. Binding both files keeps
-- their reservations, digests and pairing in brokkr's input machinery.
-- measured = true ranks iterations by the diff child. Profiling and stops
-- apply only to it. Outputs live under host scratch's bench-iterations.
-- Existing diff-text and diff-unindexed retain their fixed cache workloads.
--
--   brokkr bench --dry-run diff-pair --from base --to twin --format default,osc
--   brokkr bench --hotpath diff-pair --from base --to 20260411
local diff = require("diff")

function validate(params, keys)
    diff.validate(params)
    if keys.variant ~= keys["to-variant"] then fail("--variant and --to-variant must match") end
    if params.type and params.format == "osc" then fail("--type is text-only: diff refuses it with OSC output") end
end

function preflight(params)
    if params.cache ~= "none" then
        for _, f in ipairs({ params.variant.file, params["to-variant"].file }) do
            local why = page_cache(f, params.cache)
            if why then fail(why) end
        end
    end
end

function bench(params)
    local old = params.variant
    local new = params["to-variant"]
    record.meta = { to_snapshot_file = new.file.path:match("[^/]+$"),
        to_snapshot_file_mb = filesize(new.file) / 1000000 }
    return diff.run(params, old.file, new.file, params["output-name"])
end
