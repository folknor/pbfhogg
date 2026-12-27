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

-- The rule itself: which keys are canonical. devkit's test
-- `osc_keys_match_the_benches` reads the same cases, out of this file, since a
-- test here cannot read another one. Keep the JSON in one plain string.
local cases = json.decode('{"valid": ["0", "1", "10", "4913", "9007199254740993", "18446744073709551614", "18446744073709551615"], "invalid": ["", "00", "01", "011", "+1", "-1", "-0", " 1", "1 ", "1.0", "1e3", "0x1", "9x", "1_000", "18446744073709551616", "99999999999999999999", "100000000000000000000"]}')

test("the shared cases of OSC keys", function()
    assert(#cases.valid > 0 and #cases.invalid > 0)
    for _, key in ipairs(cases.valid) do
        local r = run {
            bench = "apply-diff", host = host({ key }), program = "pbfhogg",
            params = { "--dataset", "fixture" },
            files = {
                [project_root .. "/data/base.pbf"] = "base",
                [project_root .. "/data/" .. key .. ".osc.gz"] = "osc",
            },
            calls = { { outputs = { ["applied.osm.pbf"] = "applied" } } },
        }
        assert(r.outcome == "completed", "'" .. key .. "': " .. tostring(r.reason))
    end
    for _, key in ipairs(cases.invalid) do
        local r = run {
            bench = "apply-diff", host = host({ key }),
            params = { "--dataset", "fixture" },
        }
        assert(r.stage == "validate" and r.outcome == "refused", "'" .. key .. "': " .. tostring(r.reason))
        assert(r.reason:find("(unsigned 64-bit decimal, no leading zero)", 1, true), r.reason)
    end
end)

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
