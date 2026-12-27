-- Match devkit's osc_sequence for selected registrations only; the cases in
-- benches/tests/osc-keys.lua hold both to one rule. Compare
-- decimal strings because Lua numbers cannot represent every u64 exactly.
local M = {}
local MAX = "18446744073709551615"

local function check(key)
    if key == "0" then return end
    if not key:match("^[1-9][0-9]*$") or #key > #MAX or (#key == #MAX and key > MAX) then
        fail("osc key '" .. key .. "' is not a canonical sequence (unsigned 64-bit decimal, no leading zero)")
    end
end

-- A from binding supplies a string, a list for many, or nil when omitted.
function M.validate(selected)
    if type(selected) == "table" then
        for _, key in ipairs(selected) do check(key) end
    elseif selected then
        check(selected)
    end
end

return M
