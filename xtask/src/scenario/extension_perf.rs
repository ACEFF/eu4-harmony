//! `extension-perf`: end-to-end Lua extension capability throughput benchmark
//! in the real game. Loads the `qa-perf` test mod on a paused session (1444
//! Ming by default, or an explicit `--extension-perf.save <name>`), runs one
//! warmup round plus five measured rounds per benchmark one round per safe
//! frame, and records per-benchmark median/mean durations and microseconds per
//! call.
use super::{logs::Mark, text, Build, Game, Parameter, Parameters, Played, Scenario, Stop};
use eu4_harmony_remote::{
    menu::MenuRequest,
    script::{FlagState, Scope, ScriptRequest},
    session::Session,
    time::TimeRequest,
    CountryTag,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

pub struct ExtensionPerf;

const MOD_ID: &str = "qa-perf";
const GO_FLAG: &str = "qa_perf_go";
const DONE_FLAG: &str = "qa_perf_done";
const EXPECTED_ROUNDS: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(180);

const EXPECTED_BENCHMARKS: [&str; 17] = [
    "session_get",
    "time_get",
    "province_list",
    "province_get",
    "province_neighbors",
    "province_modifiers",
    "country_budget",
    "country_get",
    "country_modifiers",
    "building_candidates",
    "army_list",
    "script_flag_existing",
    "script_flag_missing",
    "script_flag_write",
    "script_variable_rw",
    "map_paint",
    "window_rows",
];

impl Scenario for ExtensionPerf {
    fn name(&self) -> &'static str {
        "extension-perf"
    }

    fn about(&self) -> &'static str {
        "Lua extension capability throughput benchmark in a paused real game (reads, lookups, script CRUD, map paint, window rows)"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Player
    }

    fn minutes(&self) -> u32 {
        2
    }

    fn alone(&self) -> bool {
        true
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[
            Parameter { name: "country", default: "MNG", about: "the country for a fresh 1444 game when `save` is empty" },
            Parameter { name: "save", default: "", about: "optional save name to load instead of starting a fresh 1444 game" },
        ]
    }

    fn saves(&self, parameters: &Parameters) -> Vec<String> {
        let save = parameters.text("save");
        if save.is_empty() {
            Vec::new()
        } else {
            vec![save]
        }
    }

    fn mods(&self, _: &Parameters) -> Vec<PathBuf> {
        vec![crate::repo().join("xtask/src/scenario/mods").join(MOD_ID)]
    }

    fn play(&self, game: &mut Game, parameters: &Parameters, record: &mut Value) -> Played<()> {
        let save = parameters.text("save");
        let country = parameters.text("country");
        let user = game.user()?;
        let mark = Mark::of_extension(&user, MOD_ID);

        let began: Session = if save.is_empty() {
            let tag = CountryTag::parse(&country).ok_or_else(|| Stop::Failed(format!("no country tag {country:?}")))?;
            game.ask(&MenuRequest::Start { country: Some(tag) })?
        } else {
            let name = crate::saves::save_name(&save);
            game.ask(&MenuRequest::Load { save: name })?
        };
        let load_error = Mark::default()
            .messages(&user.core_log(), eu4_harmony_logging::CORE)
            .into_iter()
            .find(|line| line.contains(&format!("extension \"{MOD_ID}\" not loaded:")));
        game.check(load_error.is_none(), load_error.unwrap_or_default())?;
        game.check(began.player.is_some(), "extension-perf requires a played country (observe-mode saves are not supported)")?;
        let _: () = game.ask(&TimeRequest::Pause {})?;
        let _: () = game.ask_as_game(&ScriptRequest::ClearFlag { scope: Scope::Global(true), name: DONE_FLAG.into() })?;
        let _: () = game.ask_as_game(&ScriptRequest::SetFlag { scope: Scope::Global(true), name: GO_FLAG.into() })?;

        let started = Instant::now();
        loop {
            let flag: FlagState = game.ask_as_game(&ScriptRequest::Flag { scope: Scope::Global(true), name: DONE_FLAG.into() })?;
            if flag.set {
                break;
            }
            if started.elapsed() > TIMEOUT {
                return Err(Stop::Hung(format!("{MOD_ID} did not finish within {} s", TIMEOUT.as_secs())));
            }
            thread::sleep(Duration::from_millis(100));
        }
        let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
        game.return_to_menu()?;

        let lines = mark.extension_messages(&user, MOD_ID);
        let setup = lines.iter().find(|l| l.starts_with("qa-perf setup ")).cloned().unwrap_or_default();
        let failures: Vec<&String> = lines.iter().filter(|l| l.starts_with("qa-perf FAIL ")).collect();
        let handler_errors: Vec<&String> = lines.iter().filter(|l| l.starts_with("error in ")).collect();
        let done = lines.iter().any(|l| l == "qa-perf done");
        let stopped = lines.iter().any(|l| l.starts_with("stopped:"));
        let slow_stretches = lines.iter().filter(|l| l.starts_with("slow stretch:")).count();

        let (order, samples) = parse_samples(&lines);
        let benchmarks: Vec<Value> = order.iter().filter_map(|name| samples.get(name).map(|entry| summarize(name, entry))).collect();

        *record = json!({
            "date": began.date.to_string(),
            "player": began.player.map(|t| t.to_string()),
            "save": if save.is_empty() { Value::Null } else { Value::String(save) },
            "setup": setup,
            "wall_ms": round3(wall_ms),
            "slow_stretches": slow_stretches,
            "stopped": stopped,
            "failures": failures,
            "handler_errors": handler_errors,
            "benchmarks": benchmarks,
        });

        game.check(!stopped, format!("{MOD_ID} was stopped during the benchmark"))?;
        game.check(failures.is_empty(), format!("{MOD_ID} failures: {failures:?}"))?;
        game.check(handler_errors.is_empty(), format!("{MOD_ID} handler errors: {handler_errors:?}"))?;
        game.check(done, format!("{MOD_ID} did not log completion"))?;
        let missing: Vec<&str> = EXPECTED_BENCHMARKS.iter().copied().filter(|&name| !samples.contains_key(name)).collect();
        game.check(missing.is_empty(), format!("{MOD_ID} missing benchmarks: {missing:?}"))?;
        for name in &order {
            let count = samples[name].ms.len();
            game.check(count == EXPECTED_ROUNDS, format!("{MOD_ID} benchmark {name} recorded {count} rounds, expected {EXPECTED_ROUNDS}"))?;
        }
        Ok(())
    }

    fn report(&self, record: &Value) -> Vec<String> {
        let Some(list) = record["benchmarks"].as_array() else {
            return Vec::new();
        };
        let mut md = vec![
            "### Extension capability throughput".to_string(),
            String::new(),
            format!(
                "Session date: `{}` | Player: `{}` | Wall time: {} ms | Slow stretches: {}",
                text(&record["date"]),
                text(&record["player"]),
                text(&record["wall_ms"]),
                text(&record["slow_stretches"]),
            ),
            String::new(),
            "| Benchmark | Calls | Median (ms) | Mean (ms) | Min / Max (ms) | µs / call (median) |".into(),
            "| --- | ---: | ---: | ---: | ---: | ---: |".into(),
        ];
        for b in list {
            md.push(format!(
                "| `{}` | {} | {:.3} | {:.3} | {:.3} / {:.3} | {:.2} |",
                text(&b["name"]),
                text(&b["calls"]),
                b["median_ms"].as_f64().unwrap_or(0.0),
                b["mean_ms"].as_f64().unwrap_or(0.0),
                b["min_ms"].as_f64().unwrap_or(0.0),
                b["max_ms"].as_f64().unwrap_or(0.0),
                b["us_per_call"].as_f64().unwrap_or(0.0),
            ));
        }
        md
    }
}

struct Samples {
    calls: u64,
    ms: Vec<f64>,
}

fn parse_samples(lines: &[String]) -> (Vec<String>, BTreeMap<String, Samples>) {
    let mut order = Vec::new();
    let mut map: BTreeMap<String, Samples> = BTreeMap::new();
    for line in lines {
        let Some(rest) = line.strip_prefix("qa-perf bench ") else { continue };
        let mut parts = rest.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let (mut calls, mut ms) = (None, None);
        for kv in parts {
            if let Some(v) = kv.strip_prefix("calls=") {
                calls = v.parse::<u64>().ok();
            } else if let Some(v) = kv.strip_prefix("ms=") {
                ms = v.parse::<f64>().ok().filter(|n| n.is_finite());
            }
        }
        let (Some(calls), Some(ms)) = (calls, ms) else { continue };
        if !map.contains_key(name) {
            order.push(name.to_string());
        }
        let entry = map.entry(name.to_string()).or_insert_with(|| Samples { calls, ms: Vec::new() });
        entry.calls = calls;
        entry.ms.push(ms);
    }
    (order, map)
}

fn summarize(name: &str, samples: &Samples) -> Value {
    let mut sorted = samples.ms.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let median = if n == 0 {
        0.0
    } else if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    };
    let mean = if n == 0 { 0.0 } else { sorted.iter().sum::<f64>() / n as f64 };
    let min = sorted.first().copied().unwrap_or(0.0);
    let max = sorted.last().copied().unwrap_or(0.0);
    let us_per_call = if samples.calls == 0 { 0.0 } else { median * 1000.0 / samples.calls as f64 };
    json!({
        "name": name,
        "calls": samples.calls,
        "rounds": n,
        "median_ms": round3(median),
        "mean_ms": round3(mean),
        "min_ms": round3(min),
        "max_ms": round3(max),
        "us_per_call": (us_per_call * 100.0).round() / 100.0,
    })
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_summarizes_benchmark_lines() {
        let lines = vec![
            "qa-perf setup player=MNG countries=500 provinces=4900".into(),
            "qa-perf bench province_list round=1 calls=10 ms=42.000".into(),
            "qa-perf bench province_list round=2 calls=10 ms=38.000".into(),
            "qa-perf bench province_list round=3 calls=10 ms=40.000".into(),
            "qa-perf bench province_list round=4 calls=10 ms=NaN".into(),
            "qa-perf bench bad_line calls=abc ms=10.0".into(),
            "qa-perf bench time_get round=1 calls=2000 ms=10.000".into(),
            "qa-perf bench time_get round=2 calls=2000 ms=14.000".into(),
            "qa-perf done".into(),
        ];
        let (order, samples) = parse_samples(&lines);
        assert_eq!(order, ["province_list", "time_get"]);
        let summary = summarize("province_list", &samples["province_list"]);
        assert_eq!(summary["calls"], 10);
        assert_eq!(summary["rounds"], 3);
        assert_eq!(summary["median_ms"], 40.0);
        assert_eq!(summary["mean_ms"], 40.0);
        assert_eq!(summary["us_per_call"], 4000.0);
        let even = summarize("time_get", &samples["time_get"]);
        assert_eq!(even["median_ms"], 12.0);
        assert!(ExtensionPerf.report(&json!({})).is_empty());
        let rendered = ExtensionPerf.report(&json!({
            "date": "1444.11.11",
            "player": "MNG",
            "wall_ms": 100.0,
            "slow_stretches": 0,
            "benchmarks": [summary],
        }));
        assert!(rendered.iter().any(|l| l.contains("`province_list`")));
    }
}
