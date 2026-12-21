-- QA extension perf: measures end-to-end Lua capability throughput inside the
-- real game on a paused session. Runs one benchmark round per safe frame
-- (1 warmup round + ROUNDS measured rounds) to stay well below the 1 s stretch
-- limit and writes structured lines:
--   qa-perf bench <name> round=<r> calls=<n> ms=<elapsed_ms>
-- Sets the global script flag `qa_perf_done` once finished.

local ROUNDS = 5
local function words(text) return { text = text } end

local state = nil

local function build_benchmarks(game)
  local session = game.session.get()
  local player = session.player or "MNG"
  local all_provinces = game.province.list()

  local owned_provs = {}
  local countries_seen = {}
  local countries = {}
  for i = 1, #all_provinces do
    local p = all_provinces[i]
    if p.kind == "land" and p.owner ~= nil then
      owned_provs[#owned_provs + 1] = p.id
      if not countries_seen[p.owner] then
        countries_seen[p.owner] = true
        countries[#countries + 1] = p.owner
      end
    end
  end
  table.sort(countries)

  local function take(list, limit)
    local out = {}
    local n = math.min(#list, limit)
    for i = 1, n do
      out[i] = list[i]
    end
    return out
  end

  local provs_300 = take(owned_provs, 300)
  local countries_100 = take(countries, 100)
  local paint_colors = {}
  local paint_n = math.min(#owned_provs, 500)
  for i = 1, paint_n do
    paint_colors[owned_provs[i]] = 0x3366CC
  end

  local rows_200 = {}
  for i = 1, 200 do
    rows_200[i] = { item = words("Row " .. i) }
  end

  local prov_mod_keys = { "local_tax_modifier", "local_production_efficiency", "local_manpower_modifier" }
  local country_mod_keys = { "discipline", "land_morale", "global_tax_modifier" }
  local player_scope = { country = player }

  -- Ensure the existing flag is set before timing reads.
  game.script.set_flag(player_scope, "qa_perf_existing_flag")

  local benches = {
    {
      name = "session_get",
      calls = 2000,
      run = function(g)
        for _ = 1, 2000 do
          local s = g.session.get()
          assert(s and s.date ~= nil, "session.get failed")
        end
      end,
    },
    {
      name = "time_get",
      calls = 2000,
      run = function(g)
        for _ = 1, 2000 do
          local t = g.time.get()
          assert(t and t.date ~= nil and t.date.year > 0, "time.get failed")
        end
      end,
    },
    {
      name = "province_list",
      calls = 10,
      run = function(g)
        for _ = 1, 10 do
          local list = g.province.list()
          assert(list and #list > 1000, "province.list failed")
        end
      end,
    },
    {
      name = "province_get",
      calls = #provs_300 * 2,
      run = function(g)
        for _ = 1, 2 do
          for i = 1, #provs_300 do
            local p = g.province.get(provs_300[i])
            assert(p and p.id == provs_300[i], "province.get failed")
          end
        end
      end,
    },
    {
      name = "province_neighbors",
      calls = #provs_300 * 2,
      run = function(g)
        for _ = 1, 2 do
          for i = 1, #provs_300 do
            local n = g.province.neighbors(provs_300[i])
            assert(type(n) == "table", "province.neighbors failed")
          end
        end
      end,
    },
    {
      name = "province_modifiers",
      calls = #provs_300 * 2,
      run = function(g)
        for _ = 1, 2 do
          for i = 1, #provs_300 do
            local m = g.province.modifiers(provs_300[i], prov_mod_keys)
            assert(type(m) == "table" and #m == 3, "province.modifiers failed")
          end
        end
      end,
    },
    {
      name = "country_budget",
      calls = #countries,
      run = function(g)
        for i = 1, #countries do
          local b = g.country.budget(countries[i])
          assert(b and b.country == countries[i] and type(b.income) == "table", "country.budget failed")
        end
      end,
    },
    {
      name = "country_get",
      calls = #countries_100,
      run = function(g)
        for i = 1, #countries_100 do
          local c = g.country.get(countries_100[i])
          assert(c and c.tag == countries_100[i], "country.get failed")
        end
      end,
    },
    {
      name = "country_modifiers",
      calls = #countries,
      run = function(g)
        for i = 1, #countries do
          local m = g.country.modifiers(countries[i], country_mod_keys)
          assert(type(m) == "table" and m.country == countries[i] and type(m.values) == "table" and #m.values == 3, "country.modifiers failed")
        end
      end,
    },
    {
      name = "building_candidates",
      calls = 10,
      run = function(g)
        for _ = 1, 10 do
          local c = g.building.candidates("temple")
          assert(type(c) == "table" and type(c.candidates) == "table", "building.candidates failed")
        end
      end,
    },
    {
      name = "army_list",
      calls = 200,
      run = function(g)
        for _ = 1, 200 do
          local a = g.army.list()
          assert(type(a) == "table", "army.list failed")
        end
      end,
    },
    {
      name = "script_flag_existing",
      calls = 500,
      run = function(g)
        for _ = 1, 500 do
          local f = g.script.flag(player_scope, "qa_perf_existing_flag")
          assert(f and f.set == true and f.day ~= nil, "script.flag existing failed")
        end
      end,
    },
    {
      name = "script_flag_missing",
      calls = 500,
      run = function(g)
        for _ = 1, 500 do
          local f = g.script.flag(player_scope, "qa_perf_never_set_flag")
          assert(f and f.set == false, "script.flag missing failed")
        end
      end,
    },
    {
      name = "script_flag_write",
      calls = 400,
      run = function(g)
        for _ = 1, 200 do
          assert(g.script.set_flag(player_scope, "qa_perf_toggle_flag"), "script.set_flag failed")
          assert(g.script.clear_flag(player_scope, "qa_perf_toggle_flag"), "script.clear_flag failed")
        end
      end,
    },
    {
      name = "script_variable_rw",
      calls = 1000,
      run = function(g)
        for i = 1, 500 do
          assert(g.script.set_variable(player_scope, "qa_perf_var", i * 0.5), "script.set_variable failed")
          local v = g.script.variable(player_scope, "qa_perf_var")
          assert(v and v.set == true and v.value == i * 0.5, "script.variable failed")
        end
      end,
    },
    {
      name = "map_paint",
      calls = 50,
      run = function(g)
        for _ = 1, 50 do
          assert(g.map.paint(paint_colors), "game.map.paint failed")
        end
      end,
      cleanup = function(g)
        g.map.release()
      end,
    },
    {
      -- Measures Lua-to-host desired-state row writes on a closed declared window.
      name = "window_rows",
      calls = 20,
      run = function(g)
        for _ = 1, 20 do
          g.window.bench.list.rows = rows_200
        end
      end,
    },
  }

  log(string.format("qa-perf setup player=%s countries=%d provinces=%d", player, #countries, #all_provinces))
  return benches
end

return {
  windows = {
    bench = {
      size = { 360, 320 },
      title = words("QA perf"),
      anchor = "top_left",
      offset = { 40, 40 },
      items = {
        {
          type = "list",
          name = "list",
          size = { 320, 180 },
          row = {
            size = { 300, 24 },
            items = {
              { type = "text", name = "item", size = { 280, 20 }, text = words("") },
            },
          },
        },
      },
    },
  },

  on_session = function()
    state = {
      started = false,
      benches = nil,
      index = 1,
      -- round 0 is warmup; rounds 1..ROUNDS are recorded.
      round = 0,
      done = false,
    }
  end,

  on_session_ended = function()
    state = nil
  end,

  on_frame = function(game)
    if not state or state.done then
      return
    end
    if not state.started then
      local go = game.script.flag({ global = true }, "qa_perf_go")
      if not (go and go.set) then
        return
      end
      state.started = true
      local ok, benches_or_err = pcall(build_benchmarks, game)
      if not ok then
        state.done = true
        log("qa-perf FAIL setup: " .. tostring(benches_or_err))
        assert(game.script.set_flag({ global = true }, "qa_perf_done"), "set_flag qa_perf_done failed")
        return
      end
      state.benches = benches_or_err
      return
    end
    local bench = state.benches[state.index]
    if not bench then
      state.done = true
      log("qa-perf done")
      assert(game.script.set_flag({ global = true }, "qa_perf_done"), "set_flag qa_perf_done failed")
      return
    end

    local t0 = os.clock()
    local ok, err = pcall(bench.run, game)
    local elapsed_ms = (os.clock() - t0) * 1000.0
    if bench.cleanup then
      pcall(bench.cleanup, game)
    end
    if not ok then
      state.done = true
      log("qa-perf FAIL " .. bench.name .. ": " .. tostring(err))
      assert(game.script.set_flag({ global = true }, "qa_perf_done"), "set_flag qa_perf_done failed")
      return
    end

    if state.round > 0 then
      log(string.format("qa-perf bench %s round=%d calls=%d ms=%.3f", bench.name, state.round, bench.calls, elapsed_ms))
    end

    state.round = state.round + 1
    if state.round > ROUNDS then
      state.round = 0
      state.index = state.index + 1
    end
  end,
}
