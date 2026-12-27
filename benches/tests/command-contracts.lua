-- Argument-heavy scripts: use synthetic files and mocked child responses only.
local DATA = project_root .. "/data/"
local HOST = { datasets = { fixture = {
    pbf = { indexed = { file = "base.pbf" } },
    polygon = { city = { file = "city.geojson" } },
    osc = { ["9"] = { file = "9.osc.gz" }, ["10"] = { file = "10.osc.gz" } },
}, ids = { pbf = { indexed = { file = "ids.pbf" } } } } }
local function invoke(name, args, calls, keys_counted, preflight_calls)
    local params = { "--dataset", "fixture" }
    for _, arg in ipairs(args) do params[#params + 1] = arg end
    -- files holds only the inputs this arm binds.
    local files = {}
    local osc_input = false
    for i, arg in ipairs(params) do
        if arg == "--input-kind" and params[i + 1] == "osc" then osc_input = true end
    end
    if name ~= "merge-diffs" and not osc_input then files[DATA .. "base.pbf"] = "base" end
    for i, arg in ipairs(params) do
        if arg == "--polygon" then files[DATA .. "city.geojson"] = "{}" end
        if arg == "--id-osm-file" then files[DATA .. "ids.pbf"] = "ids" end
        if arg == "--osc" or (arg == "--input" and osc_input) then
            for seq in params[i + 1]:gmatch("%d+") do
                files[DATA .. seq .. ".osc.gz"] = seq
            end
        end
    end
    return run { bench = name, program = "pbfhogg", host = HOST, params = params,
        files = files, calls = calls, preflight_calls = preflight_calls,
        since = { ["9c4d6c81"] = keys_counted ~= false } }
end
local function has(argv, key, value)
    for i, arg in ipairs(argv) do
        if arg == key and (value == nil or argv[i + 1] == value) then return true end
    end
    return false
end
local function contains(argv, key, value)
    assert(has(argv, key, value), table.concat(argv, " "))
end

test("embed-locations forwards force on the sparse route", function()
    local args = { "--index-type", "sparse", "--force-altw", "yes" }
    local r = invoke("embed-locations", args, { { outputs = { ["locations.osm.pbf"] = "pbf" } } })
    assert(r.outcome == "completed", r.reason)
    local argv = r.calls[1].argv
    contains(argv, "--index-type", "sparse")
    contains(argv, "--force")
    assert(not has(argv, "--inject-prepass"))
end)

test("embed-locations checks the hard fd cap without forwarding the bench param", function()
    local args = { "--index-type", "external", "--nofile", "1024" }
    local r = invoke("embed-locations", args, { { outputs = { ["locations.osm.pbf"] = "pbf" } } },
        nil, { { stdout = "1024\n" } })
    assert(r.outcome == "completed", r.reason)
    assert(r.preflight_calls[1].program == "sh")
    contains(r.preflight_calls[1].argv, "-c", "ulimit -Hn")
    assert(not has(r.calls[1].argv, "--nofile"))
end)

test("embed-locations refuses a mismatched hard fd cap", function()
    local r = invoke("embed-locations", { "--index-type", "external", "--nofile", "1024" },
        {}, nil, { { stdout = "4096\n" } })
    assert(r.stage == "preflight", r.stage)
    assert(r.outcome == "refused", r.reason)
    assert(r.reason:find("have 4096", 1, true), r.reason)
end)

local cases = {
    { name = "geocode-build", command = "build-geocode-index",
        args = { "--direct-io", "yes" },
        flags = { { "--force" }, { "--direct-io" }, { "--output-dir" }, { "--tmp-dir" } } },
    { name = "id-remap", command = "renumber",
        args = { "--direct-io", "yes", "--compression", "zstd:1" },
        flags = { { "--direct-io" }, { "--compression", "zstd:1" }, { "--output" } } },
    { name = "id-select", command = "getid",
        args = { "--add-referenced", "yes", "--direct-io", "yes", "--force", "yes" },
        flags = { { "--add-referenced" }, { "--direct-io" }, { "--force" }, { "--output" } } },
    { name = "parent-select", command = "getparents",
        args = { "--compression", "zstd:1", "--add-self", "yes" },
        flags = { { "--compression", "zstd:1" }, { "--add-self" }, { "--output" } } },
    { name = "perturb-pbf", command = "degrade", out = "degrade.pbf",
        args = { "--strip-indexdata", "yes", "--strip-locations", "yes", "--unsort", "yes", "--io-uring", "yes" },
        flags = { { "--strip-indexdata" }, { "--strip-locations" }, { "--unsort" }, { "--io-uring" }, { "--overwrite" } } },
    { name = "perturb-pbf", command = "degrade", out = "degrade.pbf",
        args = { "--unsort-intra", "yes" }, flags = { { "--unsort-intra" } } },
    { name = "reencode-pbf", command = "repack", out = "repack.pbf",
        args = { "--elements-per-blob", "17", "--force-repack", "yes", "--io-uring", "yes" },
        flags = { { "--elements-per-blob", "17" }, { "--force" }, { "--io-uring" }, { "--overwrite" } } },
    { name = "region-extract", command = "extract", out = "smart.osm.pbf",
        args = { "--bbox", "0,0,1,1", "--strategy", "smart", "--io-uring", "yes" },
        flags = { { "-b=0,0,1,1" }, { "--smart" }, { "--io-uring" }, { "--overwrite" } } },
    { name = "sort-pbf", command = "sort", out = "sorted.pbf",
        args = { "--force-sort", "yes", "--direct-io", "yes", "--io-uring", "yes", "--compression", "zstd:1" },
        flags = { { "--force" }, { "--direct-io" }, { "--io-uring" }, { "--compression", "zstd:1" } } },
    { name = "time-snapshot", command = "time-filter",
        args = { "--direct-io", "yes", "--compression", "zstd:1" },
        flags = { { "2024-01-01T00:00:00Z" }, { "--direct-io" }, { "--compression", "zstd:1" } } },
    { name = "copy-pbf", command = "cat", out = "cat.pbf",
        args = { "--type", "way", "--clean", "yes", "--direct-io", "yes", "--compression", "zstd:1" },
        flags = { { "--type", "way" }, { "--clean", "version" }, { "--direct-io" }, { "--compression", "zstd:1" } } },
    { name = "apply-diff", command = "apply-changes", out = "applied.osm.pbf",
        args = { "--osc", "10", "--locations-on-ways", "yes", "--jobs", "2", "--io-uring", "yes" },
        flags = { { "--locations-on-ways" }, { "--jobs", "2" }, { "--io-uring" } } },
    { name = "embed-locations", command = "add-locations-to-ways", out = "locations.osm.pbf",
        args = { "--index-type", "external", "--inject-prepass", "yes",
            "--keep-untagged-nodes", "yes", "--ignore-missing-nodes", "yes", "--direct-io", "yes" },
        flags = { { "--index-type", "external" }, { "--inject-prepass" },
            { "--keep-untagged-nodes" }, { "--ignore-missing-nodes" }, { "--direct-io" }, { "--tmp-dir" } } },
    { name = "tag-select", command = "tags-filter",
        args = { "--filter", "w/highway=primary,secondary", "--invert-match", "yes", "--remove-tags", "yes", "--jobs", "2" },
        flags = { { "--invert-match" }, { "--remove-tags" }, { "--jobs", "2" } } },
    { name = "file-info", command = "inspect",
        args = { "--mode", "tags", "--type", "way", "--expr", "a=b,c", "--expr", "x=y", "--jobs", "2" },
        flags = { { "--type", "way" }, { "--min-count", "999999999" }, { "--jobs", "2" } } },
    { name = "merge-diffs", command = "merge-changes", out = "merged.osc.gz",
        args = { "--osc", "10", "--osc", "9" }, flags = { { "--tmp-dir" }, { "--overwrite" } } },
}
for _, case in ipairs(cases) do
    test(case.name .. " forwards selected arguments and records completion", function()
        local outputs = {}
        if case.out then outputs[case.out] = "abc" end
        local r = invoke(case.name, case.args, { { stderr = "summary", outputs = outputs } })
        assert(r.outcome == "completed", r.reason)
        assert(#r.calls == 1)
        local argv = r.calls[1].argv
        assert(argv[1] == case.command)
        for _, flag in ipairs(case.flags) do contains(argv, table.unpack(flag)) end
        if case.name == "region-extract" then
            assert(#r.record.strategies == 1)
            assert(r.record.strategies[1].summary == "summary")
            assert(r.record.strategies[1].output_bytes[1] == 3)
        else
            assert(r.record.summary == "summary")
            if case.out then assert(r.record.output_bytes == 3) end
        end
        if case.name == "embed-locations" then assert(not has(argv, "--force")) end
        if case.name == "id-select" or case.name == "parent-select" then
            assert(argv[3] == "n115722" and argv[4] == "n115723")
            assert(r.record.ids[1] == "n115722")
        end
        if case.name == "merge-diffs" then
            assert(argv[2] == DATA .. "10.osc.gz" and argv[3] == DATA .. "9.osc.gz")
        elseif case.name == "apply-diff" then
            assert(argv[2] == DATA .. "base.pbf" and argv[3] == DATA .. "10.osc.gz")
        elseif case.name == "tag-select" then
            assert(argv[3] == "w/highway=primary,secondary")
            assert(not has(argv, "--input-kind"))
        elseif case.name == "file-info" then
            assert(argv[2] == "tags" and argv[4] == "a=b,c" and argv[5] == "x=y")
        end
    end)
    test(case.name .. " stops without reading incomplete output", function()
        local args = { table.unpack(case.args) }
        args[#args + 1] = "--stop"; args[#args + 1] = "=CONTRACT_POINT"
        local r = invoke(case.name, args, { { stopped_at = "CONTRACT_POINT" } })
        assert(r.outcome == "completed", r.reason)
        assert(r.verdict == "stopped")
        if case.name == "region-extract" then
            assert(r.record.strategies[1].stopped_at == "CONTRACT_POINT")
            assert(r.record.strategies[1].output_bytes == nil)
        else
            assert(r.record.stopped_at == "CONTRACT_POINT")
        end
        assert(r.record.output_bytes == nil)
        assert(r.calls[1].stop_at == "CONTRACT_POINT")
    end)
    test(case.name .. " rejects completion before the requested stop", function()
        local args = { table.unpack(case.args) }
        args[#args + 1] = "--stop"; args[#args + 1] = "=CONTRACT_POINT"
        local r = invoke(case.name, args, { { exit = 0 } })
        assert(r.outcome == "failed", r.outcome)
        assert(r.reason:find("stop_at marker CONTRACT_POINT", 1, true), r.reason)
    end)
    test(case.name .. " rejects child failure", function()
        local r = invoke(case.name, case.args, { { exit = 2, stderr = "child failed" } })
        assert(r.outcome == "failed", r.outcome)
    end)
end

test("region-extract forces only dependency children in the all strategy", function()
    local args = { "--bbox", "0,0,1,1", "--strategy", "all", "--force-extract", "yes" }
    local r = invoke("region-extract", args, {
        { outputs = { ["simple.osm.pbf"] = "a" } },
        { outputs = { ["complete.osm.pbf"] = "b" } },
        { outputs = { ["smart.osm.pbf"] = "c" } },
    })
    assert(r.outcome == "completed", r.reason)
    assert(#r.calls == 3)
    assert(not has(r.calls[1].argv, "--force"))
    contains(r.calls[2].argv, "--force")
    contains(r.calls[3].argv, "--force")
end)

test("region-extract appends explicit bboxes in flag order", function()
    local args = { "--mode", "multi", "--strategy", "simple", "--regions", "1",
        "--bbox", "0,0,1,1", "--region-bbox", "-1,-1,2,2", "--region-bbox", "0.5,0,1.5,1" }
    local r = invoke("region-extract", args, { { outputs = {
        ["simple-strip-0.osm.pbf"] = "a",
        ["simple-bbox-1.osm.pbf"] = "bb",
        ["simple-bbox-2.osm.pbf"] = "ccc",
    } } })
    assert(r.outcome == "completed", r.reason)
    assert(#r.calls == 1)
    local call = r.calls[1]
    contains(call.argv, "--config")
    assert(#call.writes == 3)
    local sizes = r.record.strategies[1].output_bytes
    assert(#sizes == 3 and sizes[1] == 1 and sizes[2] == 2 and sizes[3] == 3)
end)

test("region-extract writes a polygon-only config without a dataset bbox", function()
    local r = invoke("region-extract", { "--mode", "multi", "--regions", "0", "--polygon", "city" },
        { { outputs = { ["simple-polygon-1.osm.pbf"] = "pbf" } } })
    assert(r.outcome == "completed", r.reason)
    assert(#r.calls == 1 and #r.calls[1].writes == 1)
    assert(#r.calls[1].reads == 2)
    assert(#r.record.strategies[1].output_bytes == 1)
end)

-- Params a bench does not declare are refused by brokkr's binding, before
-- any child: the benches carry no refusal-only params of their own.
for _, case in ipairs({
    { "embed-locations", { "--io-uring", "yes" } },
    { "geocode-build", { "--io-uring", "yes" } },
    { "geocode-build", { "--compression", "none" } },
    { "merge-diffs", { "--osc", "9", "--compression", "none" } },
    { "merge-diffs", { "--osc", "9", "--direct-io", "no" } },
    { "tag-select", { "--io-uring", "no" } },
    { "diff-applied", { "--osc", "9", "--keep-cache", "no" } },
}) do
    test(case[1] .. " refuses undeclared " .. case[2][#case[2] - 1], function()
        local r = invoke(case[1], case[2], {})
        assert(r.outcome == "refused", r.outcome)
        assert(#r.calls == 0)
    end)
end

for _, case in ipairs({
    { "perturb-pbf", {}, "at least one" },
    { "perturb-pbf", { "--unsort", "yes", "--unsort-intra", "yes" }, "mutually exclusive" },
    { "id-select", { "--add-referenced", "yes", "--invert", "yes" }, "mutually exclusive" },
    { "id-select", { "--ids-dataset", "ids" }, "--ids-dataset requires --id-osm-file" },
    { "copy-pbf", { "--dedupe", "yes", "--clean", "yes" }, "takes neither" },
    { "copy-pbf", { "--io-uring", "yes", "--type", "way" }, "conflicts with type" },
    { "tag-select", { "--omit-referenced", "yes", "--jobs", "2" }, "--omit-referenced refuses" },
    { "tag-select", { "--input-kind", "osc", "--input", "9", "--remove-tags", "yes" }, "OSC input refuses" },
    { "file-info", { "--mode", "metadata", "--jobs", "2" }, "--jobs requires" },
    { "file-info", { "--mode", "tags", "--force-nodes", "yes" }, "--force-nodes yes requires" },
    { "region-extract", { "--mode", "multi", "--regions", "0" }, "--regions 0 requires" },
    { "region-extract", { "--bbox", "0,0,1,1", "--strategy", "simple", "--force-extract", "yes" },
        "--force-extract yes requires" },
    { "region-extract", { "--bbox", "0,0,1,1", "--region-bbox", "0,0,2,2" },
        "--region-bbox requires --mode multi" },
}) do
    test(case[1] .. " refuses invalid combination " .. case[3], function()
        local r = invoke(case[1], case[2], {})
        assert(r.outcome == "refused", r.reason)
        assert(r.reason:find(case[3], 1, true), r.reason)
        assert(#r.calls == 0)
    end)
end

-- Before 9c4d6c81 only pair expressions mean the same workload as today.
for _, case in ipairs({
    { {}, false }, { { "--expr", "highway" }, false }, { { "--expr", "*=*", "--expr", "name" }, false },
    { { "--expr", "*=*", "--expr", "a=b" }, true },
}) do
    local args = { "--mode", "tags" }
    for _, arg in ipairs(case[1]) do args[#args + 1] = arg end
    test("file-info before 9c4d6c81 " .. (case[2] and "runs " or "refuses ") .. table.concat(args, " "), function()
        local r = invoke("file-info", args, case[2] and { {} } or {}, false)
        if case[2] then
            assert(r.outcome == "completed", r.reason)
        else
            assert(r.outcome == "failed" and r.stage == "bench", r.outcome)
            assert(r.reason:find("9c4d6c81", 1, true), r.reason)
            assert(#r.calls == 0)
        end
    end)
end
for _, args in ipairs({ { "--mode", "tags" }, { "--mode", "tags", "--expr", "highway" } }) do
    test("file-info from 9c4d6c81 runs " .. table.concat(args, " "), function()
        local r = invoke("file-info", args, { {} })
        assert(r.outcome == "completed", r.reason)
    end)
end
for _, mode in ipairs({ "metadata", "nodes" }) do
    test("file-info before 9c4d6c81 runs mode " .. mode, function()
        local r = invoke("file-info", { "--mode", mode }, { {} }, false)
        assert(r.outcome == "completed", r.reason)
    end)
end

test("file-info passes --force for node statistics and warms the input", function()
    local r = invoke("file-info", { "--mode", "nodes", "--force-nodes", "yes", "--warm-inputs", "yes" }, { {} })
    assert(r.outcome == "completed", r.reason)
    contains(r.calls[1].argv, "--force")
    local warm = r.calls[1].warm
    assert(#warm == 1 and warm[1] == DATA .. "base.pbf")
end)

test("id-select reads the bound PBF ID list", function()
    local r = invoke("id-select", { "--ids-dataset", "ids", "--id-osm-file", "indexed", "--warm-inputs", "yes" }, { {} })
    assert(r.outcome == "completed", r.reason)
    local argv = r.calls[1].argv
    assert(argv[2] == DATA .. "base.pbf")
    contains(argv, "--id-osm-file", DATA .. "ids.pbf")
    assert(not has(argv, "n115722"))
    local warm = r.calls[1].warm
    assert(#warm == 2 and warm[1] == DATA .. "base.pbf" and warm[2] == DATA .. "ids.pbf")
end)

test("copy-pbf dedupe repeats the input and enables uring", function()
    local r = invoke("copy-pbf", { "--dedupe", "yes", "--io-uring", "yes" },
        { { outputs = { ["cat.pbf"] = "" } } })
    assert(r.outcome == "completed", r.reason)
    local argv = r.calls[1].argv
    assert(argv[2] == DATA .. "base.pbf" and argv[3] == argv[2])
    contains(argv, "--dedupe"); contains(argv, "--io-uring")
end)

test("tag-select OSC keeps the expression intact and selects OSC output", function()
    local r = invoke("tag-select", { "--input-kind", "osc", "--input", "9", "--filter", "n/name=a,b", "--jobs", "2" }, { {} })
    assert(r.outcome == "completed", r.reason)
    local argv = r.calls[1].argv
    assert(argv[2] == DATA .. "9.osc.gz" and argv[3] == "n/name=a,b")
    contains(argv, "--input-kind", "osc"); contains(argv, "--jobs", "2")
    for i, arg in ipairs(argv) do
        if arg == "--output" then assert(argv[i + 1]:match("filtered%.osc%.gz$")) end
    end
end)

for _, args in ipairs({ { "--osc", "9" }, { "--osc", "9..10", "--simplify", "yes" } }) do
    test("merge-diffs omits unused spill scratch " .. table.concat(args, " "), function()
        local r = invoke("merge-diffs", args, { { outputs = { ["merged.osc.gz"] = "" } } })
        assert(r.outcome == "completed", r.reason)
        assert(not has(r.calls[1].argv, "--tmp-dir"))
        if #args > 2 then contains(r.calls[1].argv, "--simplify") end
    end)
end
