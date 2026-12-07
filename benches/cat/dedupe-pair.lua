-- dedupe-pair: `cat --dedupe` of two different snapshots of one dataset,
-- both inputs either out of the page cache or wholly in it as the timed
-- block starts. Registered in brokkr.d/benches.toml. It is dedupe-self with
-- a second input: a self-merge puts every blob in an overlap run and never
-- reaches passthrough, while a pair whose ID ranges are disjoint over long
-- stretches sends those stretches through passthrough, and on Linux
-- through the coalesced copy_file_range.
--
-- Two denmark shapes it was written for:
--
--   --with one-relation  base against a file holding only base's
--     highest-id relation (getid of it). One overlap run of two relation
--     blobs; every other base frame passes through in one copy stretch,
--     so the cat wall is pass 1 plus passthrough: the leg itself, end to
--     end.
--   --with ways-only     base against its ways-only snapshot. Every way
--     blob overlaps and base's nodes and relations pass through, so the
--     wall mixes passthrough with the overlap sweep and its transitions.
--
-- The bench deliberately does not require passthrough or coalescing. The
-- plan is a function of the input pair and the code under measurement, so
-- a commit that loses either is the result an A/B should show; refusing
-- the cell on the counters would censor it. The cat child's counters,
-- stored with every run, say what a cell did:
--
--   brokkr sidecar UUID --child N --counters
--
-- cat_dedupe_blobs_passthrough counts the frames passed through, and
-- cat_dedupe_copy_range_calls and cat_dedupe_copy_range_coalesced split
-- the copy route into stretches submitted to the writer and frames folded
-- into one; they describe the plan, not executed kernel copies. The
-- writer_copy_range_fallback_ranges, _bytes and _errno counters (and a
-- CLI note) say whether the kernel refused copy_file_range, for example
-- on cross-filesystem scratch, and the stretch went through userspace. Take
-- one iteration per invocation and alternate the commits under comparison:
--
--   brokkr bench --iterations 1 --commit REF dedupe-pair --with one-relation --cache cold
--
-- Cache handling is dedupe-self's: the cat call is `cold` or `warm` over
-- both inputs, so brokkr prepares and checks both before launch, and the
-- call is `measured`, so the result is the cat child's wall. --cache is
-- checked by its choices in brokkr.d/benches.toml. The output is not
-- judged. `--io-uring yes` writes through the io_uring output, whose range
-- copies read on its own ring instead of through copy_file_range.

function preflight(params)
    for _, f in ipairs({ params.base_variant.file, params.with_variant.file }) do
        local why = page_cache(f, params.cache)
        if why then fail(why) end
    end
end

function validate(params)
    -- validate() sees each file as its path string; bench sees a handle.
    if params.base_variant.file == params.with_variant.file then
        fail("--base and --with name the same file; dedupe-self is the self-merge")
    end
end

function bench(params)
    local base = params.base_variant.file
    local with = params.with_variant.file
    record.base_bytes = filesize(base)
    record.with_bytes = filesize(with)
    local out = output("out.osm.pbf")
    binary_with({ [params.cache] = { base, with }, measured = true },
        "cat", base, with, {
            dedupe = true,
            ["io-uring"] = params["io-uring"] == "yes",
            output = out,
            overwrite = true,
        }):ok()
    record.output_bytes = filesize(out)
end
