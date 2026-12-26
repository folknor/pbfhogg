-- locate-export: export GeoJSON from an unlocated indexed input. The staged
-- route runs ALTW and export as two children. The direct route resolves way
-- locations inside export with one child. Files and join scratch belong to
-- the iteration. The result is the whole block wall.
-- Filters and properties apply to export. The staged route joins all way
-- refs, the direct one those of the ways that filters and properties choose.
-- No cache preparation. A failed child stops the iteration.
--
--   brokkr bench --dry-run locate-export --dataset denmark
--   brokkr bench --iterations 1 locate-export --dataset germany --route direct --type way \
--     --bbox=13.0,52.3,13.8,52.7 --expression=w/highway --properties=name,highway

local bboxes = require("bbox")
local compression = require("compression")

function validate(params, keys)
    if keys.variant ~= "indexed" then fail("--variant must be indexed") end
    if params.bbox then bboxes.parse(params.bbox) end
    if params.expression == "" then fail("--expression needs a tag expression") end
    if params.properties == "" then fail("--properties needs tag keys") end
    compression.parse(params.compression)
    if params.route == "direct" then
        if params.type ~= "way" then fail("--route direct requires --type way") end
        if params["index-type"] ~= "sparse" then fail("--route direct requires --index-type sparse") end
        if params.compression then fail("--compression applies only to --route staged") end
    end
end

function bench(params)
    local input = params.variant.file
    local out = output("out." .. params.format)
    local flags = { output = out, format = params.format, metadata = params.metadata == "yes" }
    if params.type ~= "all" then flags.type = params.type end

    local reads
    if params.route == "direct" then
        flags["resolve-way-locations"] = true
        flags["tmp-dir"] = scratch("altw")
    else
        local located = output("located.osm.pbf")
        local altw = binary_with({ hotpath = "altw" }, "add-locations-to-ways", input, {
            output = located,
            ["index-type"] = params["index-type"],
            ["tmp-dir"] = scratch("altw"),
            compression = compression.parse(params.compression),
        }):ok()
        record.altw_summary = altw.stderr
        record.intermediate_bytes = filesize(located)
        reads = { located }
        input = located
    end

    local args = { "export", input, flags }
    if params.bbox then args[#args + 1] = "--bbox=" .. params.bbox end
    if params.properties then args[#args + 1] = "--properties=" .. params.properties end
    if params.expression then
        args[#args + 1] = "--"
        args[#args + 1] = params.expression
    end
    local export = binary_with({ hotpath = "export", reads = reads }, table.unpack(args)):ok()
    record.export_summary = export.stderr
    record.output_bytes = filesize(out)
end
