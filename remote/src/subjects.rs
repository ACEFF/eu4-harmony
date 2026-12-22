//! Subjects: the interactions the subjects view offers the player toward one
//! of the player's subjects, each named by the game's key for it, such as
//! `scutage`, and carrying one out, as the view's button does. Annexing and
//! integrating a subject are the diplomacy panel's (`diplomacy.annex`,
//! `diplomacy.integrate`).
use crate::choices::Choice;
use crate::{CountryTag, Date, ProvinceId};
use serde::{Deserialize, Serialize};

group! {
    /// The interactions with the player's subjects.
    "subject": SubjectRequest, SubjectAnswer;

    /// Live liberty desire of one of the player's subjects, as the game
    /// computes it from its current modifiers, relations and active subject
    /// interactions. All numeric values are integer thousandths of a percent
    /// (50000 is 50%). Refused (`rejected`) when the country is not a subject
    /// of the player's.
    country LibertyDesire "liberty_desire" {
        /// The subject.
        subject: CountryTag,
    } -> SubjectLibertyDesire, "liberty_desire (clamped effective value), raw (unclamped sum before the game's min/max bounds), disloyal_at (the game's HIGH_LIBERTY_DESIRE threshold) and disloyal (whether liberty_desire >= disloyal_at); all numeric fields in integer thousandths";
    /// The interactions the game has for the player toward a subject: those
    /// the player's country may use at all, each with whether the player can
    /// now and, when not, the reasons its tooltip gives; one going on is
    /// `active`, and doing it again stops it. A colonial subject whose type
    /// the view lets the player release has `release_colony` among them,
    /// the view's "Give Independence to Colony".
    country Options "options" {
        /// The subject.
        subject: CountryTag,
    } -> Vec<SubjectInteraction>, "the interactions: interaction (its key), name, active, liberty_desire_change (integer thousandths added to raw liberty desire when toggled now, null when not modeled), can, reasons, cost";
    /// Carries out an interaction with a subject, or stops one going on, as
    /// the subjects view's button does. `release_colony` gives the colony its
    /// independence, as a free nation. `rejected` when the game does not let
    /// the player, with its reasons; `invalid_argument` for an interaction
    /// the game has not.
    country Interact "interact" {
        /// The subject.
        subject: CountryTag,
        /// The interaction's key, as `subject.options` lists it, such as
        /// `scutage`.
        interaction: String,
        /// The third country some interactions are about.
        third_party: Option<CountryTag>,
        /// The province some interactions are about, as their window has the
        /// player pick it: the one given (`grant_province`), claimed
        /// (`grant_core_claim`), given back (`return_land`), fortified
        /// (`fortify_march`) or taken (`seize_territory`).
        province: Option<ProvinceId>,
    } -> (), "nothing: the game carried it out";
    /// Tribute state and available tribute types for one of the player's
    /// subjects, matching the subjects view's six tribute buttons. Refused
    /// (`rejected`) when the country is not a subject of the player's.
    country TributeOptions "tribute_options" {
        /// The subject.
        subject: CountryTag,
    } -> SubjectTributeOptions, "can_send_tribute, current (none, cash, adm, dip, mil, manpower or null), cooldown_until (date or null), and options (one per tribute type: tribute_type, name, active, amount in integer thousandths, can, reasons, cost)";
    /// Changes the tribute type demanded from one of the player's tributary
    /// subjects, enforcing the subjects view's checks (Mandate of Heaven DLC,
    /// `can_send_tribute`, different from current type, one-month cooldown and
    /// positive yearly tribute for non-`none` types). Refused (`rejected`)
    /// with the game's reasons when not allowed.
    country SetTribute "set_tribute" {
        /// The tributary subject.
        subject: CountryTag,
        /// Target tribute type: `none`, `cash`, `adm`, `dip`, `mil` or
        /// `manpower`.
        tribute_type: TributeType,
    } -> (), "nothing: the game changed the tribute type";
}

/// What a tributary subject pays its overlord each year, matching the six
/// tribute buttons in the subjects view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, crate::shape::Shaped)]
#[serde(rename_all = "snake_case")]
pub enum TributeType {
    /// No tribute demanded.
    None,
    /// Ducats.
    Cash,
    /// Administrative power.
    Adm,
    /// Diplomatic power.
    Dip,
    /// Military power.
    Mil,
    /// Manpower.
    Manpower,
}

impl TributeType {
    /// The six tribute types in subjects-view order.
    pub const ALL: [Self; 6] = [Self::None, Self::Cash, Self::Adm, Self::Dip, Self::Mil, Self::Manpower];

    /// Lowercase key matching serde serialization.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Cash => "cash",
            Self::Adm => "adm",
            Self::Dip => "dip",
            Self::Mil => "mil",
            Self::Manpower => "manpower",
        }
    }
}

/// Tribute state and available tribute types for one of the player's subjects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct SubjectTributeOptions {
    /// Whether the game offers tribute selection for this subject (Mandate of
    /// Heaven DLC active and subject type has `can_send_tribute = yes`).
    pub can_send_tribute: bool,
    /// The tribute type currently demanded from this subject; null when unset
    /// or when the subject cannot send tribute.
    pub current: Option<TributeType>,
    /// Date when the one-month tribute change cooldown expires, if currently
    /// active; null otherwise.
    pub cooldown_until: Option<Date>,
    /// The six tribute types in subjects-view order (`none`, `cash`, `adm`,
    /// `dip`, `mil`, `manpower`); empty when `can_send_tribute` is false.
    pub options: Vec<SubjectTributeOption>,
}

/// One tribute type offered for a tributary subject.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct SubjectTributeOption {
    /// Tribute type key (`none`, `cash`, `adm`, `dip`, `mil`, `manpower`).
    pub tribute_type: TributeType,
    /// Its name, as the view shows it, in the player language.
    pub name: String,
    /// True when this is the subject's currently selected tribute type.
    pub active: bool,
    /// Estimated yearly tribute amount in integer thousandths (`1000` is `1`
    /// ducat, `1` monarch point or `1` manpower unit; `0` for `none` or
    /// insufficient base).
    pub amount: i32,
    #[serde(flatten)]
    pub choice: Choice,
}

/// Live liberty desire of a subject, in integer thousandths of a percent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct SubjectLibertyDesire {
    /// Clamped effective liberty desire (integer thousandths, 0..=100000 in vanilla).
    pub liberty_desire: i32,
    /// Unclamped sum before the game's `MIN_LIBERTY_DESIRE` / `MAX_LIBERTY_DESIRE` bounds (integer thousandths).
    pub raw: i32,
    /// Threshold at or above which the subject is disloyal (`HIGH_LIBERTY_DESIRE`, 50000 in vanilla).
    pub disloyal_at: i32,
    /// Whether `liberty_desire >= disloyal_at`.
    pub disloyal: bool,
}

/// An interaction with a subject.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct SubjectInteraction {
    /// The game's key for it, such as `scutage` or `place_relative_on_throne`.
    pub interaction: String,
    /// Its name, as the view shows it, in the player language.
    pub name: String,
    /// It is going on with this subject, and doing it again stops it.
    pub active: bool,
    /// Immediate change to the subject's raw liberty desire (in integer
    /// thousandths) if carried out now (negative when cancelling an active
    /// interaction), for ongoing interactions driven by a single define
    /// (`embargo_rivals`, `support_loyalists`, `send_officers`, `divert_trade`);
    /// null otherwise.
    pub liberty_desire_change: Option<i32>,
    #[serde(flatten)]
    pub choice: Choice,
}
