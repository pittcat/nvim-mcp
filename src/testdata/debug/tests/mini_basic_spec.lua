-- mini.test fixture
return {
    ["mini passes"] = function() end,
    ["mini fails"] = function()
        error("mini assertion failed: expected 2, got 3")
    end,
}
