//! Subjects: the interactions the subjects view offers the player toward one
//! of the player's subjects, and carrying one out (docs/game/countries/subjects.md).
//!
//! The game has a fixed set of interactions, each a static object of a class
//! of its own, whose number is the token of its key. One is carried out by the
//! game's `subject` command, which names the overlord, the subject and the
//! interaction; its check asks the interaction's own conditions, which write
//! their reasons as the view's tooltip shows them. The framework writes that
//! command, has the game read it, asks its checks, and posts it through the
//! command layer.
use super::commands::{write, Block};
use super::{action, commands, countries, country, fail, modifiers, with_state, Country, Ctx, GResult, Session, Status, Tag};
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::campaign::{country as country_fields, functions, tag};
use eu4_harmony_core_native::points::{GameFunction, Point};
use eu4_harmony_core_native::game_text;
use eu4_harmony_remote::{
    choices::Choice,
    subjects::{args, SubjectInteraction as Listed, SubjectLibertyDesire, SubjectTributeOption, SubjectTributeOptions, TributeType},
    Date, ProvinceId,
};

/// An interaction: its key, its number (the key's token), the static object
/// the game keeps it in, that object's class, and the define global RVA added
/// to raw liberty desire while ongoing (for single-define ongoing interactions
/// in `0x3ca1a0`); [`points`] keeps where the game's static initializer makes
/// the object and where `0x3ca1a0` reads each define.
struct Interaction {
    key: &'static str,
    token: u32,
    object: usize,
    class: usize,
    liberty_desire_define: Option<usize>,
}

const INTERACTIONS: &[Interaction] = &[
    Interaction { key: "placate_rulers", token: 0x31d9, object: 0x1fd5238, class: 0x1ce6d80, liberty_desire_define: None },
    Interaction { key: "knowledge_sharing", token: 0x3776, object: 0x1fd5248, class: 0x1ce6f30, liberty_desire_define: None },
    Interaction { key: "change_colonial_type", token: 0x3bb4, object: 0x1fd5258, class: 0x1ce6ea0, liberty_desire_define: None },
    Interaction { key: "upgrade_subject_type", token: 0x3bb9, object: 0x1fd5268, class: 0x1ce6ee8, liberty_desire_define: None },
    Interaction { key: "embargo_rivals", token: 0x31da, object: 0x1fd5278, class: 0x1ce6e58, liberty_desire_define: Some(EMBARGO_RIVALS_LIBERTY) },
    Interaction { key: "place_relative_on_throne", token: 0x31dd, object: 0x1fd5288, class: 0x1ce6dc8, liberty_desire_define: None },
    Interaction { key: "enforce_religion", token: 0x31de, object: 0x1fd5298, class: 0x1ce6e10, liberty_desire_define: None },
    Interaction { key: "scutage", token: 0x31df, object: 0x1fd52a8, class: 0x1ce6af8, liberty_desire_define: None },
    Interaction { key: "subsidize_armies", token: 0x31e0, object: 0x1fd52b8, class: 0x1ce6b40, liberty_desire_define: None },
    Interaction { key: "enforce_culture", token: 0x3220, object: 0x1fd52c8, class: 0x1ce6a68, liberty_desire_define: None },
    Interaction { key: "siphon_income", token: 0x3221, object: 0x1fd52d8, class: 0x1ce6ab0, liberty_desire_define: None },
    Interaction { key: "seize_court_resources", token: 0x3d87, object: 0x1fd52e8, class: 0x1ce6a20, liberty_desire_define: None },
    Interaction { key: "request_extra_levies", token: 0x3d88, object: 0x1fd52f8, class: 0x1ce6990, liberty_desire_define: None },
    Interaction { key: "grant_administrative_autonomy", token: 0x3d89, object: 0x1fd5308, class: 0x1ce69d8, liberty_desire_define: None },
    Interaction { key: "support_loyalists", token: 0x3222, object: 0x1fd5318, class: 0x1ce6ca8, liberty_desire_define: Some(SUPPORT_LOYALISTS_LIBERTY) },
    Interaction { key: "send_officers", token: 0x3223, object: 0x1fd5328, class: 0x1ce6cf0, liberty_desire_define: Some(SEND_OFFICERS_LIBERTY) },
    Interaction { key: "divert_trade", token: 0x3224, object: 0x1fd5338, class: 0x1ce6c60, liberty_desire_define: Some(DIVERT_TRADE_LIBERTY) },
    Interaction { key: "fortify_march", token: 0x31e1, object: 0x1fd5348, class: 0x1ce6bd0, liberty_desire_define: None },
    Interaction { key: "seize_territory", token: 0x3225, object: 0x1fd5358, class: 0x1ce6c18, liberty_desire_define: None },
    Interaction { key: "start_colonial_war", token: 0x3226, object: 0x1fd5368, class: 0x1ce6b88, liberty_desire_define: None },
    Interaction { key: "replace_governor", token: 0x3227, object: 0x1fd5378, class: 0x1ce6618, liberty_desire_define: None },
    Interaction { key: "grant_province", token: 0x324a, object: 0x1fd54b8, class: 0x1ce6588, liberty_desire_define: None },
    Interaction { key: "grant_core_claim", token: 0x324b, object: 0x1fd54a8, class: 0x1ce65d0, liberty_desire_define: None },
    Interaction { key: "sacrifice_ruler", token: 0x3304, object: 0x1fd5498, class: 0x1ce64f8, liberty_desire_define: None },
    Interaction { key: "sacrifice_heir", token: 0x3305, object: 0x1fd5488, class: 0x1ce6540, liberty_desire_define: None },
    Interaction { key: "increase_tariffs", token: 0x324d, object: 0x1fd5388, class: 0x1ce6468, liberty_desire_define: None },
    Interaction { key: "decrease_tariffs", token: 0x324e, object: 0x1fd5398, class: 0x1ce64b0, liberty_desire_define: None },
    Interaction { key: "customize_subject", token: 0x3306, object: 0x1fd53a8, class: 0x1ce6900, liberty_desire_define: None },
    Interaction { key: "takeondebt", token: 0x3469, object: 0x1fd53b8, class: 0x1ce6948, liberty_desire_define: None },
    Interaction { key: "bestow_gifts", token: 0x35cc, object: 0x1fd53c8, class: 0x1ce6870, liberty_desire_define: None },
    Interaction { key: "send_additional_troops", token: 0x35cd, object: 0x1fd53d8, class: 0x1ce68b8, liberty_desire_define: None },
    Interaction { key: "demand_artifacts", token: 0x35ce, object: 0x1fd53e8, class: 0x1ce6798, liberty_desire_define: None },
    Interaction { key: "demand_additional_tribute", token: 0x35cf, object: 0x1fd53f8, class: 0x1ce67e0, liberty_desire_define: None },
    Interaction { key: "force_seppuku", token: 0x35f9, object: 0x1fd5408, class: 0x1ce6828, liberty_desire_define: None },
    Interaction { key: "return_land", token: 0x35fa, object: 0x1fd5418, class: 0x1ce6708, liberty_desire_define: None },
    Interaction { key: "contribute_to_capital", token: 0x35fb, object: 0x1fd5428, class: 0x1ce6750, liberty_desire_define: None },
    Interaction { key: "conscript_general", token: 0x35fc, object: 0x1fd5438, class: 0x1ce63d8, liberty_desire_define: None },
    Interaction { key: "force_isolation", token: 0x35fd, object: 0x1fd5448, class: 0x1ce6420, liberty_desire_define: None },
    Interaction { key: "press_sailors", token: 0x33b4, object: 0x1fd5458, class: 0x1ce6390, liberty_desire_define: None },
    Interaction { key: "allow_settlement_growth", token: 0x3a94, object: 0x1fd5468, class: 0x1ce6348, liberty_desire_define: None },
    Interaction { key: "block_settlement_growth", token: 0x3a93, object: 0x1fd5478, class: 0x1ce6300, liberty_desire_define: None },
];

/// A subject's unclamped liberty desire in integer thousandths, as the game
/// computes it from modifiers, relations and active subject interactions:
/// `(subject, out, modifiers_values, tooltip_or_null, indent, invert_colors) -> out`.
const LIBERTY_DESIRE: GameFunction<6> = GameFunction::at(0x3ca1a0);
/// `NCountry` defines in integer thousandths: disloyalty threshold, clamped
/// effective bounds, per-source influence clamp bounds, and the four ongoing
/// interactions added directly in `0x3ca1a0`.
const HIGH_LIBERTY_DESIRE: usize = 0x233daf0;
const MIN_LIBERTY_DESIRE: usize = 0x233dda4;
const MAX_LIBERTY_DESIRE: usize = 0x233dbcc;
const MIN_LIBERTY_DESIRE_INFLUENCE: usize = 0x233ddf4;
const MAX_LIBERTY_DESIRE_INFLUENCE: usize = 0x233dda8;
const EMBARGO_RIVALS_LIBERTY: usize = 0x233dd50;
const SUPPORT_LOYALISTS_LIBERTY: usize = 0x233dd54;
const SEND_OFFICERS_LIBERTY: usize = 0x233dd48;
const DIVERT_TRADE_LIBERTY: usize = 0x233dd4c;

/// An interaction's methods, by vtable offset: its name, (interaction, out
/// `std::string`), localized; its own conditions, (interaction, command,
/// reasons), with the reasons appended to a `std::string` or null; whether the
/// overlord may use it at all, (interaction, overlord's tag); and the bit of
/// a subject's interactions going on that is its, (interaction), 0 for one
/// that does not go on.
const NAME: usize = 0x10;
const CONDITIONS: usize = 0x28;
const FOR_OVERLORD: usize = 0x30;
const ONGOING: usize = 0x38;
/// The `subject` command's check of an interaction, (command, reasons): the
/// subject is the overlord's, its type allows the interaction, the command
/// stops it only while it goes on, then the interaction's own conditions.
const CHECK: GameFunction<2> = GameFunction::at(0xaf3e70);
/// Whether a subject type allows an interaction, (the type's interactions,
/// interaction); a subject's type is the game's own getter's
/// ([`functions::SUBJECT_TYPE`]).
const TYPE_ALLOWS: GameFunction<2> = GameFunction::at(0xb22910);
/// A country's overlord's valid byte, the tag's last; the subject's
/// interactions going on, a bit set of u32 words.
const OVERLORD_VALID: usize = country_fields::OVERLORD + tag::VALID / 8;
const ONGOING_BITS: usize = 0x78;
/// The subjects view's button that gives a colonial subject its
/// independence, offered with the interactions under this key.
const RELEASE_COLONY: &str = "release_colony";
/// `release_colony`'s check, (command): its two countries valid, and the
/// first's subject type one that may be released ([`CAN_RELEASE_AND_PLAY`]).
const RELEASE_CHECK: GameFunction<1> = GameFunction::at(0x2a2910);
/// `(country, text) -> bool`: whether the country may release a colony now,
/// as the button's tooltip asks it, writing why not into the `std::string`
/// text: only the multiplayer option against ruining a nation that lost a
/// war refuses it.
const MAY_RELEASE: GameFunction<2> = GameFunction::at(0x3ce0b0);
/// A subject type's `can_release_and_play`, a byte: the subjects view
/// offers releasing a subject of it.
const CAN_RELEASE_AND_PLAY: usize = 0x142;
/// What the player does releasing a colony, as its refusals say.
const RELEASE: &str = "release this colony";
/// The tokens `release_colony`'s writer writes the subject and the overlord
/// by.
const SUBJECT_TOKEN: u32 = 0x2992;
const OVERLORD_TOKEN: u32 = 0x2993;

/// Whether a subject type can send tribute (Mandate of Heaven DLC active and
/// `CSubjectType + 0x14e` `can_send_tribute` set): `(subject_type) -> bool`.
const CAN_SEND_TRIBUTE: GameFunction<1> = GameFunction::at(0xb225d0);
/// `CSubjectTribute` vtable used by `0x2bf050`, `0xb1b350`, `0xb1bcc0` and
/// `0xb1b280`.
const SUBJECT_TRIBUTE_VTABLE: usize = 0x1c7b340;
/// `CSubjectTribute::GetAmount(tribute, out_i32) -> out_i32`: estimated yearly
/// tribute in integer thousandths (`0` for `none` or insufficient base).
const TRIBUTE_AMOUNT: GameFunction<2> = GameFunction::at(0xb1b350);
/// `CSubjectTribute::IsBlocked(tribute, reasons_or_null) -> bool`: checks
/// zero-amount (for non-`none` when campaign started) and the 1-month
/// `0x35bf` cooldown on the subject, appending localized tooltip reasons when
/// `reasons_or_null != 0`.
const TRIBUTE_BLOCKED: GameFunction<2> = GameFunction::at(0xb1bcc0);
/// `CSubjectTribute::GetTypeName(tribute, out_std_string) -> out_std_string`:
/// localized tribute type name (`NOTHING`, `HINT_DUCATS_TITLE`, `ADM_POWER`,
/// `DIP_POWER`, `MIL_POWER`, `manpower`).
const TRIBUTE_TYPE_NAME: GameFunction<2> = GameFunction::at(0xb1b280);
/// `set_tribute_type` command vtable, check (`IsValid`, slot `+0x40`), and
/// command token (`0x35c0`).
const SET_TRIBUTE_VTABLE: usize = 0x1c53090;
const SET_TRIBUTE_CHECK_RVA: usize = 0x2bf050;
const SET_TRIBUTE_COMMAND_TOKEN: u32 = 0x35c0;
/// Current tribute type byte (`0..=5`, `6` unset) on `CCountry`.
const COUNTRY_TRIBUTE_TYPE: usize = 0x28a6;
/// Subject cooldown vector `{ token: u32, expiry: i32 }` begin/end on `CCountry`.
const COUNTRY_COOLDOWNS_BEGIN: usize = 0xeb8;
const COUNTRY_COOLDOWNS_END: usize = 0xec0;
/// Token for `tribute_type` (both the cooldown entry key and the command key).
const TRIBUTE_TYPE_TOKEN: u32 = 0x35bf;
/// Token for `subject_country` in `set_tribute_type`.
const SUBJECT_COUNTRY_TOKEN: u32 = 0x3018;
/// What the player does changing a subject's tribute type, as refusals say.
const SET_TRIBUTE: &str = "change this subject's tribute type";

/// Game enum byte (`0..=5`) stored at `CCountry + 0x28a6` and written by
/// `set_tribute_type`.
const fn tribute_code(kind: TributeType) -> u8 {
    match kind {
        TributeType::None => 0,
        TributeType::Cash => 1,
        TributeType::Adm => 2,
        TributeType::Dip => 3,
        TributeType::Mil => 4,
        TributeType::Manpower => 5,
    }
}

/// Maps a `CCountry + 0x28a6` byte (`0..=5`) to a [`TributeType`]; returns
/// `None` for the unset sentinel (`6`) or any unknown value.
const fn tribute_from_code(code: u8) -> Option<TributeType> {
    match code {
        0 => Some(TributeType::None),
        1 => Some(TributeType::Cash),
        2 => Some(TributeType::Adm),
        3 => Some(TributeType::Dip),
        4 => Some(TributeType::Mil),
        5 => Some(TributeType::Manpower),
        _ => None,
    }
}

/// Stack-constructed `CSubjectTribute` (0x20 bytes), matching `0x2bf050`.
#[repr(C)]
struct SubjectTribute {
    vtable: usize,
    kind: u32,
    _pad0: u32,
    subject: u64,
    tribute_type: u8,
    _pad1: [u8; 3],
    _neg: i32,
}

impl SubjectTribute {
    fn new(m: &Memory, subject: Tag, tribute_type: TributeType) -> Self {
        Self { vtable: m.at(SUBJECT_TRIBUTE_VTABLE), kind: 0x165, _pad0: 0, subject: subject.0, tribute_type: tribute_code(tribute_type), _pad1: [0; 3], _neg: -1000 }
    }
}

pub fn points() -> Vec<Point> {
    // Each interaction's class, and its object, as its initializer makes it.
    let mut points = vec![
        Point::keep(0x81ca2usize, "48 8d 05 d7 50 c6 01", "subject interaction placate_rulers").uses(&[0x1ce6d80]),
        Point::keep(0x81cb0usize, "48 89 05 81 35 f5 01", "subject interaction placate_rulers").uses(&[0x1fd5238]),
        Point::keep(0x81d52usize, "48 8d 05 d7 51 c6 01", "subject interaction knowledge_sharing").uses(&[0x1ce6f30]),
        Point::keep(0x81d60usize, "48 89 05 e1 34 f5 01", "subject interaction knowledge_sharing").uses(&[0x1fd5248]),
        Point::keep(0x81e02usize, "48 8d 05 97 50 c6 01", "subject interaction change_colonial_type").uses(&[0x1ce6ea0]),
        Point::keep(0x81e10usize, "48 89 05 41 34 f5 01", "subject interaction change_colonial_type").uses(&[0x1fd5258]),
        Point::keep(0x81eb2usize, "48 8d 05 2f 50 c6 01", "subject interaction upgrade_subject_type").uses(&[0x1ce6ee8]),
        Point::keep(0x81ec0usize, "48 89 05 a1 33 f5 01", "subject interaction upgrade_subject_type").uses(&[0x1fd5268]),
        Point::keep(0x81f62usize, "48 8d 05 ef 4e c6 01", "subject interaction embargo_rivals").uses(&[0x1ce6e58]),
        Point::keep(0x81f70usize, "48 89 05 01 33 f5 01", "subject interaction embargo_rivals").uses(&[0x1fd5278]),
        Point::keep(0x82012usize, "48 8d 05 af 4d c6 01", "subject interaction place_relative_on_throne").uses(&[0x1ce6dc8]),
        Point::keep(0x82020usize, "48 89 05 61 32 f5 01", "subject interaction place_relative_on_throne").uses(&[0x1fd5288]),
        Point::keep(0x820c2usize, "48 8d 05 47 4d c6 01", "subject interaction enforce_religion").uses(&[0x1ce6e10]),
        Point::keep(0x820d0usize, "48 89 05 c1 31 f5 01", "subject interaction enforce_religion").uses(&[0x1fd5298]),
        Point::keep(0x82172usize, "48 8d 05 7f 49 c6 01", "subject interaction scutage").uses(&[0x1ce6af8]),
        Point::keep(0x82180usize, "48 89 05 21 31 f5 01", "subject interaction scutage").uses(&[0x1fd52a8]),
        Point::keep(0x82222usize, "48 8d 05 17 49 c6 01", "subject interaction subsidize_armies").uses(&[0x1ce6b40]),
        Point::keep(0x82230usize, "48 89 05 81 30 f5 01", "subject interaction subsidize_armies").uses(&[0x1fd52b8]),
        Point::keep(0x822d2usize, "48 8d 05 8f 47 c6 01", "subject interaction enforce_culture").uses(&[0x1ce6a68]),
        Point::keep(0x822e0usize, "48 89 05 e1 2f f5 01", "subject interaction enforce_culture").uses(&[0x1fd52c8]),
        Point::keep(0x82382usize, "48 8d 05 27 47 c6 01", "subject interaction siphon_income").uses(&[0x1ce6ab0]),
        Point::keep(0x82390usize, "48 89 05 41 2f f5 01", "subject interaction siphon_income").uses(&[0x1fd52d8]),
        Point::keep(0x82432usize, "48 8d 05 e7 45 c6 01", "subject interaction seize_court_resources").uses(&[0x1ce6a20]),
        Point::keep(0x82440usize, "48 89 05 a1 2e f5 01", "subject interaction seize_court_resources").uses(&[0x1fd52e8]),
        Point::keep(0x824e2usize, "48 8d 05 a7 44 c6 01", "subject interaction request_extra_levies").uses(&[0x1ce6990]),
        Point::keep(0x824f0usize, "48 89 05 01 2e f5 01", "subject interaction request_extra_levies").uses(&[0x1fd52f8]),
        Point::keep(0x82592usize, "48 8d 05 3f 44 c6 01", "subject interaction grant_administrative_autonomy").uses(&[0x1ce69d8]),
        Point::keep(0x825a0usize, "48 89 05 61 2d f5 01", "subject interaction grant_administrative_autonomy").uses(&[0x1fd5308]),
        Point::keep(0x82642usize, "48 8d 05 5f 46 c6 01", "subject interaction support_loyalists").uses(&[0x1ce6ca8]),
        Point::keep(0x82650usize, "48 89 05 c1 2c f5 01", "subject interaction support_loyalists").uses(&[0x1fd5318]),
        Point::keep(0x826f2usize, "48 8d 05 f7 45 c6 01", "subject interaction send_officers").uses(&[0x1ce6cf0]),
        Point::keep(0x82700usize, "48 89 05 21 2c f5 01", "subject interaction send_officers").uses(&[0x1fd5328]),
        Point::keep(0x827a2usize, "48 8d 05 b7 44 c6 01", "subject interaction divert_trade").uses(&[0x1ce6c60]),
        Point::keep(0x827b0usize, "48 89 05 81 2b f5 01", "subject interaction divert_trade").uses(&[0x1fd5338]),
        Point::keep(0x82852usize, "48 8d 05 77 43 c6 01", "subject interaction fortify_march").uses(&[0x1ce6bd0]),
        Point::keep(0x82860usize, "48 89 05 e1 2a f5 01", "subject interaction fortify_march").uses(&[0x1fd5348]),
        Point::keep(0x82902usize, "48 8d 05 0f 43 c6 01", "subject interaction seize_territory").uses(&[0x1ce6c18]),
        Point::keep(0x82910usize, "48 89 05 41 2a f5 01", "subject interaction seize_territory").uses(&[0x1fd5358]),
        Point::keep(0x829b2usize, "48 8d 05 cf 41 c6 01", "subject interaction start_colonial_war").uses(&[0x1ce6b88]),
        Point::keep(0x829c0usize, "48 89 05 a1 29 f5 01", "subject interaction start_colonial_war").uses(&[0x1fd5368]),
        Point::keep(0x82a62usize, "48 8d 05 af 3b c6 01", "subject interaction replace_governor").uses(&[0x1ce6618]),
        Point::keep(0x82a70usize, "48 89 05 01 29 f5 01", "subject interaction replace_governor").uses(&[0x1fd5378]),
        Point::keep(0x82b12usize, "48 8d 05 6f 3a c6 01", "subject interaction grant_province").uses(&[0x1ce6588]),
        Point::keep(0x82b20usize, "48 89 05 91 29 f5 01", "subject interaction grant_province").uses(&[0x1fd54b8]),
        Point::keep(0x82bc2usize, "48 8d 05 07 3a c6 01", "subject interaction grant_core_claim").uses(&[0x1ce65d0]),
        Point::keep(0x82bd0usize, "48 89 05 d1 28 f5 01", "subject interaction grant_core_claim").uses(&[0x1fd54a8]),
        Point::keep(0x82c72usize, "48 8d 05 7f 38 c6 01", "subject interaction sacrifice_ruler").uses(&[0x1ce64f8]),
        Point::keep(0x82c80usize, "48 89 05 11 28 f5 01", "subject interaction sacrifice_ruler").uses(&[0x1fd5498]),
        Point::keep(0x82d22usize, "48 8d 05 17 38 c6 01", "subject interaction sacrifice_heir").uses(&[0x1ce6540]),
        Point::keep(0x82d30usize, "48 89 05 51 27 f5 01", "subject interaction sacrifice_heir").uses(&[0x1fd5488]),
        Point::keep(0x82dd2usize, "48 8d 05 8f 36 c6 01", "subject interaction increase_tariffs").uses(&[0x1ce6468]),
        Point::keep(0x82de0usize, "48 89 05 a1 25 f5 01", "subject interaction increase_tariffs").uses(&[0x1fd5388]),
        Point::keep(0x82e82usize, "48 8d 05 27 36 c6 01", "subject interaction decrease_tariffs").uses(&[0x1ce64b0]),
        Point::keep(0x82e90usize, "48 89 05 01 25 f5 01", "subject interaction decrease_tariffs").uses(&[0x1fd5398]),
        Point::keep(0x82f32usize, "48 8d 05 c7 39 c6 01", "subject interaction customize_subject").uses(&[0x1ce6900]),
        Point::keep(0x82f40usize, "48 89 05 61 24 f5 01", "subject interaction customize_subject").uses(&[0x1fd53a8]),
        Point::keep(0x82fe2usize, "48 8d 05 5f 39 c6 01", "subject interaction takeondebt").uses(&[0x1ce6948]),
        Point::keep(0x82ff0usize, "48 89 05 c1 23 f5 01", "subject interaction takeondebt").uses(&[0x1fd53b8]),
        Point::keep(0x83092usize, "48 8d 05 d7 37 c6 01", "subject interaction bestow_gifts").uses(&[0x1ce6870]),
        Point::keep(0x830a0usize, "48 89 05 21 23 f5 01", "subject interaction bestow_gifts").uses(&[0x1fd53c8]),
        Point::keep(0x83142usize, "48 8d 05 6f 37 c6 01", "subject interaction send_additional_troops").uses(&[0x1ce68b8]),
        Point::keep(0x83150usize, "48 89 05 81 22 f5 01", "subject interaction send_additional_troops").uses(&[0x1fd53d8]),
        Point::keep(0x831f2usize, "48 8d 05 9f 35 c6 01", "subject interaction demand_artifacts").uses(&[0x1ce6798]),
        Point::keep(0x83200usize, "48 89 05 e1 21 f5 01", "subject interaction demand_artifacts").uses(&[0x1fd53e8]),
        Point::keep(0x832a2usize, "48 8d 05 37 35 c6 01", "subject interaction demand_additional_tribute").uses(&[0x1ce67e0]),
        Point::keep(0x832b0usize, "48 89 05 41 21 f5 01", "subject interaction demand_additional_tribute").uses(&[0x1fd53f8]),
        Point::keep(0x83352usize, "48 8d 05 cf 34 c6 01", "subject interaction force_seppuku").uses(&[0x1ce6828]),
        Point::keep(0x83360usize, "48 89 05 a1 20 f5 01", "subject interaction force_seppuku").uses(&[0x1fd5408]),
        Point::keep(0x83402usize, "48 8d 05 ff 32 c6 01", "subject interaction return_land").uses(&[0x1ce6708]),
        Point::keep(0x83410usize, "48 89 05 01 20 f5 01", "subject interaction return_land").uses(&[0x1fd5418]),
        Point::keep(0x834b2usize, "48 8d 05 97 32 c6 01", "subject interaction contribute_to_capital").uses(&[0x1ce6750]),
        Point::keep(0x834c0usize, "48 89 05 61 1f f5 01", "subject interaction contribute_to_capital").uses(&[0x1fd5428]),
        Point::keep(0x83562usize, "48 8d 05 6f 2e c6 01", "subject interaction conscript_general").uses(&[0x1ce63d8]),
        Point::keep(0x83570usize, "48 89 05 c1 1e f5 01", "subject interaction conscript_general").uses(&[0x1fd5438]),
        Point::keep(0x83612usize, "48 8d 05 07 2e c6 01", "subject interaction force_isolation").uses(&[0x1ce6420]),
        Point::keep(0x83620usize, "48 89 05 21 1e f5 01", "subject interaction force_isolation").uses(&[0x1fd5448]),
        Point::keep(0x836c2usize, "48 8d 05 c7 2c c6 01", "subject interaction press_sailors").uses(&[0x1ce6390]),
        Point::keep(0x836d0usize, "48 89 05 81 1d f5 01", "subject interaction press_sailors").uses(&[0x1fd5458]),
        Point::keep(0x83772usize, "48 8d 05 cf 2b c6 01", "subject interaction allow_settlement_growth").uses(&[0x1ce6348]),
        Point::keep(0x83780usize, "48 89 05 e1 1c f5 01", "subject interaction allow_settlement_growth").uses(&[0x1fd5468]),
        Point::keep(0x83822usize, "48 8d 05 d7 2a c6 01", "subject interaction block_settlement_growth").uses(&[0x1ce6300]),
        Point::keep(0x83830usize, "48 89 05 41 1c f5 01", "subject interaction block_settlement_growth").uses(&[0x1fd5478]),
    ];
    points.extend([
        Point::keep(CHECK, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 4c 8b 99 98 00 00 00", "subject interaction check"),
        // The check: the subject's type allows it, then the bit of the
        // interactions going on, then the interaction's own conditions.
        Point::keep(0xaf3ee6usize, "48 8b cf e8 02 3b 8e ff 48 85 c0 74 6d 49 8b d3 48 8b c8 e8 12 ea 02 00", "subject interaction type"),
        Point::keep(0xaf3f02usize, "49 8b 03 49 8b cb ff 50 38 85 c0 74 2e 80 bf f7 18 00 00 00", "subject interaction going on")
            .uses(&[ONGOING, OVERLORD_VALID]),
        Point::keep(0xaf3f2busize, "8b 44 97 78", "subject interactions going on").uses(&[ONGOING_BITS]),
        Point::keep(0xaf3f4ausize, "48 8b 01", "subject interaction conditions"),
        Point::keep(0xaf3f5cusize, "48 ff 60 28", "subject interaction conditions call").uses(&[CONDITIONS]),
        Point::keep(0xaf3e35usize, "48 8b 01 48 8b 53 50 ff 50 30", "subject interaction for the overlord").uses(&[FOR_OVERLORD]),
        Point::keep(TYPE_ALLOWS, "44 0f b6 42 08 4c 8b c9", "subject type allows"),
        // The interaction's name, as its class's own method writes it.
        Point::keep(0xaf9dc0usize, "40 53 48 83 ec 20 48 8b da 45 33 c9 48 8b cb 48 8d", "subject interaction name"),
        Point::method(0x1ce6dc8, NAME, 0xaf9dc0, "subject interaction name"),
        // The command writes the interaction's number, the object's `+8`.
        Point::keep(0xaf3c58usize, "48 8b 87 98 00 00 00 48 85 c0 74 11 44 8b 40 08 ba db 31 00 00", "subject command interaction"),
        // Releasing a colony: the command's check reads the subject type's
        // byte, the button's tooltip asks the multiplayer option, and the
        // command writes its two countries by these tokens.
        Point::keep(RELEASE_CHECK, "48 83 ec 28 4c 8b 49 50 4c 8b d1", "release colony check"),
        Point::keep(0x2a2952usize, "80 b8 42 01 00 00 00", "subject type can_release_and_play").uses(&[CAN_RELEASE_AND_PLAY]),
        Point::keep(MAY_RELEASE, "48 89 5c 24 10 48 89 74 24 20 55 57 41 54 41 56 41 57", "may release a colony"),
        Point::keep(0x2a1b69usize, "ba 92 29 00 00", "release colony command's subject").uses(&[SUBJECT_TOKEN as usize]),
        Point::keep(0x2a1c0ausize, "ba 93 29 00 00", "release colony command's overlord").uses(&[OVERLORD_TOKEN as usize]),
        // Subject liberty desire calculation, bounds, disloyalty threshold,
        // per-source influence clamp and the four single-define ongoing
        // subject interactions read directly inside `0x3ca1a0`.
        Point::keep(LIBERTY_DESIRE, "4c 89 4c 24 20 4c 89 44 24 18 48 89 54 24 10 48 89 4c 24 08 55 53 56 57", "subject liberty desire"),
        Point::keep(0x3cd790usize, "41 8b 08 44 8b 05 5a 06 f7 01 8b 05 08 06 f7 01", "liberty desire influence clamp")
            .uses(&[MIN_LIBERTY_DESIRE_INFLUENCE, MAX_LIBERTY_DESIRE_INFLUENCE]),
        Point::keep(0x4a7ab4usize, "4c 8d 05 35 60 e9 01", "HIGH_LIBERTY_DESIRE define").uses(&[HIGH_LIBERTY_DESIRE]),
        Point::keep(0x4acddfusize, "4c 8d 05 be 0f e9 01", "MIN_LIBERTY_DESIRE define").uses(&[MIN_LIBERTY_DESIRE]),
        Point::keep(0x4ace6cusize, "4c 8d 05 59 0d e9 01", "MAX_LIBERTY_DESIRE define").uses(&[MAX_LIBERTY_DESIRE]),
        Point::keep(0x3ccd83usize, "8b 05 c7 0f f7 01 89 44 24 40 4c 8d 44 24 40 48 8d 54 24 48 e8 f4 09 00 00", "embargo_rivals liberty desire")
            .uses(&[EMBARGO_RIVALS_LIBERTY]),
        Point::keep(0x3cce7eusize, "8b 05 d0 0e f7 01 89 44 24 40 4c 8d 44 24 40 48 8d 54 24 48 e8 f9 08 00 00", "support_loyalists liberty desire")
            .uses(&[SUPPORT_LOYALISTS_LIBERTY]),
        Point::keep(0x3ccf77usize, "8b 05 cb 0d f7 01 89 44 24 40 4c 8d 44 24 40 48 8d 54 24 48 e8 00 08 00 00", "send_officers liberty desire")
            .uses(&[SEND_OFFICERS_LIBERTY]),
        Point::keep(0x3cd070usize, "8b 05 d6 0c f7 01 89 44 24 40 4c 8d 44 24 40 48 8d 54 24 48 e8 07 07 00 00", "divert_trade liberty desire")
            .uses(&[DIVERT_TRADE_LIBERTY]),
        // Tributary tribute type: capability check, CSubjectTribute amount /
        // UI block check / localized type name, subject storage and cooldown
        // vector, and the `set_tribute_type` command check and writer tokens.
        Point::keep(CAN_SEND_TRIBUTE, "40 57 48 83 ec 20 80 3d 4f d9 81 01 00 48 8b f9", "subject type can send tribute"),
        Point::keep(TRIBUTE_AMOUNT, "40 53 48 83 ec 20 48 8b da 33 c0 89 02 44 0f b6 49 18", "tribute yearly amount"),
        Point::keep(TRIBUTE_BLOCKED, "4c 8b dc 49 89 5b 10 49 89 6b 20 56 57 41 56 48 83 ec 60", "tribute UI block and reasons"),
        Point::keep(TRIBUTE_TYPE_NAME, "48 89 54 24 10 53 48 83 ec 50 48 8b da 33 d2 89 54 24 20 0f b6 41 18", "tribute type localized name"),
        Point::method(SET_TRIBUTE_VTABLE, 0x40, SET_TRIBUTE_CHECK_RVA, "set_tribute_type command check slot"),
        Point::keep(SET_TRIBUTE_CHECK_RVA, "40 53 48 83 ec 40 80 79 57 00 48 8b d9 0f 84 90 00 00 00", "set_tribute_type command check"),
        Point::keep(0x2bf081usize, "83 b9 44 13 00 00 00 75 06 80 79 26 07 75 63", "set_tribute_type subject exists")
            .uses(&[country_fields::OWNED_COUNT, tag::REBELS as usize]),
        Point::keep(0x2bee10usize, "b8 c0 35 00 00 c3", "set_tribute_type command token").uses(&[SET_TRIBUTE_COMMAND_TOKEN as usize]),
        Point::keep(
            0x2bf0a6usize,
            "48 8d 05 93 c2 9b 01 c7 44 24 28 65 01 00 00 48 89 44 24 20 48 8b 43 50 48 89 44 24 30 0f b6 43 58 88 44 24 38 c7 44 24 3c 18 fc ff ff",
            "CSubjectTribute layout",
        )
        .uses(&[SUBJECT_TRIBUTE_VTABLE]),
        Point::keep(0x2be387usize, "0f b6 41 58 41 88 86 a6 28 00 00", "country tribute_type field").uses(&[COUNTRY_TRIBUTE_TYPE]),
        Point::keep(
            0xb1be30usize,
            "4c 8b 86 c0 0e 00 00 48 8b 8e b8 0e 00 00 66 90 49 3b c8 74 7a 81 39 bf 35 00 00 75 07 8b 51 04 3b d0 7f 06",
            "country tribute cooldown vector",
        )
        .uses(&[COUNTRY_COOLDOWNS_END, COUNTRY_COOLDOWNS_BEGIN, TRIBUTE_TYPE_TOKEN as usize]),
        Point::keep(0x2bee3dusize, "0f b6 5f 58 ba bf 35 00 00", "set_tribute_type tribute_type token").uses(&[TRIBUTE_TYPE_TOKEN as usize]),
        Point::keep(0x2bee87usize, "ba 18 30 00 00", "set_tribute_type subject_country token").uses(&[SUBJECT_COUNTRY_TOKEN as usize]),
    ]);
    points
}

/// Matches the game's clamp order (`min` wins when `min > max`) without panicking.
fn clamp_i32(value: i32, min: i32, max: i32) -> i32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// Live liberty desire of one of the player's subjects, computed through the
/// game's own `0x3ca1a0` and clamped with its `MIN_LIBERTY_DESIRE`,
/// `MAX_LIBERTY_DESIRE` and `HIGH_LIBERTY_DESIRE` defines.
pub fn liberty_desire(Session { m, ctx, .. }: Session, args::LibertyDesire { subject }: args::LibertyDesire) -> GResult<SubjectLibertyDesire> {
    let subject = countries::named(m, &ctx, subject)?;
    let country = subject_of(m, &ctx, subject)?;
    let values = modifiers::values(m, country.addr())?;
    let mut raw = 0i32;
    let out = &mut raw as *mut i32 as usize;
    if LIBERTY_DESIRE.call(m, [country.addr(), out, values, 0, 0, 0])? != out {
        return Err("liberty desire getter returned an unexpected pointer".to_string().into());
    }
    let min = m.i32(m.at(MIN_LIBERTY_DESIRE))?;
    let max = m.i32(m.at(MAX_LIBERTY_DESIRE))?;
    let disloyal_at = m.i32(m.at(HIGH_LIBERTY_DESIRE))?;
    let liberty_desire = clamp_i32(raw, min, max);
    Ok(SubjectLibertyDesire { liberty_desire, raw, disloyal_at, disloyal: liberty_desire >= disloyal_at })
}

/// The immediate change to a subject's raw liberty desire if `i` is toggled
/// now (negative when cancelling an active interaction), matching `0x3ca1a0`.
fn liberty_desire_change(m: &Memory, i: &Interaction, active: bool) -> GResult<Option<i32>> {
    let Some(define) = i.liberty_desire_define else {
        return Ok(None);
    };
    let min = m.i32(m.at(MIN_LIBERTY_DESIRE_INFLUENCE))?;
    let max = m.i32(m.at(MAX_LIBERTY_DESIRE_INFLUENCE))?;
    let effect = clamp_i32(m.i32(m.at(define))?, min, max);
    Ok(Some(if active { effect.saturating_neg() } else { effect }))
}

/// The interactions the game has for the player toward `subject`: those
/// the player's country may use at all and the subject's type allows.
pub fn options(Session { m, ctx, .. }: Session, args::Options { subject }: args::Options) -> GResult<Vec<Listed>> {
    let subject = countries::named(m, &ctx, subject)?;
    let country = subject_of(m, &ctx, subject)?;
    let mut listed = Vec::new();
    for i in INTERACTIONS {
        let object = object(m, i)?;
        if !offered(m, &ctx, country, object)? {
            continue;
        }
        let active = ongoing(m, country, object)?;
        let text = command(&ctx, subject, i, active, None, None);
        let (can, reasons) = judge(&text)?;
        let name = game_text::plain(&game_string::written(m, |s| m.call(m.vslot(object, NAME)?, &[object, s]))?.1).trim().to_string();
        let choice = if can { Choice::can(Vec::new()) } else { Choice::cannot(reasons, Vec::new()) };
        let liberty_desire_change = liberty_desire_change(m, i, active)?;
        listed.push(Listed { interaction: i.key.into(), name, active, liberty_desire_change, choice });
    }
    if let Some(choice) = release_choice(m, &ctx, subject, country)? {
        let name = super::content::name(m, "SUBJECT_RELEASE_COLONY")?;
        listed.push(Listed { interaction: RELEASE_COLONY.into(), name, active: false, liberty_desire_change: None, choice });
    }
    Ok(listed)
}

/// The command releasing a colony: the subject, then its overlord, each
/// under the key the command's writer writes it by, named by the game's own
/// token table.
fn release_command(m: &Memory, ctx: &Ctx, subject: Tag) -> GResult<String> {
    let key = |token| commands::type_name(m, token).ok_or_else(|| format!("no token {token:#x}"));
    let (first, second) = (key(SUBJECT_TOKEN)?, key(OVERLORD_TOKEN)?);
    Ok(release_written(&first, &second, subject, ctx.player))
}

fn release_written(first: &str, second: &str, subject: Tag, overlord: Tag) -> String {
    write("release_colony", Block::new().tag(first, subject.letters()).tag(second, overlord.letters()))
}

/// Whether the player can release `subject`, the country at `country`, as
/// the view's button lets it; none when its subject type is not one the
/// view offers to release.
fn release_choice(m: &Memory, ctx: &Ctx, subject: Tag, country: Country) -> GResult<Option<Choice>> {
    let kind = functions::SUBJECT_TYPE.call(m, [country.addr()])?;
    if kind == 0 || m.u8(kind + CAN_RELEASE_AND_PLAY)? == 0 {
        return Ok(None);
    }
    let (may, reasons) = super::content::checked(m, |text| Ok(MAY_RELEASE.call(m, [ctx.country.addr(), text])?))?;
    if !may {
        return Ok(Some(Choice::cannot(reasons, Vec::new())));
    }
    let allowed = commands::with_command(&release_command(m, ctx, subject)?, |m, command| Ok(RELEASE_CHECK.call(m, [command])? as u8 != 0));
    match allowed.map_err(|refused| action::refused(refused, RELEASE))? {
        true => Ok(Some(Choice::can(Vec::new()))),
        false => Ok(Some(Choice::cannot(Vec::new(), Vec::new()))),
    }
}

/// Carries out `interaction` with `subject`, or stops it while it goes on, as
/// the subjects view's button does: [`Status::InvalidArgument`] for a key the
/// game has no interaction for; [`Status::Rejected`] when the player's
/// country may not use it, the subject's type does not allow it, or its
/// conditions do not hold, with the reasons. `province` is the one the
/// interaction's window has the player pick, written as the command's `index`.
pub fn interact(Session { m, ctx, commands, .. }: Session, args::Interact { subject, interaction, third_party, province }: args::Interact) -> GResult<()> {
    let subject = countries::named(m, &ctx, subject)?;
    let third_party = third_party.map(|third| countries::named(m, &ctx, third)).transpose()?;
    let province = province.map(|ProvinceId(id)| id);
    let country = subject_of(m, &ctx, subject)?;
    if interaction == RELEASE_COLONY {
        let Some(choice) = release_choice(m, &ctx, subject, country)? else {
            return fail(Status::Rejected, format!("the game does not offer releasing {} as a free nation", letters(subject)));
        };
        return action::carry_out(commands, &choice, RELEASE, || release_command(m, &ctx, subject));
    }
    let Some(i) = INTERACTIONS.iter().find(|i| i.key == interaction) else {
        return fail(Status::InvalidArgument, format!("the game has no subject interaction {interaction}; subject.options lists them"));
    };
    if let Some(id) = province {
        if id == 0 {
            return Err(eu4_harmony_remote::checks::provinces::not_found(0).into());
        }
        with_state(|s| s.geography.province_address(m, &ctx, id))?;
    }
    let object = object(m, i)?;
    if !offered(m, &ctx, country, object)? {
        return fail(Status::Rejected, format!("the game does not offer {interaction} toward {}", letters(subject)));
    }
    let text = command(&ctx, subject, i, ongoing(m, country, object)?, third_party, province);
    let (can, reasons) = judge(&text)?;
    if !can {
        return Err(action::not_allowed(USE, &reasons));
    }
    action::post(commands, &text, USE)
}

/// What the player does with an interaction, as its refusals say.
const USE: &str = "use this interaction";

/// The country of `subject`, one of the player's subjects.
fn subject_of(m: &Memory, ctx: &Ctx, subject: Tag) -> GResult<Country> {
    let at = country(m, ctx, subject)?;
    let overlord = at.overlord(m)?;
    if !overlord.valid() || overlord.index() != ctx.player.index() {
        return fail(Status::Rejected, format!("{} is not a subject of the player's", letters(subject)));
    }
    Ok(at)
}

/// The interaction's object, checked by its class.
fn object(m: &Memory, i: &Interaction) -> GResult<usize> {
    let object = m.at(i.object);
    if m.ptr(object)? != m.at(i.class) || m.u32(object + 8)? != i.token {
        return Err(format!("the subject interaction {} is not where it was", i.key).into());
    }
    Ok(object)
}

/// Whether the view offers the interaction: the player's country may use it
/// and the subject's type allows it.
fn offered(m: &Memory, ctx: &Ctx, subject: Country, object: usize) -> GResult<bool> {
    if m.call(m.vslot(object, FOR_OVERLORD)?, &[object, ctx.player.0 as usize])? as u8 == 0 {
        return Ok(false);
    }
    let kind = functions::SUBJECT_TYPE.call(m, [subject.addr()])?;
    Ok(kind != 0 && TYPE_ALLOWS.call(m, [kind, object])? as u8 != 0)
}

/// Whether the interaction goes on with the subject, as the check reads it.
fn ongoing(m: &Memory, subject: Country, object: usize) -> GResult<bool> {
    let bit = m.call(m.vslot(object, ONGOING)?, &[object])? as i32;
    if bit <= 0 {
        return Ok(false);
    }
    let word = subject.read_at::<u32>(m, ONGOING_BITS + (bit as usize >> 5) * 4)?;
    Ok(word >> (bit & 31) & 1 == 1)
}

/// The `subject` command that carries out the interaction, or stops it; the
/// province, when there is one, is its `index`.
fn command(ctx: &Ctx, subject: Tag, i: &Interaction, stop: bool, third_party: Option<Tag>, province: Option<u32>) -> String {
    let mut block = Block::new().tag("overlord", ctx.player.letters()).tag("subject", subject.letters());
    if let Some(third) = third_party {
        block = block.tag("third_party", third.letters());
    }
    if stop {
        block = block.word("cancel", "yes");
    }
    block = block.word("interaction", i.token);
    if let Some(province) = province {
        block = block.word("index", province);
    }
    commands::write("subject", block)
}

/// Whether the command's check of the interaction lets the player, and its
/// reasons when not, as the view's tooltip gives them.
fn judge(text: &str) -> GResult<(bool, Vec<String>)> {
    let judged = commands::with_command(text, |m, command| {
        if CHECK.call(m, [command, 0])? as u8 != 0 {
            return Ok((true, Vec::new()));
        }
        let said = game_string::written(m, |s| CHECK.call(m, [command, s]))?.1;
        Ok((false, super::diplomacy::reasons_said(&said)))
    });
    judged.map_err(|refused| action::refused(refused, USE))
}

fn letters(tag: Tag) -> String {
    String::from_utf8_lossy(&tag.letters()).into_owned()
}

/// Plain Unicode reason lines from `0xb1bcc0` (preserving both bulleted
/// lines like `ZERO_TRIBUTE`/`CHANGE_TRIBUTE_COOLDOWN` and unbulleted follow-up
/// lines like `TRIBUTE_NOT_ENOUGH_DEV`).
///
/// `0x14bb940` prefixes bulleted reasons with `§R- ` even when `0xb1b520`
/// (`TRIBUTE_NOT_ENOUGH_DEV`) omitted a trailing newline, so we split on that
/// color-coded bullet marker before stripping `§` codes and then strip bullets
/// with [`super::unbulleted`].
fn tribute_reason_lines(text: &[u8]) -> Vec<String> {
    let decoded = game_text::to_utf8(text).replace("§R- ", "\n§R- ").replace("§R－", "\n§R－");
    game_text::plain(&game_text::from_str(&decoded))
        .lines()
        .map(|line| super::unbulleted(line).trim_end())
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether `subject`'s country exists (`OWNED_COUNT != 0` or special tag 7, as
/// `0x2bf050` and `0xf59660` require) and its subject type supports tribute
/// under the active DLCs.
fn can_send_tribute(m: &Memory, subject: Tag, country: Country) -> GResult<bool> {
    if country.owned_count(m)? == 0 && subject.kind() != tag::REBELS {
        return Ok(false);
    }
    let kind = functions::SUBJECT_TYPE.call(m, [country.addr()])?;
    Ok(kind != 0 && CAN_SEND_TRIBUTE.call(m, [kind])? as u8 != 0)
}

/// Active one-month tribute change cooldown expiry date on `country`, if any,
/// scanning past expired `0x35bf` entries to match `0xb1bcc0` and `0xf59660`.
fn tribute_cooldown_until(m: &Memory, country: Country, today: i32) -> GResult<Option<Date>> {
    const MAX_COOLDOWN_ENTRIES: usize = 4096;
    let begin = country.read_at::<usize>(m, COUNTRY_COOLDOWNS_BEGIN)?;
    let end = country.read_at::<usize>(m, COUNTRY_COOLDOWNS_END)?;
    if begin == 0 && end == 0 {
        return Ok(None);
    }
    if begin == 0 {
        return Err("null cooldown vector with non-null end".to_string().into());
    }
    let count = eu4_harmony_core_native::containers::span(begin, end, 8, MAX_COOLDOWN_ENTRIES)?;
    for idx in 0..count {
        let entry = begin + idx * 8;
        if m.u32(entry)? == TRIBUTE_TYPE_TOKEN {
            let expiry = m.i32(entry + 4)?;
            if expiry > today {
                return Ok(Some(Date(expiry)));
            }
        }
    }
    Ok(None)
}

/// Computes estimated yearly tribute amount (integer thousandths) and UI
/// availability/reasons for switching `subject` to `kind`.
fn evaluate_tribute_choice(m: &Memory, tribute: &SubjectTribute, kind: TributeType, active: bool) -> GResult<(i32, Choice)> {
    let tribute_ptr = tribute as *const SubjectTribute as usize;
    let mut amount = 0i32;
    let out = &mut amount as *mut i32 as usize;
    if TRIBUTE_AMOUNT.call(m, [tribute_ptr, out])? != out {
        return Err("tribute amount getter returned an unexpected pointer".to_string().into());
    }
    if active {
        return Ok((amount, Choice::cannot(Vec::new(), Vec::new())));
    }
    let ui_blocked = TRIBUTE_BLOCKED.call(m, [tribute_ptr, 0])? as u8 != 0;
    let zero_blocked = kind != TributeType::None && amount < 1;
    if !ui_blocked && !zero_blocked {
        return Ok((amount, Choice::can(Vec::new())));
    }
    let mut reasons = if ui_blocked {
        let said = game_string::written(m, |s| TRIBUTE_BLOCKED.call(m, [tribute_ptr, s]))?.1;
        tribute_reason_lines(&said)
    } else {
        Vec::new()
    };
    if zero_blocked && reasons.is_empty() {
        let fallback = super::content::name(m, "ZERO_TRIBUTE").unwrap_or_else(|_| "Amount too small".into());
        if !fallback.is_empty() {
            reasons.push(fallback);
        }
    }
    Ok((amount, Choice::cannot(reasons, Vec::new())))
}

/// Written form of `set_tribute_type`, matching `0x2bee20`.
fn set_tribute_written(subject: Tag, tribute_type: TributeType) -> String {
    write("set_tribute_type", Block::new().word("tribute_type", tribute_code(tribute_type)).tag("subject_country", subject.letters()))
}

/// Tribute state and available tribute types for one of the player's subjects.
pub fn tribute_options(Session { m, ctx, .. }: Session, args::TributeOptions { subject }: args::TributeOptions) -> GResult<SubjectTributeOptions> {
    let subject = countries::named(m, &ctx, subject)?;
    let country = subject_of(m, &ctx, subject)?;
    if !can_send_tribute(m, subject, country)? {
        return Ok(SubjectTributeOptions { can_send_tribute: false, current: None, cooldown_until: None, options: Vec::new() });
    }
    let current = tribute_from_code(country.read_at::<u8>(m, COUNTRY_TRIBUTE_TYPE)?);
    let cooldown_until = tribute_cooldown_until(m, country, ctx.date)?;
    let mut options = Vec::with_capacity(TributeType::ALL.len());
    for kind in TributeType::ALL {
        let active = current == Some(kind);
        let tribute = SubjectTribute::new(m, subject, kind);
        let (amount, choice) = evaluate_tribute_choice(m, &tribute, kind, active)?;
        let tribute_ptr = &tribute as *const SubjectTribute as usize;
        let name = game_text::plain(&game_string::written(m, |s| TRIBUTE_TYPE_NAME.call(m, [tribute_ptr, s]))?.1).trim().to_string();
        options.push(SubjectTributeOption { tribute_type: kind, name, active, amount, choice });
    }
    Ok(SubjectTributeOptions { can_send_tribute: true, current, cooldown_until, options })
}

/// Changes the tribute type demanded from one of the player's tributary
/// subjects, enforcing the subjects view's checks (including the 1-month
/// cooldown) before posting `set_tribute_type` (whose own check `0x2bf050`
/// also runs inside the command layer).
pub fn set_tribute(Session { m, ctx, commands, .. }: Session, args::SetTribute { subject, tribute_type }: args::SetTribute) -> GResult<()> {
    let subject = countries::named(m, &ctx, subject)?;
    let country = subject_of(m, &ctx, subject)?;
    if !can_send_tribute(m, subject, country)? {
        return fail(Status::Rejected, format!("{} cannot send tribute", letters(subject)));
    }
    let current = tribute_from_code(country.read_at::<u8>(m, COUNTRY_TRIBUTE_TYPE)?);
    if current == Some(tribute_type) {
        let msg = if tribute_type == TributeType::None {
            format!("{} already sends no tribute", letters(subject))
        } else {
            format!("{} already pays {} tribute", letters(subject), tribute_type.as_str())
        };
        return fail(Status::Rejected, msg);
    }
    let tribute = SubjectTribute::new(m, subject, tribute_type);
    let (_, choice) = evaluate_tribute_choice(m, &tribute, tribute_type, false)?;
    action::carry_out(commands, &choice, SET_TRIBUTE, || Ok(set_tribute_written(subject, tribute_type)))
}

crate::catalogue::bind! {
    eu4_harmony_remote::subjects: SubjectRequest => SubjectAnswer;
    LibertyDesire => liberty_desire;
    Options => options;
    Interact => interact;
    TributeOptions => tribute_options;
    SetTribute => set_tribute;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_game::buffers::game_tag;

    #[test]
    fn releasing_a_colony_names_the_subject_then_its_overlord_by_the_tokens_names() {
        assert_eq!(release_written("from", "to", game_tag(b"C08", 2), game_tag(b"POR", 1)), r#"release_colony={ from="C08" to="POR" }"#);
    }

    #[test]
    fn the_command_names_both_countries_and_the_interaction_s_number() {
        let ctx = Ctx {
            world: crate::game::NativeWorld::new(eu4_harmony_core_native::layout::DUMMY_ADDR),
            date: 0,
            player: game_tag(b"TUR", 1),
            country: Country::new(eu4_harmony_core_native::layout::DUMMY_ADDR),
            countries: crate::game::CountryTable::new(eu4_harmony_core_native::layout::DUMMY_ADDR),
        };
        let scutage = INTERACTIONS.iter().find(|i| i.key == "scutage").unwrap();
        assert_eq!(command(&ctx, game_tag(b"SER", 2), scutage, false, None, None), "subject={ overlord=\"TUR\" subject=\"SER\" interaction=12767 }");
        assert_eq!(
            command(&ctx, game_tag(b"SER", 2), scutage, true, Some(game_tag(b"BYZ", 3)), None),
            "subject={ overlord=\"TUR\" subject=\"SER\" third_party=\"BYZ\" cancel=yes interaction=12767 }"
        );
        let grant = INTERACTIONS.iter().find(|i| i.key == "grant_province").unwrap();
        assert_eq!(
            command(&ctx, game_tag(b"SER", 2), grant, false, None, Some(149)),
            format!("subject={{ overlord=\"TUR\" subject=\"SER\" interaction={} index=149 }}", grant.token)
        );
    }

    mod through_the_layer {
        use crate::game::As;
        use super::super::*;
        use crate::fake_game::buffers::{game_tag, tur, wal};
        use eu4_harmony_remote::CountryTag;

        use crate::game::{
            buffers::{self, Image, Object},
            commands::record,
            Caller, Fail,
        };

        extern "C" fn not_for_the_overlord(_: usize, _: usize) -> usize {
            0
        }

        fn ser() -> Tag {
            game_tag(b"SER", 2)
        }

        extern "C" fn stub_modifiers(at: usize) -> usize {
            at
        }

        extern "C" fn stub_liberty_desire(_country: usize, out: *mut i32, _values: usize, _text: usize, _indent: usize, _invert: usize) -> usize {
            unsafe {
                *out = STUB_RAW_LD.with(|c| c.get());
            }
            out as usize
        }

        thread_local! {
            static STUB_RAW_LD: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
        }

        /// Turkey, its subject Serbia and Wallachia, a country of its own,
        /// with every interaction where the game keeps it, none for the
        /// player's country. Runs `action` over Turkey's session.
        fn turkey(action: impl FnOnce(Session) -> GResult<()>) -> GResult<()> {
            let image = Image::new();
            let m = image.memory();
            for i in INTERACTIONS {
                image
                    .u64(i.object, m.at(i.class) as u64)
                    .i32(i.object + 8, i.token as i32)
                    .u64(i.class + FOR_OVERLORD, not_for_the_overlord as *const () as u64);
            }
            image
                .function(modifiers::OF_COUNTRY.rva(), stub_modifiers as *const ())
                .function(LIBERTY_DESIRE.rva(), stub_liberty_desire as *const ())
                .i32(HIGH_LIBERTY_DESIRE, 50_000)
                .i32(MIN_LIBERTY_DESIRE, 0)
                .i32(MAX_LIBERTY_DESIRE, 100_000)
                .i32(MIN_LIBERTY_DESIRE_INFLUENCE, -100_000)
                .i32(MAX_LIBERTY_DESIRE_INFLUENCE, 100_000_000)
                .i32(EMBARGO_RIVALS_LIBERTY, 5_000)
                .i32(SUPPORT_LOYALISTS_LIBERTY, -20_000)
                .i32(SEND_OFFICERS_LIBERTY, -10_000)
                .i32(DIVERT_TRADE_LIBERTY, 30_000);
            let size = (OVERLORD_VALID + 1).max(country_fields::MODIFIERS + 16);
            let (turkey, wallachia) = (Object::country(tur(), size), Object::country(wal(), size));
            let serbia = Object::country(ser(), size).u64(country_fields::OVERLORD, tur().0);
            let countries = Object::countries(&[&turkey, &serbia, &wallachia]);
            let manager = image.country_manager(&countries);
            let result = action(buffers::session(m, 0, tur(), turkey.at(), countries.at(), Caller::Remote(As::Player)));
            drop((turkey, serbia, wallachia, countries, manager, image));
            result
        }

        fn refused<T>(result: GResult<T>) -> (Status, String) {
            let Err(Fail { status, message }) = result else { panic!("expected refusal") };
            (status, message)
        }

        #[test]
        fn liberty_desire_clamps_raw_and_checks_disloyalty_threshold() {
            let read = |raw: i32| {
                STUB_RAW_LD.with(|c| c.set(raw));
                let mut got = None;
                turkey(|s| {
                    got = Some(super::super::liberty_desire(s, args::LibertyDesire { subject: CountryTag(*b"SER") })?);
                    Ok(())
                })
                .unwrap();
                got.unwrap()
            };
            assert_eq!(read(-15_000), SubjectLibertyDesire { liberty_desire: 0, raw: -15_000, disloyal_at: 50_000, disloyal: false });
            assert_eq!(read(49_999), SubjectLibertyDesire { liberty_desire: 49_999, raw: 49_999, disloyal_at: 50_000, disloyal: false });
            assert_eq!(read(50_000), SubjectLibertyDesire { liberty_desire: 50_000, raw: 50_000, disloyal_at: 50_000, disloyal: true });
            assert_eq!(read(135_000), SubjectLibertyDesire { liberty_desire: 100_000, raw: 135_000, disloyal_at: 50_000, disloyal: true });

            let mut not_subject = None;
            let mut missing = None;
            turkey(|s| {
                not_subject = Some(refused(super::super::liberty_desire(s, args::LibertyDesire { subject: CountryTag(*b"WAL") })));
                missing = Some(refused(super::super::liberty_desire(s, args::LibertyDesire { subject: CountryTag(*b"QQQ") })));
                Ok(())
            })
            .unwrap();
            assert_eq!(not_subject.unwrap(), (Status::Rejected, "WAL is not a subject of the player's".into()));
            assert_eq!(missing.unwrap().0, Status::NotFound);
        }

        #[test]
        fn liberty_desire_change_reads_clamped_defines_and_flips_sign_when_active() {
            let image = Image::new();
            image
                .i32(MIN_LIBERTY_DESIRE_INFLUENCE, -100_000)
                .i32(MAX_LIBERTY_DESIRE_INFLUENCE, 40_000)
                .i32(EMBARGO_RIVALS_LIBERTY, 5_000)
                .i32(SUPPORT_LOYALISTS_LIBERTY, -20_000)
                .i32(SEND_OFFICERS_LIBERTY, -10_000)
                .i32(DIVERT_TRADE_LIBERTY, 55_000);
            let m = image.memory();
            let find = |key: &str| INTERACTIONS.iter().find(|i| i.key == key).unwrap();
            assert_eq!(super::super::liberty_desire_change(m, find("embargo_rivals"), false).unwrap(), Some(5_000));
            assert_eq!(super::super::liberty_desire_change(m, find("embargo_rivals"), true).unwrap(), Some(-5_000));
            assert_eq!(super::super::liberty_desire_change(m, find("support_loyalists"), false).unwrap(), Some(-20_000));
            assert_eq!(super::super::liberty_desire_change(m, find("support_loyalists"), true).unwrap(), Some(20_000));
            assert_eq!(super::super::liberty_desire_change(m, find("send_officers"), false).unwrap(), Some(-10_000));
            assert_eq!(super::super::liberty_desire_change(m, find("divert_trade"), false).unwrap(), Some(40_000));
            assert_eq!(super::super::liberty_desire_change(m, find("divert_trade"), true).unwrap(), Some(-40_000));
            assert_eq!(super::super::liberty_desire_change(m, find("scutage"), false).unwrap(), None);
        }

        #[test]
        fn an_interaction_is_one_of_the_game_s_with_a_subject_of_the_player_s_that_the_game_offers() {
            let interact = |subject: &[u8; 3], interaction: &str, third: Option<&[u8; 3]>, province: Option<u32>| {
                let asked = args::Interact {
                    subject: CountryTag(*subject),
                    interaction: interaction.into(),
                    third_party: third.map(|t| CountryTag(*t)),
                    province: province.map(ProvinceId),
                };
                refused(turkey(|s| super::super::interact(s, asked)))
            };
            assert_eq!(interact(b"WAL", "scutage", None, None), (Status::Rejected, "WAL is not a subject of the player's".into()));
            assert_eq!(
                interact(b"SER", "tribute", None, None),
                (Status::InvalidArgument, "the game has no subject interaction tribute; subject.options lists them".into())
            );
            assert_eq!(interact(b"SER", "scutage", Some(b"HUN"), None).0, Status::NotFound);
            assert_eq!(interact(b"QQQ", "scutage", None, None).0, Status::NotFound);
            assert_eq!(interact(b"SER", "grant_province", None, Some(0)).0, Status::NotFound);
            assert_eq!(interact(b"SER", "scutage", None, None), (Status::Rejected, "the game does not offer scutage toward SER".into()));
            assert!(record::posted().is_empty());
        }

        thread_local! {
            static STUB_CAN_TRIBUTE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
            static STUB_ON_COOLDOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
            static STUB_UI_ZERO_CHECK: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
            static STUB_MIL_AMOUNT: std::cell::Cell<i32> = const { std::cell::Cell::new(1_000) };
        }

        extern "C" fn stub_subject_type(_country: usize) -> usize {
            0x1234
        }

        extern "C" fn stub_can_send_tribute(_kind: usize) -> usize {
            usize::from(STUB_CAN_TRIBUTE.with(|c| c.get()))
        }

        extern "C" fn stub_tribute_amount(tribute: *const SubjectTribute, out: *mut i32) -> usize {
            let code = unsafe { (*tribute).tribute_type };
            let amount = match code {
                0 => 0,       // none
                1 => 2_000,   // cash: 2 ducats
                2 => 0,       // adm: too small
                3 => 1_000,   // dip: 1 point
                4 => STUB_MIL_AMOUNT.with(|c| c.get()),
                5 => 300_000, // manpower
                _ => 0,
            };
            unsafe { *out = amount };
            out as usize
        }

        extern "C" fn stub_tribute_blocked(tribute: *const SubjectTribute, out: usize) -> usize {
            let code = unsafe { (*tribute).tribute_type };
            let mut blocked = false;
            if code == 2 && STUB_UI_ZERO_CHECK.with(|c| c.get()) {
                blocked = true;
                if out != 0 {
                    unsafe {
                        let raw = game_text::from_str("§R- Amount too small§!\nIn order to give 1 ADM, needs 34 total Development (Currently 5).");
                        buffers::write_reason(out, &raw);
                    }
                }
            }
            if STUB_ON_COOLDOWN.with(|c| c.get()) {
                blocked = true;
                if out != 0 {
                    unsafe {
                        let raw = game_text::from_str("§R- You can only change Tribute once every month.§!\n");
                        buffers::write_reason(out, &raw);
                    }
                }
            }
            usize::from(blocked)
        }

        extern "C" fn stub_tribute_name(tribute: *const SubjectTribute, out: usize) -> usize {
            let code = unsafe { (*tribute).tribute_type };
            let label: &[u8] = match code {
                0 => b"Nothing",
                1 => b"Ducats",
                2 => b"Administrative Power",
                3 => b"Diplomatic Power",
                4 => b"Military Power",
                5 => b"Manpower",
                _ => b"",
            };
            unsafe { buffers::write_reason(out, label) };
            out
        }

        struct TributeFixture<'a> {
            can_tribute: bool,
            owned_count: i32,
            current: u8,
            today: i32,
            cooldowns: &'a [(u32, i32)],
            ui_zero_check: bool,
            mil_amount: i32,
        }

        fn with_tributary_fixture(cfg: TributeFixture<'_>, action: impl FnOnce(Session) -> GResult<()>) -> GResult<()> {
            STUB_CAN_TRIBUTE.with(|c| c.set(cfg.can_tribute));
            STUB_ON_COOLDOWN.with(|c| c.set(cfg.cooldowns.iter().any(|&(tok, exp)| tok == TRIBUTE_TYPE_TOKEN && exp > cfg.today)));
            STUB_UI_ZERO_CHECK.with(|c| c.set(cfg.ui_zero_check));
            STUB_MIL_AMOUNT.with(|c| c.set(cfg.mil_amount));
            let image = Image::new();
            image
                .strings()
                .function(functions::SUBJECT_TYPE.rva(), stub_subject_type as *const ())
                .function(CAN_SEND_TRIBUTE.rva(), stub_can_send_tribute as *const ())
                .function(TRIBUTE_AMOUNT.rva(), stub_tribute_amount as *const ())
                .function(TRIBUTE_BLOCKED.rva(), stub_tribute_blocked as *const ())
                .function(TRIBUTE_TYPE_NAME.rva(), stub_tribute_name as *const ());
            let m = image.memory();
            let size = (COUNTRY_TRIBUTE_TYPE + 16).max(OVERLORD_VALID + 1).max(country_fields::OWNED_COUNT + 4);
            let mut cooldown_buf = Vec::with_capacity(cfg.cooldowns.len() * 8);
            for &(token, expiry) in cfg.cooldowns {
                cooldown_buf.extend_from_slice(&token.to_le_bytes());
                cooldown_buf.extend_from_slice(&expiry.to_le_bytes());
            }
            let (turkey, wallachia) = (Object::country(tur(), size), Object::country(wal(), size));
            let mut serbia = Object::country(ser(), size)
                .u64(country_fields::OVERLORD, tur().0)
                .i32(country_fields::OWNED_COUNT, cfg.owned_count)
                .u8(COUNTRY_TRIBUTE_TYPE, cfg.current);
            if !cooldown_buf.is_empty() {
                let ptr = cooldown_buf.as_ptr() as usize;
                serbia = serbia
                    .u64(COUNTRY_COOLDOWNS_BEGIN, ptr as u64)
                    .u64(COUNTRY_COOLDOWNS_END, (ptr + cooldown_buf.len()) as u64);
            }
            let countries = Object::countries(&[&turkey, &serbia, &wallachia]);
            let manager = image.country_manager(&countries);
            let mut session = buffers::session(m, 0, tur(), turkey.at(), countries.at(), Caller::Remote(As::Player));
            session.ctx.date = cfg.today;
            let result = action(session);
            drop((turkey, serbia, wallachia, countries, manager, image, cooldown_buf));
            result
        }

        fn with_tributary(
            can_tribute: bool,
            current: u8,
            today: i32,
            cooldown_expiry: Option<i32>,
            action: impl FnOnce(Session) -> GResult<()>,
        ) -> GResult<()> {
            let entries: Vec<(u32, i32)> = cooldown_expiry.map(|exp| vec![(TRIBUTE_TYPE_TOKEN, exp)]).unwrap_or_default();
            with_tributary_fixture(
                TributeFixture { can_tribute, owned_count: 5, current, today, cooldowns: &entries, ui_zero_check: true, mil_amount: 1_000 },
                action,
            )
        }

        #[test]
        fn tribute_reason_lines_splits_color_bullets_and_strips_cjk_bullets() {
            // English: TRIBUTE_NOT_ENOUGH_DEV without trailing newline followed by §R- cooldown.
            let en = game_text::from_str(
                "§R- Amount too small§!\nIn order to give 1 adm, needs 34 total Development (Currently 5).§R- You can only change Tribute once every month.§!\n",
            );
            assert_eq!(
                tribute_reason_lines(&en),
                [
                    "Amount too small",
                    "In order to give 1 adm, needs 34 total Development (Currently 5).",
                    "You can only change Tribute once every month.",
                ]
            );
            // CJK ending with `）` (no period) and nested `- －` / `•` bullets.
            let zh = game_text::from_str(
                "§R- －数额过小§!\n需要 34 总发展度（当前 5）§R- • 每月只能更改一次贡品§!\n",
            );
            assert_eq!(tribute_reason_lines(&zh), ["数额过小", "需要 34 总发展度（当前 5）", "每月只能更改一次贡品"]);
        }

        #[test]
        fn tribute_options_reports_non_tributary_and_tributary_states_and_reasons() {
            let mut non_trib = None;
            with_tributary(false, 6, 100, None, |s| {
                non_trib = Some(super::super::tribute_options(s, args::TributeOptions { subject: CountryTag(*b"SER") })?);
                Ok(())
            })
            .unwrap();
            assert_eq!(non_trib.unwrap(), SubjectTributeOptions { can_send_tribute: false, current: None, cooldown_until: None, options: Vec::new() });

            // 0-province subject is treated as unable to send tribute (matches 0x2bf050).
            let mut landless = None;
            with_tributary_fixture(
                TributeFixture { can_tribute: true, owned_count: 0, current: 1, today: 100, cooldowns: &[], ui_zero_check: true, mil_amount: 1_000 },
                |s| {
                    landless = Some(super::super::tribute_options(s, args::TributeOptions { subject: CountryTag(*b"SER") })?);
                    Ok(())
                },
            )
            .unwrap();
            assert!(!landless.unwrap().can_send_tribute);

            let mut trib = None;
            with_tributary(true, 1, 100, None, |s| {
                trib = Some(super::super::tribute_options(s, args::TributeOptions { subject: CountryTag(*b"SER") })?);
                Ok(())
            })
            .unwrap();
            let trib = trib.unwrap();
            assert!(trib.can_send_tribute);
            assert_eq!(trib.current, Some(TributeType::Cash));
            assert_eq!(trib.cooldown_until, None);
            assert_eq!(trib.options.len(), 6);
            // Cash is active -> cannot re-select.
            assert!(trib.options[1].active && !trib.options[1].choice.can && trib.options[1].amount == 2_000);
            // Adm is 0 -> blocked with both bulleted and unbulleted reason lines preserved.
            assert!(!trib.options[2].choice.can && trib.options[2].amount == 0);
            assert_eq!(trib.options[2].choice.reasons, ["Amount too small", "In order to give 1 ADM, needs 34 total Development (Currently 5)."]);
            // Dip and None are allowed.
            assert!(trib.options[0].choice.can && trib.options[3].choice.can && trib.options[3].amount == 1_000);

            // Cooldown boundary: expiry == today is NOT active.
            let mut boundary = None;
            with_tributary(true, 1, 100, Some(100), |s| {
                boundary = Some(super::super::tribute_options(s, args::TributeOptions { subject: CountryTag(*b"SER") })?);
                Ok(())
            })
            .unwrap();
            assert_eq!(boundary.as_ref().unwrap().cooldown_until, None);
            assert!(boundary.unwrap().options[0].choice.can);

            // Multiple cooldown entries: other tokens + expired 0x35bf ahead of active 0x35bf.
            let mut multi = None;
            with_tributary_fixture(
                TributeFixture {
                    can_tribute: true,
                    owned_count: 5,
                    current: 1,
                    today: 100,
                    cooldowns: &[(0x1234, 999), (TRIBUTE_TYPE_TOKEN, 90), (TRIBUTE_TYPE_TOKEN, 150), (0x5678, 200)],
                    ui_zero_check: true,
                    mil_amount: 1_000,
                },
                |s| {
                    multi = Some(super::super::tribute_options(s, args::TributeOptions { subject: CountryTag(*b"SER") })?);
                    Ok(())
                },
            )
            .unwrap();
            let multi = multi.unwrap();
            assert_eq!(multi.cooldown_until, Some(Date(150)));
            assert!(!multi.options[0].choice.can);
            assert_eq!(multi.options[0].choice.reasons, ["You can only change Tribute once every month."]);

            // Unset sentinel (6): current is None, no option is active.
            let mut unset = None;
            with_tributary(true, 6, 100, None, |s| {
                unset = Some(super::super::tribute_options(s, args::TributeOptions { subject: CountryTag(*b"SER") })?);
                Ok(())
            })
            .unwrap();
            let unset = unset.unwrap();
            assert_eq!(unset.current, None);
            assert!(unset.options.iter().all(|o| !o.active));

            // zero_blocked && !ui_blocked fallback (e.g. negative amount or world+0x7484 == 0).
            let mut neg = None;
            with_tributary_fixture(
                TributeFixture { can_tribute: true, owned_count: 5, current: 1, today: 100, cooldowns: &[], ui_zero_check: false, mil_amount: -1_000 },
                |s| {
                    neg = Some(super::super::tribute_options(s, args::TributeOptions { subject: CountryTag(*b"SER") })?);
                    Ok(())
                },
            )
            .unwrap();
            let neg = neg.unwrap();
            assert!(!neg.options[2].choice.can && !neg.options[2].choice.reasons.is_empty());
            assert!(!neg.options[4].choice.can && neg.options[4].amount == -1_000 && !neg.options[4].choice.reasons.is_empty());
        }

        #[test]
        fn set_tribute_enforces_checks_and_posts_set_tribute_type_command() {
            assert_eq!(
                set_tribute_written(game_tag(b"KOR", 4), TributeType::Adm),
                r#"set_tribute_type={ tribute_type=2 subject_country="KOR" }"#
            );
            with_tributary(false, 6, 100, None, |s| {
                assert_eq!(
                    refused(super::super::set_tribute(s, args::SetTribute { subject: CountryTag(*b"SER"), tribute_type: TributeType::Cash })),
                    (Status::Rejected, "SER cannot send tribute".into())
                );
                Ok(())
            })
            .unwrap();
            with_tributary_fixture(
                TributeFixture { can_tribute: true, owned_count: 0, current: 1, today: 100, cooldowns: &[], ui_zero_check: true, mil_amount: 1_000 },
                |s| {
                    assert_eq!(
                        refused(super::super::set_tribute(s, args::SetTribute { subject: CountryTag(*b"SER"), tribute_type: TributeType::None })),
                        (Status::Rejected, "SER cannot send tribute".into())
                    );
                    Ok(())
                },
            )
            .unwrap();
            with_tributary(true, 1, 100, None, |s| {
                assert_eq!(
                    refused(super::super::set_tribute(s, args::SetTribute { subject: CountryTag(*b"WAL"), tribute_type: TributeType::Dip })),
                    (Status::Rejected, "WAL is not a subject of the player's".into())
                );
                Ok(())
            })
            .unwrap();
            with_tributary(true, 1, 100, None, |s| {
                assert_eq!(
                    refused(super::super::set_tribute(s, args::SetTribute { subject: CountryTag(*b"SER"), tribute_type: TributeType::Cash })),
                    (Status::Rejected, "SER already pays cash tribute".into())
                );
                Ok(())
            })
            .unwrap();
            with_tributary(true, 0, 100, None, |s| {
                assert_eq!(
                    refused(super::super::set_tribute(s, args::SetTribute { subject: CountryTag(*b"SER"), tribute_type: TributeType::None })),
                    (Status::Rejected, "SER already sends no tribute".into())
                );
                Ok(())
            })
            .unwrap();
            with_tributary(true, 1, 100, None, |s| {
                let (status, msg) = refused(super::super::set_tribute(s, args::SetTribute { subject: CountryTag(*b"SER"), tribute_type: TributeType::Adm }));
                assert_eq!(status, Status::Rejected);
                assert!(msg.contains("Amount too small") && msg.contains("34 total Development"), "{msg}");
                Ok(())
            })
            .unwrap();
            with_tributary(true, 1, 100, Some(150), |s| {
                let (status, msg) = refused(super::super::set_tribute(s, args::SetTribute { subject: CountryTag(*b"SER"), tribute_type: TributeType::Dip }));
                assert_eq!(status, Status::Rejected);
                assert!(msg.contains("once every month"), "{msg}");
                Ok(())
            })
            .unwrap();
            assert!(record::posted().is_empty());

            with_tributary(true, 6, 100, None, |s| {
                super::super::set_tribute(s, args::SetTribute { subject: CountryTag(*b"SER"), tribute_type: TributeType::None })
            })
            .unwrap();
            with_tributary(true, 1, 100, None, |s| {
                super::super::set_tribute(s, args::SetTribute { subject: CountryTag(*b"SER"), tribute_type: TributeType::Dip })
            })
            .unwrap();
            assert_eq!(
                record::posted(),
                [
                    r#"set_tribute_type={ tribute_type=0 subject_country="SER" }"#,
                    r#"set_tribute_type={ tribute_type=3 subject_country="SER" }"#,
                ]
            );
        }
    }

    #[test]
    fn each_interaction_has_its_own_key_object_and_class() {
        for (n, i) in INTERACTIONS.iter().enumerate() {
            assert!(INTERACTIONS[..n].iter().all(|o| o.key != i.key && o.object != i.object && o.class != i.class), "{}", i.key);
        }
    }
}
