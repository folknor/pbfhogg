-- Optional cache preparation for a single input selected by variant.
local M = {}

function M.preflight(params)
    if params.cache ~= "none" then
        local why = page_cache(params.variant.file, params.cache)
        if why then fail(why) end
    end
end

function M.prepare(params, options)
    if params.cache ~= "none" then
        options[params.cache] = { params.variant.file }
        options.measured = true
    end
end

return M
