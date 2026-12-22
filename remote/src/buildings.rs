//! Buildings: what the province view's building panel offers the player in a
//! province, and building, cancelling and destroying one there.
use crate::{choices::Choice, CountryTag, Date, ProvinceId};
use serde::{Deserialize, Serialize};

group! {
    /// The buildings of the player's provinces.
    "building": BuildingRequest, BuildingAnswer;

    /// All buildings defined by the game and loaded mods, in database index
    /// order: key, localized name for the player's country, base cost in
    /// integer thousandths, the lower-tier building it upgrades from (if any),
    /// and whether it participates in generic manufactory matching.
    country Catalog "catalog" {} -> Vec<BuildingDefinition>, "the buildings: building (key), name, base_cost (integer thousandths), obsoletes (key or null), is_manufactory";
    /// Effective building construction panel layout parsed from the active
    /// game and mods' `.gui` files through PhysFS (`provinceview.gui` /
    /// `macrobuildinterface.gui`): bounding size, decorative icons (category
    /// banners, category icons, upgrade arrows), localized category titles,
    /// and clickable building slots with their resolved sprites and positions.
    game Panel "panel" {} -> BuildingPanel, "width, height, icons (sprite, frame, x, y), labels (text, x, y, width, height, align), slots (building, sprite, x, y)";
    /// Macrobuilder-style candidate evaluation for one building (or the
    /// generic `"manufactory"`, resolved per province by trade good) across
    /// the player's provinces and optionally their subjects'. Returns live
    /// treasury and every candidate province that does not already have the
    /// building, ordered by benefit_per_cost descending, development
    /// descending, then province ID ascending. All numeric values are integer
    /// thousandths.
    country Candidates "candidates" {
        /// The building's content key (such as `workshop`) or `"manufactory"`.
        building: String,
        /// Include provinces owned by the player's direct subjects (false when omitted).
        include_subjects: Option<bool>,
    } -> BuildingCandidates, "building, treasury (integer thousandths), candidates: province, owner, resolved_building, can, can_ignore_treasury, reasons, cost, benefit, benefit_per_cost, development";
    /// What the building panel offers the player in a province now: for
    /// each building the game has, building it, or destroying it where it
    /// stands, with whether the player can, the game's reasons why not and
    /// the cost; cancelling what is being built; and what is being built.
    /// In the player's view what is being built in another country's
    /// province is left out, as the province view does.
    country Options "options" {
        /// The province.
        province: ProvinceId,
    } -> BuildingOptions, "province; constructing (building, progress from 0 to 1, finished, builder; null when nothing is being built); options: action (build, cancel or destroy), building, can, reasons, cost";
    /// Starts building a building in the province, for ducats, as the
    /// building panel's button does. Refused with the game's reasons, one a
    /// line, as building.options gives them.
    country Build "build" {
        /// The province.
        province: ProvinceId,
        /// The building's content key, such as `marketplace`.
        building: String,
    } -> (), "null once the building is being built";
    /// Cancels the building the player is building in the province, as the
    /// building panel's button does; the game gives back what it gives back.
    country Cancel "cancel" {
        /// The province.
        province: ProvinceId,
    } -> (), "null once done";
    /// Destroys a building that stands in one of the player's provinces, as
    /// the building panel's button does once the player confirms.
    country Destroy "destroy" {
        /// The province.
        province: ProvinceId,
        /// The building's content key.
        building: String,
    } -> (), "null once done";
}

/// Effective native building panel layout extracted from loaded `.gui` files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingPanel {
    /// Bounding width of the parsed building panel content, in pixels.
    pub width: i32,
    /// Bounding height of the parsed building panel content, in pixels.
    pub height: i32,
    /// Decorative icons: category banners, category icons, upgrade arrows.
    pub icons: Vec<BuildingPanelIcon>,
    /// Localized category titles shown on banners.
    pub labels: Vec<BuildingPanelLabel>,
    /// Building buttons (`build_<key>`) with their resolved sprites and coordinates.
    pub slots: Vec<BuildingPanelSlot>,
}

/// One decorative icon in the native building panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingPanelIcon {
    pub sprite: String,
    pub frame: u32,
    pub x: i32,
    pub y: i32,
}

/// One localized category label in the native building panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingPanelLabel {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub align: String,
}

/// One clickable building slot in the native building panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingPanelSlot {
    /// Building content key (or `"manufactory"` for the generic manufactory slot).
    pub building: String,
    /// Resolved icon sprite name (such as `GFX_workshop` or a mod's `GFX_<key>`).
    pub sprite: String,
    pub x: i32,
    pub y: i32,
}

/// One building definition from the game's building database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingDefinition {
    /// The building's content key, such as `temple` or `workshop`.
    pub building: String,
    /// Its localized display name for the player's country.
    pub name: String,
    /// Base cost in integer thousandths of ducats (`100000` is 100 ducats).
    pub base_cost: i32,
    /// The lower-tier building key it replaces on completion, if any.
    pub obsoletes: Option<String>,
    /// Whether this building participates in generic `"manufactory"` trade-good matching.
    pub is_manufactory: bool,
}

/// Macrobuilder-style candidate evaluation for a building across candidate provinces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingCandidates {
    /// The requested building key (or `"manufactory"`).
    pub building: String,
    /// Live player treasury in integer thousandths of ducats.
    pub treasury: i32,
    /// Candidate provinces that do not already have the resolved building.
    pub candidates: Vec<BuildingCandidate>,
}

/// One province evaluated for building a specific building.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingCandidate {
    /// The province number.
    pub province: ProvinceId,
    /// The province's owner tag.
    pub owner: CountryTag,
    /// Actual building key that would be built (differs from request for `"manufactory"`).
    pub resolved_building: String,
    /// Whether the player can start building it right now (including treasury).
    pub can: bool,
    /// Whether native structural checks pass ignoring treasury shortage.
    pub can_ignore_treasury: bool,
    /// Native refusal reasons when `can` is false.
    pub reasons: Vec<String>,
    /// Actual cost in integer thousandths of ducats.
    pub cost: i32,
    /// Macrobuilder expected benefit in integer thousandths (0 for non-numeric utility buildings).
    pub benefit: i32,
    /// Expected benefit per 1000 ducats of cost (integer thousandths, matching macrobuilder value/cost ranking).
    pub benefit_per_cost: i64,
    /// Total province development in integer thousandths (`tax + production + manpower`).
    pub development: i32,
}

/// What the building panel offers in one province.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingOptions {
    pub province: ProvinceId,
    /// The building being built there, by whoever builds it; null when none.
    pub constructing: Option<BuildingConstruction>,
    /// One for each building the game has: `build` where it does not stand,
    /// `destroy` where it does; and `cancel` while one is being built.
    pub options: Vec<BuildingOption>,
}

/// A building being built.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingConstruction {
    /// Its content key.
    pub building: String,
    /// How far it is, from 0 to 1.
    pub progress: f64,
    /// The day it is to be finished.
    pub finished: Date,
    /// Who builds it.
    pub builder: CountryTag,
}

/// One thing the building panel offers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct BuildingOption {
    /// The capability of this group that does it: `build`, `cancel` or
    /// `destroy`.
    pub action: String,
    /// The building's content key.
    pub building: String,
    #[serde(flatten)]
    pub choice: Choice,
}
