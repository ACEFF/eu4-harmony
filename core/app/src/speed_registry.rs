//! Top-level registry of every speed-up in the core, composed directly from
//! `eu4-harmony-core-speed` and `eu4-harmony-core-render` so those crates stay
//! independent DAG nodes without duplicating the speed-up list.
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::{self, SpeedUp};

static RENDER: [&SpeedUp; 1] = [&eu4_harmony_core_render::drawing::SPEED_UP];

/// Every speed-up group in registration order.
pub(crate) const GROUPS: &[&[&SpeedUp]] = &[&eu4_harmony_core_speed::ALL, &RENDER];

/// Iterates every registered speed-up across all groups.
#[cfg(test)]
pub(crate) fn all() -> impl Iterator<Item = &'static SpeedUp> {
    GROUPS.iter().flat_map(|g| g.iter().copied())
}

/// Every speed-up's points: what the offline checks check and the framework
/// may use, whether startup installs them or not.
pub(crate) fn points() -> Vec<Point> {
    speed_up::declared_points(GROUPS)
}

/// The points startup installs: those of the speed-ups not left to the game.
pub(crate) fn installed() -> Vec<Point> {
    speed_up::installed_points(GROUPS)
}

/// Validates `dev.toml`'s speed-up switches and installs the plan once.
pub(crate) fn init(game_paths: &[String], checked: &[String]) -> eu4_harmony_core_base::Result<()> {
    speed_up::init(GROUPS, game_paths, checked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::speed_up::SpeedUpPlan;

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn every_speed_up_has_a_name_of_its_own_and_a_group() {
        let items: Vec<&SpeedUp> = all().collect();
        // `xtask::scenario::coverage` inspects `eu4_harmony_core_speed::ALL` for checkable speed-ups,
        // so every checkable speed-up across all registered groups must belong to that crate.
        assert_eq!(
            items.iter().filter(|s| s.checkable).count(),
            eu4_harmony_core_speed::ALL.iter().filter(|s| s.checkable).count(),
            "only speed-ups in eu4-harmony-core-speed may set checkable = true",
        );
        for (i, s) in items.iter().enumerate() {
            assert!(items[..i].iter().all(|t| t.name != s.name), "{} twice", s.name);
            assert!(items.iter().all(|t| t.group != s.name), "{} is a group's name too", s.name);
            assert!(["frames", "loading", "memory", "saving", "ai"].contains(&s.group), "{}'s group {}", s.name, s.group);
        }
    }

    #[test]
    fn a_speed_up_is_named_by_its_name_its_group_or_all() {
        let plan = SpeedUpPlan::from_groups(GROUPS, &strings(&["music", "saving"]), &[]).unwrap();
        let expected: Vec<&str> = all().filter(|s| s.name == "music" || s.group == "saving").map(|s| s.name).collect();
        assert_eq!(plan.game_path_names(), expected);

        let all_off = SpeedUpPlan::from_groups(GROUPS, &strings(&["all"]), &[]).unwrap();
        assert_eq!(all_off.game_path_names().len(), all().count());

        let none = SpeedUpPlan::from_groups(GROUPS, &[], &[]).unwrap();
        assert!(none.game_path_names().is_empty() && none.checked_names().is_empty());
        assert!(none.report_lines().is_empty());
    }

    #[test]
    fn only_what_can_be_checked_is_and_the_game_s_path_comes_first() {
        let all_checked = SpeedUpPlan::from_groups(GROUPS, &[], &strings(&["all"])).unwrap();
        let expected_checkable: Vec<&str> = all().filter(|s| s.checkable).map(|s| s.name).collect();
        assert_eq!(all_checked.checked_names(), expected_checkable);

        let both = SpeedUpPlan::from_groups(GROUPS, &strings(&["music"]), &strings(&["loading"])).unwrap();
        let expected_loading: Vec<&str> = all().filter(|s| s.group == "loading" && s.checkable && s.name != "music").map(|s| s.name).collect();
        assert_eq!(both.game_path_names(), ["music"]);
        assert_eq!(both.checked_names(), expected_loading);

        assert!(SpeedUpPlan::from_groups(GROUPS, &[], &strings(&["children"])).err().unwrap().contains("cannot be checked"));
        assert!(SpeedUpPlan::from_groups(GROUPS, &strings(&["muisc"]), &[]).err().unwrap().contains("no speed-up"));
    }

    #[test]
    fn the_report_names_what_was_chosen() {
        let plan = SpeedUpPlan::from_groups(GROUPS, &strings(&["frames"]), &strings(&["army-checks"])).unwrap();
        let frames: Vec<&str> = all().filter(|s| s.group == "frames").map(|s| s.name).collect();
        assert_eq!(
            plan.report_lines(),
            [format!("speed-ups left to the game: {}", frames.join(", ")), "speed-ups checked against the game: army-checks".to_string()]
        );
    }

    #[test]
    fn the_example_dev_toml_names_every_speed_up_and_group() {
        let example = include_str!("../../dev.toml.example");
        for s in all() {
            assert!(example.contains(s.name), "{}", s.name);
            assert!(example.contains(&format!("(group \"{}\")", s.group)) || example.contains(&format!("(\"{}\")", s.group)), "{}", s.group);
        }
    }

    #[cfg(feature = "dev")]
    #[test]
    fn plan_driven_validation_refuses_drawing_tools_when_drawing_is_disabled_by_name_group_or_all() {
        use eu4_harmony_core_dev::options::Options;
        let drawing = &eu4_harmony_core_render::drawing::SPEED_UP;
        for switch in ["drawing-thread", "frames", "all"] {
            let text = format!("[crossings]\nenabled = true\n[test-switches]\ngame-paths = [\"{switch}\"]\n");
            let opts = Options::parse(&text).unwrap();
            let plan = SpeedUpPlan::from_groups(GROUPS, &opts.test_switches.game_paths, &opts.test_switches.checked).unwrap();
            assert!(plan.is_game_path(drawing), "{switch} should disable drawing-thread");
            assert!(opts.validate_drawing_speed_up(plan.is_game_path(drawing)).is_err());
        }
        let ok_opts = Options::parse("[crossings]\nenabled = true\n[test-switches]\ngame-paths = [\"saving\"]\n").unwrap();
        let ok_plan = SpeedUpPlan::from_groups(GROUPS, &ok_opts.test_switches.game_paths, &ok_opts.test_switches.checked).unwrap();
        assert!(!ok_plan.is_game_path(drawing));
        assert!(ok_opts.validate_drawing_speed_up(ok_plan.is_game_path(drawing)).is_ok());
    }

    #[cfg(feature = "dev")]
    #[test]
    fn a_comparison_is_counted_and_a_difference_too() {
        use eu4_harmony_core_native::speed_up::{compared, differences};
        let _ = speed_up::init(GROUPS, &[], &[]);
        let speed_up = eu4_harmony_core_speed::ALL.iter().copied().find(|s| s.checkable).unwrap();
        let (checked, differed) = differences(speed_up);
        compared(speed_up, true, || unreachable!("an agreement says nothing"));
        compared(speed_up, false, || "the sum".into());
        assert_eq!(differences(speed_up), (checked + 2, differed + 1));
    }
}
