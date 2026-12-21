//! Copy stable IDs while the command still owns its arguments. Resolve them
//! at the next playable frame, outside the execution stack.
use crate::{
    catalogue::Action::{self, *},
    monitor::Event,
    snapshots::Snapshot,
};
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_world::{commands::Written, countries, country_named, World};
use eu4_harmony_remote::CountryTag;

#[derive(Debug, PartialEq)]
pub(crate) enum Order {
    Province(Action, u32),
    Country(Action, CountryTag),
    Abdicate(i16),
    Army(Action, u64),
    Regiment(u64),
}
impl Order {
    pub fn resolve(self, m: &Memory, w: &World, prior: Option<&Snapshot>) -> Option<Event> {
        Some(match self {
            Self::Province(a, p) => Event::province(a, p),
            Self::Country(a, t) => Event::country(a, country_named(m, w, t).ok()?),
            Self::Abdicate(index) => {
                // Resolve against the current table with its checked bounds. The court
                // writes a numeric index even when it happens to be three digits long.
                let tag = countries(m, w).ok()?.into_iter().find(|t| t.normal() && t.index() == index)?;
                Event::country(Abdication, tag)
            }
            Self::Regiment(id) => Event::country(RegimentDisbanded, prior?.regiment_owner(id)?),
            Self::Army(a, id) => Event::country(a, prior?.army_owner(id)?),
        })
    }
}
pub(crate) fn interested(kind: &str) -> bool {
    matches!(
        kind,
        "dismiss_leader"
            | "change_advisor"
            | "join_religion_league"
            | "execute_rebel_acceptance_command"
            | "abdicate_command"
            | "debase_currency"
            | "disband_regiment"
            | "constructbuilding"
            | "cancel_building"
            | "destroybuilding"
            | "make_state_command"
            | "abandon_state_command"
            | "enact_edict"
            | "increase_autonomy_command"
            | "decrease_autonomy_command"
            | "cancel_build_core"
            | "change_culture"
            | "cancel_change_culture"
            | "send_missionary"
            | "enable_unlockable"
            | "disable_unlockable"
            | "complete_mission"
            | "execute_decision_command"
            | "grant_privilege"
            | "revoke_privilege"
            | "promote_advisor"
            | "select_trading_policy"
            | "send_merchant"
            | "cancel_merchant"
            | "spend_power_command"
            | "merge_units"
            | "disband_unit"
            | "split_unit"
    )
}
pub(crate) fn parse(kind: &str, text: &str) -> Option<Order> {
    let c = Written::parse(text).ok()?;
    let province = |a, path: &[&str]| Some(Order::Province(a, c.field(path)?.parse().ok()?));
    let country = |a, path: &[&str]| Some(Order::Country(a, CountryTag(c.field(path)?.as_bytes().try_into().ok()?)));
    let member = |a| country(a, &["members", "dummy"]);
    let unit = |a| {
        let id = c.field(&["unit", "id"])?.parse::<u32>().ok()?;
        let kind = c.field(&["unit", "type"])?.parse::<u32>().ok()?;
        Some(Order::Army(a, (u64::from(id) << 32) | u64::from(kind)))
    };
    match kind {
        "abdicate_command" => {
            let index = c.field(&["country"])?.parse::<i16>().ok()?;
            (index > 0).then_some(Order::Abdicate(index))
        }
        "debase_currency" => country(CurrencyDebased, &["country"]).or_else(|| member(CurrencyDebased)),
        "join_religion_league" => country(ReligiousLeagueJoined, &["country"]),
        "execute_rebel_acceptance_command" => country(RebelDemandsAccepted, &["scope", "country"]),
        "disband_regiment" => Some(Order::Regiment(c.first_id()?)),
        "constructbuilding" => province(BuildingStarted, &["province"]),
        "cancel_building" => province(BuildingCancelled, &["province"]),
        "destroybuilding" => province(BuildingDestroyed, &["province"]),
        "make_state_command" => province(StateCreated, &["province"]),
        "abandon_state_command" => province(StateRemoved, &["province"]),
        "enact_edict" => province(if c.field(&["which"]).is_some() { EdictEnacted } else { EdictRemoved }, &["province"]),
        "increase_autonomy_command" => province(AutonomyIncreased, &["location"]),
        "decrease_autonomy_command" => province(AutonomyDecreased, &["location"]),
        "cancel_build_core" => province(CoreCancelled, &["province"]),
        "change_culture" => province(CultureConversionStarted, &["province"]),
        "cancel_change_culture" => province(CultureConversionCancelled, &["province"]),
        "send_missionary" => province(if c.field(&["cancel"]) == Some("yes") { ConversionCancelled } else { ConversionStarted }, &["location"]),
        "enable_unlockable" if c.field(&["policy"]).is_some() => country(PolicyEnacted, &["country"]),
        "disable_unlockable" if c.field(&["policy"]).is_some() => country(PolicyRemoved, &["country"]),
        "complete_mission" => member(MissionCompleted),
        "execute_decision_command" => country(DecisionTaken, &["scope", "country"]),
        "grant_privilege" => member(EstatePrivilegeGranted),
        "revoke_privilege" => member(EstatePrivilegeRevoked),
        "promote_advisor" => member(AdvisorPromoted),
        "select_trading_policy" => member(TradePolicyChanged),
        "send_merchant" => country(MerchantSent, &["country"]),
        "cancel_merchant" => country(MerchantRecalled, &["country"]),
        "spend_power_command" => match c.field(&["power", "category"])? {
            "9" => province(AssaultStarted, &["power", "data"]),
            "15" => country(InflationReduced, &["country"]),
            "17" => province(CoreStarted, &["power", "data"]),
            "21" => country(HarshTreatment, &["country"]),
            "28" => province(MainTradePortChanged, &["power", "data"]),
            _ => None,
        },
        "merge_units" => unit(ArmyMerged),
        "disband_unit" => unit(ArmyDisbanded),
        "split_unit" => unit(ArmySplit),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn abdication_uses_a_numeric_country_index() {
        let parse_order = |args: &str| parse("abdicate_command", args);
        assert_eq!(parse_order("abdicate_command={ sender=1 country=38 }"), Some(Order::Abdicate(38)));
        assert_eq!(parse_order("abdicate_command={ country=123 }"), Some(Order::Abdicate(123)));
        for args in ["country=0", "country=-1", "country=32768", "sender=1"] {
            assert_eq!(parse_order(&format!("abdicate_command={{ {args} }}")), None);
        }
    }

    #[test]
    fn reads_nested_and_repeated_arguments() {
        assert_eq!(
            parse("complete_mission", r#"complete_mission={ members={ dummy="FRA" dummy="mission" } }"#),
            Some(Order::Country(MissionCompleted, CountryTag(*b"FRA")))
        );
        assert_eq!(parse("merge_units", "merge_units={ unit={ id=12 type=54 } unit={ id=13 type=54 } }"), Some(Order::Army(ArmyMerged, 12 << 32 | 54)));
        assert_eq!(parse("spend_power_command", "spend_power_command={ power={ data=217 category=17 } }"), Some(Order::Province(CoreStarted, 217)));
        assert_eq!(parse("spend_power_command", "spend_power_command={ power={ data=217 category=7 } }"), None);
        assert_eq!(parse("send_missionary", "send_missionary={ location=12 cancel=yes }"), Some(Order::Province(ConversionCancelled, 12)));
        assert_eq!(parse("enable_unlockable", "enable_unlockable={ country=ENG }"), None);
    }
}
