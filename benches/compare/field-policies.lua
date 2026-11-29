-- Time the verifier's one-field comparison controls. The real slice and
-- its reference cache are managed by the verifier. Build the verifier
-- with brokkr build pbfhogg-verify, which does not inherit the host's
-- pbfhogg I/O features. Use the same brokkr pbfhogg artifact for both
-- arms; the check does not launch that binary.
--
-- brokkr bench --iterations 1 field-policies --dataset denmark --verifier VERIFY_PATH --pbfhogg PBFHOGG_PATH

function validate(params, keys)
    if keys.dataset ~= "denmark" and keys.dataset ~= "germany" then
        fail("field-policies verification supports denmark and germany")
    end
    for _, name in ipairs({"verifier", "pbfhogg"}) do
        if params[name]:sub(1, 1) ~= "/" then
            fail("--" .. name .. " requires an absolute brokkr artifact path")
        end
    end
end

function bench(params)
    local r = binary_with({ measured = true, program = params.verifier }, "field-policies",
        "--input", params.variant.file, "--pbfhogg", params.pbfhogg):ok()
    print(r.stdout)
    print(r.stderr)
end
