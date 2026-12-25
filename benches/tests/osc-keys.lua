local function host(keys)
    local osc = {}
    for _, key in ipairs(keys) do osc[key] = { file = key .. ".osc.gz" } end
    return { datasets = { fixture = {
        pbf = { indexed = { file = "base.pbf", seq = 8 } },
        osc = osc,
    } } }
end

-- No files supplied. The selected keys must be checked before opening inputs.
local function refuses(bench, bad, args, keys)
    test(bench .. " refuses OSC key " .. bad, function()
        local r = run {
            bench = bench, host = host(keys or { bad }),
            params = { "--dataset", "fixture", table.unpack(args) },
        }
        assert(r.stage == "validate" and r.outcome == "refused", r.reason)
        assert(r.reason:find("osc key '" .. bad .. "' is not a canonical sequence", 1, true), r.reason)
    end)
end

refuses("apply-diff", "09", {})
refuses("diff-applied", "18446744073709551616", {})
refuses("merge-workload", "00", { "--compressions", "none" })
refuses("merge-diffs", "9x", { "--osc", "all" }, { "9", "9x" })
refuses("apply-backlog", "010", { "--osc", "9,010" }, { "9", "010" })
refuses("apply-backlog", "09", { "--prepare-osc", "09", "--osc", "10..11" }, { "09", "10", "11" })
refuses("vs-osmium", "+9", { "--row", "apply-changes", "--tool", "pbfhogg", "--osc", "+9" })
refuses("tag-select", "indexed", { "--input-kind", "osc" })

test("merge-diffs accepts zero and u64 max despite an unrelated invalid registration", function()
    local max = "18446744073709551615"
    local data = project_root .. "/data/"
    local r = run {
        bench = "merge-diffs", program = "pbfhogg", host = host({ "0", max, "01" }),
        params = { "--dataset", "fixture", "--osc", "0," .. max },
        files = { [data .. "0.osc.gz"] = "zero", [data .. max .. ".osc.gz"] = "max" },
        calls = { { outputs = { ["merged.osc.gz"] = "merged" } } },
    }
    assert(r.outcome == "completed", r.reason)
end)
