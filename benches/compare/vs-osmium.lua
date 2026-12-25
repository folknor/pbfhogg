-- vs-osmium: one row of the guide's "CLI command benchmarks" table
-- (docs/guide/performance.md), timed for pbfhogg and for osmium on the same
-- input and the same requested result. Registered in brokkr.d/benches.toml.
-- Each row's two command lines are written side by side below, so a reader
-- can check they ask for the same thing. `--tool` takes pbfhogg, osmium or
-- both. Every iteration starts with its inputs out of the page cache (see
-- inputs below), so the iterations of one invocation are alike. The
-- published figures interleave the two tools as brokkr --rounds
-- competitors, medians compared; docs/guide/performance.md gives the
-- table's invocations. --versus tool needs --tool pbfhogg,osmium spelled
-- out. --osc belongs to the apply-changes row only, so that row runs on
-- its own; inspect has no osmium side and runs plain:
--
--   brokkr bench --rounds 4 --versus tool vs-osmium --row sort,getid --tool pbfhogg,osmium
--   brokkr bench --rounds 4 --versus tool vs-osmium --row apply-changes --osc 4705 --tool pbfhogg,osmium
--   brokkr bench --iterations 3 vs-osmium --row inspect --tool pbfhogg
--
-- Both tools read the same file (the indexed variant by default; osmium
-- ignores the indexdata, and making that file is not timed). Explicit
-- compression on both sides is zlib level 6 where encoding is needed. Where the defaults differ in
-- what is produced or promised, osmium gets the flag that matches pbfhogg:
-- --fsync on every row that writes a PBF, since pbfhogg syncs its output
-- (and, beyond what osmium does, the output's directory) before it exits;
-- --keep-member-nodes on add-locations-to-ways, since pbfhogg always keeps
-- relation-member nodes. The inspect tags rows are bare on both sides and
-- print their full report to stdout, which brokkr spools. getid uses the
-- dataset's getid_ids, else the Denmark IDs id-select also defaults to;
-- osmium exits 1 on an ID it cannot find, which fails the run, so an osmium
-- run that passes proves every ID exists. The inspect row has no osmium
-- counterpart: bare inspect answers from indexdata, and `osmium fileinfo -e`
-- computes a census (timestamps, bbox, metadata coverage) pbfhogg does not.
-- A run certifies execution only: the bench times, it does not compare
-- the two tools' outputs. That the rows ask both tools for the same result
-- is held by `brokkr run verify`, whose checks
-- run the same commands against osmium (add-locations-to-ways including
-- every inline way coordinate, inspect-tags the tags-count report rows).
-- The CLI exposes no affirmative complete-ways or keep-member-nodes switch,
-- so osmium is given the matching --strategy complete_ways and
-- --keep-member-nodes. The other strategies and --keep-untagged-nodes are
-- not rows of this table.
-- extract uses the dataset bbox and the complete-ways strategy on both
-- sides (pbfhogg's default, osmium's explicit complete_ways).

local osc_keys = require("osc")
local answer = require("answer")

local DENMARK_IDS = { "n115722", "n115723", "n115724", "w2080", "w2081", "w2082", "r174", "r213", "r339" }

local function getid_args(dataset, pbf, flags)
    local ds = config().datasets[dataset]
    local ids = DENMARK_IDS
    if ds and ds.getid_ids then ids = ds.getid_ids end
    local args = { "getid", pbf }
    for _, id in ipairs(ids) do args[#args + 1] = id end
    args[#args + 1] = flags
    return args
end

-- Each row: the pbfhogg argv and the osmium argv. A row whose osmium side
-- is nil has no osmium counterpart.
local function rows(params, keys, output_name)
    local pbf = params.variant.file
    local out = function() return output(output_name or "out.osm.pbf") end
    local pbf_flags = function(flags)
        flags = flags or {}
        flags.compression = "zlib:6"
        flags.output = out()
        return flags
    end
    local osm = function(flags)
        flags.fsync = true
        flags["output-format"] = "pbf,pbf_compression=zlib,pbf_compression_level=6"
        flags.output = out()
        return flags
    end
    return {
        ["inspect"] = {
            pbfhogg = function() return { "inspect", pbf } end,
        },
        ["sort"] = {
            pbfhogg = function() return { "sort", pbf, pbf_flags() } end,
            osmium = function() return { "sort", pbf, osm({}) } end,
        },
        ["extract"] = {
            pbfhogg = function() return { "extract", pbf, "-b=" .. params.dataset.bbox, pbf_flags() } end,
            osmium = function() return { "extract", pbf, "--bbox=" .. params.dataset.bbox, osm({ strategy = "complete_ways" }) } end,
        },
        ["apply-changes"] = {
            pbfhogg = function() return { "apply-changes", pbf, params.osc.file, pbf_flags() } end,
            osmium = function() return { "apply-changes", pbf, params.osc.file, osm({}) } end,
        },
        ["tags-filter-highway"] = {
            pbfhogg = function() return { "tags-filter", pbf, "w/highway=primary", pbf_flags({ R = true }) } end,
            osmium = function() return { "tags-filter", pbf, "w/highway=primary", osm({ R = true }) } end,
        },
        ["tags-filter-restaurant"] = {
            pbfhogg = function() return { "tags-filter", pbf, "amenity=restaurant", pbf_flags({ R = true }) } end,
            osmium = function() return { "tags-filter", pbf, "amenity=restaurant", osm({ R = true }) } end,
        },
        ["cat-way"] = {
            pbfhogg = function() return { "cat", pbf, pbf_flags({ type = "way" }) } end,
            osmium = function() return { "cat", pbf, osm({ t = "way" }) } end,
        },
        ["inspect-tags"] = {
            pbfhogg = function() return { "inspect", "tags", pbf } end,
            osmium = function() return { "tags-count", pbf } end,
        },
        ["inspect-tags-way"] = {
            pbfhogg = function() return { "inspect", "tags", pbf, { type = "way" } } end,
            osmium = function() return { "tags-count", pbf, { t = "way" } } end,
        },
        ["getid"] = {
            pbfhogg = function() return getid_args(keys.dataset, pbf, pbf_flags()) end,
            osmium = function() return getid_args(keys.dataset, pbf, osm({})) end,
        },
        ["altw-sparse"] = {
            pbfhogg = function() return { "add-locations-to-ways", pbf, pbf_flags({ ["index-type"] = "sparse" }) } end,
            osmium = function() return { "add-locations-to-ways", pbf, osm({ ["keep-member-nodes"] = true }) } end,
        },
        ["altw-external"] = {
            pbfhogg = function() return { "add-locations-to-ways", pbf, pbf_flags({ ["index-type"] = "external" }) } end,
            osmium = function() return { "add-locations-to-ways", pbf, osm({ ["keep-member-nodes"] = true }) } end,
        },
        -- The variant against the same variant of the --to snapshot, gzip OSC
        -- out. pbfhogg syncs every published output, so osmium gets --fsync.
        ["derive-changes"] = {
            pbfhogg = function() return { "diff", pbf, params["to-variant"].file,
                { format = "osc", output = output("diff.osc.gz"), overwrite = true,
                  ["tmp-dir"] = scratch("diff") } } end,
            osmium = function() return { "derive-changes", pbf, params["to-variant"].file,
                { output = output("diff.osc.gz"), overwrite = true, fsync = true } } end,
        },
    }
end

-- Both arms start cold: libosmium drops its input from the page cache as
-- it reads (posix_fadvise DONTNEED, unless OSMIUM_CLEAN_PAGE_CACHE_AFTER_READ
-- is no), so a run after an osmium run starts cold and one after a pbfhogg
-- run starts warm. So the tool's call is `cold` over every input of the arm
-- (`brokkr man bench page-cache`): brokkr advises each out after admitting
-- the call and fails the iteration unless none of any is resident before
-- launch. The call is `measured`, so the result is the tool child's wall,
-- without that preparation.
local function inputs(params)
    if params.osc then return { params.variant.file, params.osc.file } end
    if params.row == "derive-changes" then return { params.variant.file, params["to-variant"].file } end
    return { params.variant.file }
end

function preflight(params)
    for _, f in ipairs(inputs(params)) do
        local why = page_cache(f, "cold")
        if why then fail(why) end
    end
end

-- --row against the one row table bench() runs from, and the rules between
-- params; --tool is checked by its choices in brokkr.d/benches.toml. rows()
-- builds closures only, so nothing here launches or makes a handle.
function validate(params, keys)
    osc_keys.validate(keys.osc)
    local row = rows(params, keys)[params.row]
    if not row then fail("unknown --row " .. params.row) end
    if params.row == "extract" and type(params.dataset.bbox) ~= "string" then
        fail("the extract row needs a configured dataset bbox")
    end
    if params.row == "apply-changes" and not params.osc then fail("the apply-changes row needs --osc") end
    if params.row ~= "apply-changes" and params.osc then fail("--osc is for the apply-changes row only") end
    if params.row == "derive-changes" then
        if not params.to or not params["to-variant"] then
            fail("the derive-changes row needs --to and --to-variant")
        end
        if keys.variant ~= keys["to-variant"] then fail("--variant and --to-variant must match") end
    elseif params.to or params["to-variant"] then
        fail("--to and --to-variant are for the derive-changes row only")
    end
    if params.tool == "osmium" and not row.osmium then
        fail("the " .. params.row .. " row has no osmium counterpart")
    end
end

function bench(params, keys)
    local row = rows(params, keys)[params.row]
    local options = { cold = inputs(params), measured = true }
    if params.tool == "pbfhogg" then
        local r = binary_with(options, table.unpack(row.pbfhogg()))
        -- diff exits 1 when the inputs differ, the normal case.
        if params.row == "derive-changes" then answer.completed("diff", r) else r:ok() end
    else
        options.program = "osmium"
        binary_with(options, table.unpack(row.osmium())):ok()
    end
end
