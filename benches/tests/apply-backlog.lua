local DATA = project_root .. "/data/"
local HOST = { datasets = { fixture = {
    pbf = { indexed = { file = "base.osm.pbf", seq = 8 } },
    osc = { ["9"] = { file = "9.osc.gz" }, ["10"] = { file = "10.osc.gz" }, ["11"] = { file = "11.osc.gz" } },
} } }

test("apply-backlog prepares the base and stops only the final apply", function()
    local r = run {
        bench = "apply-backlog", program = "pbfhogg", host = HOST,
        params = { "--dataset", "fixture", "--prepare-osc", "9", "--osc", "10..11", "--stop", "APPLY_OSC_INGEST" },
        files = {
            [DATA .. "base.osm.pbf"] = "base", [DATA .. "9.osc.gz"] = "9",
            [DATA .. "10.osc.gz"] = "10", [DATA .. "11.osc.gz"] = "11",
        },
        calls = {
            { outputs = { ["prepared.osm.pbf"] = "prepared" } },
            { outputs = { ["merged.osc.gz"] = "merged" } },
            { stopped_at = "APPLY_OSC_INGEST_END" },
        },
    }
    assert(r.outcome == "completed", r.reason)
    assert(r.verdict == "stopped" and r.record.stopped_at == "APPLY_OSC_INGEST_END")
    local prepare, merge, apply = table.unpack(r.calls)
    assert(prepare.argv[1] == "apply-changes" and prepare.argv[2] == DATA .. "base.osm.pbf")
    assert(prepare.argv[3] == DATA .. "9.osc.gz" and prepare.stop_at == nil)
    assert(merge.argv[1] == "merge-changes" and merge.stop_at == nil)
    assert(merge.argv[2] == DATA .. "10.osc.gz" and merge.argv[3] == DATA .. "11.osc.gz")
    assert(not table.concat(merge.argv, " "):find("--simplify", 1, true))
    assert(apply.argv[1] == "apply-changes" and apply.stop_at == "APPLY_OSC_INGEST_END")
    assert(prepare.argv[4] == "--output" and apply.argv[2] == prepare.argv[5])
    assert(prepare.argv[6] == "--output-header" and prepare.argv[7] == "osmosis_replication_sequence_number=9")
    assert(merge.argv[4] == "--output" and apply.argv[3] == merge.argv[5])
    assert(apply.reads[1] == apply.argv[2] and apply.reads[2] == apply.argv[3])
end)

test("apply-backlog refuses to skip the first OSC after the base", function()
    local r = run {
        bench = "apply-backlog", host = HOST,
        params = { "--dataset", "fixture", "--osc", "10..11" },
    }
    assert(r.stage == "validate" and r.outcome == "refused", r.reason)
    assert(r.reason:find("expected 9, got 10", 1, true), r.reason)
end)
