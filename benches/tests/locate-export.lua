local INPUT = project_root .. "/data/base.osm.pbf"
local HOST = { datasets = { fixture = { pbf = {
    indexed = { file = "base.osm.pbf" },
    raw = { file = "raw.osm.pbf" },
} } } }

test("locate-export reads the same intermediate that ALTW wrote", function()
    local r = run {
        bench = "locate-export", program = "pbfhogg", host = HOST,
        params = { "--dataset", "fixture", "--type", "way", "--format", "geojson",
            "--metadata", "yes", "--compression", "zstd:1", "--bbox=-2,50,0,52",
            "--expression=w/highway=primary,secondary", "--properties=name,highway" },
        files = { [INPUT] = "base" },
        calls = {
            { outputs = { ["located.osm.pbf"] = "located" } },
            { outputs = { ["out.geojson"] = "features" } },
        },
    }
    assert(r.outcome == "completed", r.reason)
    assert(#r.calls == 2)
    local altw, export = table.unpack(r.calls)
    assert(altw.argv[1] == "add-locations-to-ways" and altw.argv[2] == INPUT)
    assert(altw.hotpath == "altw" and export.hotpath == "export")
    assert(not altw.measured and not export.measured)
    assert(altw.argv[3] == "--compression" and altw.argv[4] == "zstd:1")
    assert(altw.argv[5] == "--index-type" and altw.argv[6] == "sparse")
    assert(altw.argv[7] == "--output" and export.argv[2] == altw.argv[8])
    assert(altw.argv[9] == "--tmp-dir" and altw.origins[10] == "scratch")
    assert(export.argv[1] == "export" and export.reads[1] == export.argv[2])
    assert(export.origins[7] == "output")
    assert(export.argv[3] == "--format" and export.argv[4] == "geojson")
    assert(export.argv[5] == "--metadata" and export.argv[6] == "--output")
    assert(export.argv[8] == "--type" and export.argv[9] == "way")
    assert(export.argv[10] == "--bbox=-2,50,0,52")
    assert(export.argv[11] == "--properties=name,highway")
    assert(export.argv[12] == "--" and export.argv[13] == "w/highway=primary,secondary")
    assert(r.record.intermediate_bytes == 7 and r.record.output_bytes == 8)
end)

test("locate-export requires the indexed variant", function()
    local r = run {
        bench = "locate-export", host = HOST,
        params = { "--dataset", "fixture", "--variant", "raw" },
    }
    assert(r.stage == "validate" and r.outcome == "refused", r.reason)
    assert(r.reason:find("--variant must be indexed", 1, true), r.reason)
end)
