-- locate-export: add inline way locations to an unlocated indexed input,
-- then export from that PBF. The intermediate, join scratch and final
-- output all belong to the iteration. The result is the whole block wall.
-- Read child 0 for ALTW and child 1 for export. Compression applies to the
-- intermediate. Filters and properties apply to export; ALTW still sees
-- the entire input. ALTW uses its default tagged-node and relation-member
-- retention. Export needs no untagged nodes for geometries with inline ways.
-- No cache preparation. A failed child stops the iteration.
--
--   brokkr bench --dry-run locate-export --dataset denmark
--   brokkr bench --iterations 1 locate-export --dataset germany --type way \
--     --bbox=13.0,52.3,13.8,52.7 --expression=w/highway --properties=name,highway

local bboxes = require("bbox")
local compression = require("compression")

function validate(params, keys)
    if keys.variant ~= "indexed" then fail("--variant must be indexed") end
    if params.bbox then bboxes.parse(params.bbox) end
    if params.expression == "" then fail("--expression needs a tag expression") end
    if params.properties == "" then fail("--properties needs tag keys") end
    compression.parse(params.compression)
end

function bench(params)
    local located = output("located.osm.pbf")
    local altw = binary_with({ hotpath = "altw" }, "add-locations-to-ways", params.variant.file, {
        output = located,
        ["index-type"] = params["index-type"],
        ["tmp-dir"] = scratch("altw"),
        compression = compression.parse(params.compression),
    }):ok()
    record.altw_summary = altw.stderr
    record.intermediate_bytes = filesize(located)

    local out = output("out." .. params.format)
    local flags = { output = out, format = params.format, metadata = params.metadata == "yes" }
    if params.type ~= "all" then flags.type = params.type end
    local args = { "export", located, flags }
    if params.bbox then args[#args + 1] = "--bbox=" .. params.bbox end
    if params.properties then args[#args + 1] = "--properties=" .. params.properties end
    if params.expression then
        args[#args + 1] = "--"
        args[#args + 1] = params.expression
    end
    local export = binary_with({ hotpath = "export", reads = { located } }, table.unpack(args)):ok()
    record.export_summary = export.stderr
    record.output_bytes = filesize(out)
end
