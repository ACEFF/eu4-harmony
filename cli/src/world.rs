//! The fake game's world: what a test describes once with `mod:world{...}`,
//! and the answers the fake game gives from it (`answer`). Each answer is
//! the capability's result as the game writes it, in Lua's form.
//!
//! The world holds the player, the date, countries and which are hostile,
//! provinces with their neighbors, and armies; and the scripts' flags and
//! variables the mod sets, a flag on the world's date. A route is the shortest over
//! land an army can stand on, across straits; a step is to a neighbor of
//! that kind; an attack is on an army of a country hostile to the player.
//! An order sets or clears the army's route, as this mod's; armies do not
//! move as days pass.
//!
//! What the world refuses, it refuses as the core does, through the same
//! checks and in the same words (`eu4_harmony_remote::checks`): an ID of no army of
//! the player's, a fleet where a land army is asked for, an order to an army
//! the game would not let the framework order, a target the player does not
//! see. The game is never paused in the world.
use eu4_harmony_remote::{
    armies::{ArmyRequest, Blocked, UnitMission},
    checks::{
        armies as army_checks, countries as country_checks, provinces as province_checks,
        script::{self as script_checks, Use},
    },
    countries::CountryRequest,
    provinces::ProvinceRequest,
    script::{Scope, ScriptRequest},
    session::SessionRequest,
    ArmyId, CountryTag, Error, ProvinceId, Request,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The world as a test describes it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct World {
    #[serde(default)]
    player: Option<String>,
    #[serde(default)]
    date: Option<Value>,
    /// Each country's fields as `country.get` answers them, by tag; those
    /// left out are zero or empty.
    #[serde(default)]
    countries: BTreeMap<String, Map<String, Value>>,
    /// Pairs of countries at war with each other.
    #[serde(default)]
    hostile: Vec<(String, String)>,
    #[serde(default)]
    provinces: Vec<Place>,
    #[serde(default)]
    armies: Vec<Army>,
    #[serde(default)]
    selected: Option<u64>,
    /// The flags and variables the mod set, by their scope and name: a
    /// flag's day, in Lua's form, and a variable's value.
    #[serde(skip)]
    flags: BTreeMap<String, Value>,
    #[serde(skip)]
    variables: BTreeMap<String, f64>,
    /// What one country thinks of another; a pair left out thinks nothing
    /// of each other, with the game's trust of 50.
    #[serde(default)]
    opinions: Vec<Thinks>,
}

/// What `of` thinks of `toward`, as `country.opinion` answers it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Thinks {
    of: String,
    toward: String,
    #[serde(default)]
    opinion: i32,
    #[serde(default)]
    parts: Vec<Value>,
    #[serde(default)]
    aggressive_expansion: f64,
    #[serde(default = "trust")]
    trust: i32,
    #[serde(default)]
    favors: f64,
}

fn trust() -> i32 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Place {
    id: u32,
    #[serde(default)]
    name: Option<String>,
    #[serde(default = "land")]
    kind: String,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    controller: Option<String>,
    #[serde(default = "seen")]
    visible: bool,
    #[serde(default)]
    neighbors: Vec<u32>,
    /// Neighbors across a strait.
    #[serde(default)]
    straits: Vec<u32>,
    #[serde(default)]
    terrain: Option<String>,
    #[serde(default)]
    development: Option<Value>,
    #[serde(default)]
    fort: Option<Value>,
    #[serde(default)]
    buildings: Vec<String>,
}

fn land() -> String {
    "land".into()
}

fn seen() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Army {
    id: u64,
    owner: String,
    #[serde(default = "army")]
    kind: String,
    #[serde(default)]
    province: Option<u32>,
    #[serde(default)]
    regiments: u32,
    #[serde(default)]
    in_battle: bool,
    #[serde(default)]
    sieging: bool,
    #[serde(default)]
    assaulting: bool,
    #[serde(default)]
    retreating: bool,
    #[serde(default)]
    exiled: bool,
    #[serde(default)]
    movement_locked: bool,
    #[serde(default)]
    attached_to: Option<u64>,
    #[serde(default)]
    mission: Option<UnitMission>,
    #[serde(default)]
    mothballed: bool,
    #[serde(default)]
    blocked: Vec<Blocked>,
    #[serde(default)]
    route: Vec<u32>,
    #[serde(default)]
    route_by: Option<String>,
    /// Its strength, 1 a full regiment; every regiment full when absent.
    #[serde(default)]
    strength: Option<f64>,
    /// Its morale; 3, every regiment's most, when absent.
    #[serde(default)]
    morale: Option<f64>,
    #[serde(default)]
    leader: Option<u32>,
}

fn army() -> String {
    "army".into()
}

impl Army {
    /// What of its state gates routing, moving, or stopping, honoring both the
    /// dedicated fields and legacy `blocked` entries in api 0.3 fixtures.
    fn condition(&self) -> army_checks::Condition {
        let is = |why| self.blocked.contains(&why);
        army_checks::Condition {
            in_battle: self.in_battle || is(Blocked::InBattle),
            assaulting: self.assaulting || is(Blocked::Assaulting),
            retreating: self.retreating || is(Blocked::Retreating),
            movement_locked: self.movement_locked || is(Blocked::MovementLocked),
            attached: self.attached_to.is_some() || is(Blocked::Attached),
            regiments: self.regiments,
        }
    }
}

impl World {
    /// The world `json` describes (from the test's table), or why it is not
    /// one; each army and province checked against its capability's shape.
    pub fn new(json: Value) -> Result<Self, String> {
        let world: World = serde_json::from_value(json).map_err(|e| format!("the world: {e}"))?;
        for (tag, fields) in &world.countries {
            crate::fake::check("country.get", &Value::Object(fields.clone())).map_err(|e| format!("the world's country {tag}: {e}"))?;
        }
        for t in &world.opinions {
            crate::fake::check("country.opinion", &world.opinion_json(&t.of, &t.toward))
                .map_err(|e| format!("the world's opinion of {} of {}: {e}", t.of, t.toward))?;
        }
        let player = world.player();
        for a in &world.armies {
            crate::fake::check("army.get", &world.army_json(a, &player)).map_err(|e| format!("the world's army {}: {e}", a.id))?;
        }
        for p in &world.provinces {
            crate::fake::check("province.get", &world.province_json(p)).map_err(|e| format!("the world's province {}: {e}", p.id))?;
        }
        Ok(world)
    }

    fn player(&self) -> String {
        self.player.clone().unwrap_or_else(|| "CAS".into())
    }

    /// The world's date, in Lua's form.
    pub fn date(&self) -> Value {
        match &self.date {
            Some(Value::String(text)) => date(text),
            Some(other) => other.clone(),
            None => date("1444.11.11"),
        }
    }

    fn current_date(&self, calendar: crate::fake::Calendar) -> Value {
        calendar.today.map(crate::fake::lua_form).unwrap_or_else(|| self.date())
    }

    fn province(&self, id: u32) -> Result<&Place, Error> {
        self.provinces.iter().find(|p| p.id == id).ok_or_else(|| province_checks::not_found(id))
    }

    /// `actor`'s army or fleet `id`.
    fn own(&self, actor: &str, id: u64) -> Result<&Army, Error> {
        self.armies.iter().find(|a| a.id == id && a.owner == actor).ok_or_else(|| army_checks::not_own(id))
    }

    /// `actor`'s land army `id`.
    fn own_land(&self, actor: &str, id: u64) -> Result<&Army, Error> {
        let army = self.own(actor, id)?;
        if army.kind != "army" {
            return Err(army_checks::not_land());
        }
        Ok(army)
    }

    /// `actor`'s land army `id`, checked for routing (`army.route_to`).
    fn routable(&self, actor: &str, id: u64) -> Result<&Army, Error> {
        let army = self.own_land(actor, id)?;
        army_checks::routable(&army.condition())?;
        Ok(army)
    }

    /// `actor`'s land army `id`, checked for moving (`army.move`).
    fn movable(&self, actor: &str, id: u64) -> Result<&Army, Error> {
        let army = self.own_land(actor, id)?;
        army_checks::movable(&army.condition())?;
        Ok(army)
    }

    /// `actor`'s land army `id`, checked for stopping (`army.stop`).
    fn stoppable(&self, actor: &str, id: u64) -> Result<&Army, Error> {
        let army = self.own_land(actor, id)?;
        army_checks::stoppable(&army.condition())?;
        Ok(army)
    }

    /// Whether the player sees the province: one the world does not have is
    /// seen nowhere.
    fn visible(&self, id: u32) -> bool {
        self.province(id).is_ok_and(|p| p.visible)
    }

    /// A land army the player sees, in a province not under fog.
    fn seen(&self, id: u64) -> Result<&Army, Error> {
        self.armies.iter().find(|a| a.id == id && a.kind == "army" && a.province.is_some_and(|p| self.visible(p))).ok_or_else(|| army_checks::not_seen(id))
    }

    /// What `of` thinks of `toward`, in Lua's form.
    fn opinion_json(&self, of: &str, toward: &str) -> Value {
        match self.opinions.iter().find(|t| t.of == of && t.toward == toward) {
            Some(t) => json!({
                "of": of, "toward": toward, "opinion": t.opinion, "parts": t.parts,
                "aggressive_expansion": t.aggressive_expansion, "trust": t.trust, "favors": t.favors,
            }),
            None => json!({"of": of, "toward": toward, "opinion": 0, "parts": [], "aggressive_expansion": 0.0, "trust": trust(), "favors": 0.0}),
        }
    }

    /// Every country the world names, in the order of their tags.
    fn known_countries(&self) -> BTreeSet<String> {
        let mut all: BTreeSet<String> = self.countries.keys().cloned().collect();
        all.insert(self.player());
        all.extend(self.hostile.iter().flat_map(|(a, b)| [a.clone(), b.clone()]));
        all.extend(self.provinces.iter().filter_map(|p| p.owner.clone()));
        all.extend(self.armies.iter().map(|a| a.owner.clone()));
        all.extend(self.opinions.iter().flat_map(|t| [t.of.clone(), t.toward.clone()]));
        all
    }

    fn country_known(&self, tag: &str) -> bool {
        tag == self.player()
            || self.opinions.iter().any(|t| t.of == tag || t.toward == tag)
            || self.countries.contains_key(tag)
            || self.hostile.iter().any(|(a, b)| a == tag || b == tag)
            || self.provinces.iter().any(|p| p.owner.as_deref() == Some(tag))
            || self.armies.iter().any(|a| a.owner == tag)
    }

    fn hostile(&self, a: &str, b: &str) -> bool {
        self.hostile.iter().any(|(x, y)| (x == a && y == b) || (x == b && y == a))
    }

    /// An army can stand there.
    fn passable(&self, id: u32) -> bool {
        self.province(id).is_ok_and(|p| p.kind == "land")
    }

    /// A province's neighbors, each with whether it is across a strait,
    /// both ways round whichever province listed them.
    fn neighbors(&self, id: u32) -> Vec<(u32, bool)> {
        let mut found: BTreeMap<u32, bool> = BTreeMap::new();
        for p in &self.provinces {
            for (list, strait) in [(&p.neighbors, false), (&p.straits, true)] {
                if p.id == id {
                    for n in list {
                        found.insert(*n, strait);
                    }
                } else if list.contains(&id) {
                    found.insert(p.id, strait);
                }
            }
        }
        found.into_iter().collect()
    }

    /// The route an army would take to `to`, as `army.route_to` answers it
    /// (requiring a province, and keeping the locked first step when `movement_locked`).
    fn route_from(&self, army: &Army, to: u32, for_move: bool) -> Result<Vec<u32>, Error> {
        let from = army.province.ok_or_else(|| army_checks::no_route(to))?;
        if army.condition().movement_locked {
            match army.route.first().copied() {
                Some(next) => {
                    if to == next {
                        return Ok(vec![next]);
                    }
                    let suffix = self.route(next, to).ok_or_else(|| army_checks::no_route(to))?;
                    let mut full = Vec::with_capacity(1 + suffix.len());
                    full.push(next);
                    full.extend(suffix);
                    return Ok(full);
                }
                None if for_move => return Err(army_checks::locked_without_route()),
                None => {}
            }
        }
        self.route(from, to).ok_or_else(|| army_checks::no_route(to))
    }

    /// The shortest route over land from `from` to `to`, `to` last; none
    /// when there is no way.
    fn route(&self, from: u32, to: u32) -> Option<Vec<u32>> {
        if from == to {
            return Some(Vec::new());
        }
        let mut came: BTreeMap<u32, u32> = BTreeMap::new();
        let mut seen: BTreeSet<u32> = BTreeSet::from([from]);
        let mut queue = VecDeque::from([from]);
        while let Some(at) = queue.pop_front() {
            for (next, _) in self.neighbors(at) {
                if !self.passable(next) || !seen.insert(next) {
                    continue;
                }
                came.insert(next, at);
                if next == to {
                    let mut route = vec![to];
                    let mut back = to;
                    while let Some(&before) = came.get(&back) {
                        if before == from {
                            break;
                        }
                        route.push(before);
                        back = before;
                    }
                    route.reverse();
                    return Some(route);
                }
                queue.push_back(next);
            }
        }
        None
    }

    fn army_json(&self, a: &Army, actor: &str) -> Value {
        let own = a.owner == actor;
        let land = a.kind == "army";
        let full = f64::from(a.regiments);
        let cond = a.condition();
        let is = |why| a.blocked.contains(&why);
        let exiled = land && (a.exiled || is(Blocked::Exiled));
        let sieging = land && (a.sieging || is(Blocked::Sieging));
        let movement_locked = own && cond.movement_locked;
        let attached_to = if own { a.attached_to } else { None };
        let mission = if own { a.mission } else { None };
        let mothballed = own && !land && a.mothballed;
        let blocked: Vec<Blocked> = if land {
            [
                (cond.in_battle, Blocked::InBattle),
                (cond.assaulting, Blocked::Assaulting),
                (cond.retreating, Blocked::Retreating),
                (movement_locked, Blocked::MovementLocked),
                (own && cond.attached, Blocked::Attached),
            ]
            .into_iter()
            .filter_map(|(set, why)| set.then_some(why))
            .collect()
        } else {
            Vec::new()
        };
        let mut units = json!({"infantry": 0, "cavalry": 0, "artillery": 0, "heavy_ship": 0, "light_ship": 0, "galley": 0, "transport": 0});
        units[if a.kind == "navy" { "heavy_ship" } else { "infantry" }] = json!(a.regiments);
        json!({
            "id": a.id, "owner": a.owner, "kind": a.kind, "province": a.province, "regiments": a.regiments,
            "in_battle": cond.in_battle, "sieging": sieging, "assaulting": cond.assaulting,
            "retreating": cond.retreating, "exiled": exiled, "movement_locked": movement_locked,
            "attached_to": attached_to, "mission": mission, "mothballed": mothballed,
            "blocked": blocked, "route": if own { a.route.clone() } else { Vec::new() }, "route_by": if own { a.route_by.clone() } else { None },
            "aboard": null, "carrying": 0, "units": units, "strength": a.strength.unwrap_or(full), "max_strength": full,
            "morale": a.morale.unwrap_or(3.0), "max_morale": 3.0, "leader": a.leader,
            "maintenance": if own { json!(0.25 * full) } else { Value::Null },
        })
    }

    fn province_json(&self, p: &Place) -> Value {
        json!({
            "id": p.id,
            "name": p.name.clone().unwrap_or_else(|| format!("Province {}", p.id)),
            "owner": p.owner,
            "controller": p.controller.clone().or_else(|| p.owner.clone()),
            "development": p.development.clone().unwrap_or_else(|| json!({"tax": 1.0, "production": 1.0, "manpower": 1.0})),
            "terrain": p.terrain,
            "fort": p.fort.clone().unwrap_or_else(|| json!({"level": 0, "mothballed": false})),
            "buildings": p.buildings,
            "autonomy": 0.0, "culture": null, "religion": null, "trade_good": null, "unrest": 0.0, "trade_node": null,
            "center_of_trade": 0, "trade_company": false, "state": p.owner.as_ref().map(|_| "state"), "edict": null,
            "cores": p.owner.iter().collect::<Vec<_>>(), "claims": [], "constructions": [], "missionary": null, "colony_size": null,
            "named_modifiers": [],
            "prosperity": p.owner.as_ref().map(|_| 0.0), "devastation": 0.0, "local_manpower": 0.25, "supply_limit": 6.0, "separatism": 0,
            "institutions": [],
        })
    }

    fn actor_for(&self, as_country: Option<CountryTag>) -> Result<String, Error> {
        match as_country {
            Some(tag) => {
                let tag = tag.to_string();
                if !self.country_known(&tag) {
                    return Err(country_checks::not_found(&tag));
                }
                Ok(tag)
            }
            None => Ok(self.player()),
        }
    }

    /// The answer to `request`, if the world answers that capability.
    pub fn answer(&mut self, request: &Request, as_country: Option<CountryTag>, calendar: crate::fake::Calendar) -> Option<Result<Value, Error>> {
        Some(match request {
            Request::Session(SessionRequest::Get {}) => {
                Ok(json!({"number": calendar.session.max(1), "player": self.player(), "observing": false, "date": self.current_date(calendar)}))
            }
            Request::Country(CountryRequest::Get { country }) => {
                let tag = country.to_string();
                if !self.country_known(&tag) {
                    return Some(Err(country_checks::not_found(&tag)));
                }
                let mut country = json!({
                    "tag": tag, "treasury": 0.0, "manpower": 0, "max_manpower": 0, "stability": 0.0, "prestige": 0.0,
                    "power": {"adm": 0, "dip": 0, "mil": 0}, "wars": [], "relations": [],
                    "technology": {"adm": 3, "dip": 3, "mil": 3}, "ideas": [], "governing_capacity": {"used": 0.0, "max": 0.0},
                    "inflation": 0.0, "mercantilism": 0.0, "loans": {"count": 0, "ducats": 0.0}, "rebels": [],
                    "ruler": null, "heir": null, "consort": null, "legitimacy": null, "corruption": 0.0, "absolutism": 0.0,
                    "army_professionalism": 0.0, "army_tradition": 0.0, "navy_tradition": 0.0, "named_modifiers": [],
                });
                if let (Some(fields), Value::Object(all)) = (self.countries.get(&tag), &mut country) {
                    all.extend(fields.clone());
                }
                Ok(country)
            }
            Request::Country(CountryRequest::Hostile { country, other }) => {
                let (a, b) = (country.to_string(), other.to_string());
                let unknown = [&a, &b].into_iter().find(|t| !self.country_known(t)).cloned();
                match unknown {
                    Some(unknown) => Err(country_checks::not_found(&unknown)),
                    None => Ok(json!(self.hostile(&a, &b))),
                }
            }
            Request::Country(CountryRequest::Opinion { of, toward }) => {
                let (of, toward) = (of.to_string(), toward.to_string());
                if let Some(unknown) = [&of, &toward].into_iter().find(|t| !self.country_known(t)) {
                    return Some(Err(country_checks::not_found(unknown)));
                }
                match country_checks::of_itself(&of, &toward) {
                    Some(refusal) => Err(refusal),
                    None => Ok(self.opinion_json(&of, &toward)),
                }
            }
            Request::Country(CountryRequest::Opinions { toward }) => {
                let toward = toward.to_string();
                if !self.country_known(&toward) {
                    return Some(Err(country_checks::not_found(&toward)));
                }
                let row = |of: &String| {
                    let mut o = self.opinion_json(of, &toward);
                    if let Value::Object(fields) = &mut o {
                        fields.remove("toward");
                        fields.remove("parts");
                        if let Some(of) = fields.remove("of") {
                            fields.insert("country".into(), of);
                        }
                    }
                    o
                };
                Ok(Value::Array(self.known_countries().iter().filter(|of| **of != toward).map(row).collect()))
            }
            Request::Province(ProvinceRequest::List { provinces }) => {
                let row = |p: &Place| json!({"id": p.id, "kind": p.kind, "visible": p.visible, "owner": p.owner, "controller": p.controller.clone().or_else(|| p.owner.clone())});
                Ok(Value::Array(match provinces {
                    Some(ids) => ids.0.iter().filter_map(|ProvinceId(id)| self.provinces.iter().find(|p| p.id == *id)).map(row).collect(),
                    None => self.provinces.iter().map(row).collect(),
                }))
            }
            Request::Province(ProvinceRequest::Get { province: ProvinceId(id) }) => self.province(*id).map(|p| self.province_json(p)),
            Request::Province(ProvinceRequest::Neighbors { province: ProvinceId(id) }) => {
                let id = *id;
                self.province(id).map(|_| {
                    let list: Vec<Value> = if self.passable(id) {
                        self.neighbors(id).into_iter().filter(|(n, _)| self.passable(*n)).map(|(n, strait)| json!({"province": n, "strait": strait})).collect()
                    } else {
                        Vec::new()
                    };
                    Value::Array(list)
                })
            }
            Request::Army(ArmyRequest::Get { army: ArmyId(id) }) => {
                self.actor_for(as_country).and_then(|actor| self.own(&actor, *id).map(|a| self.army_json(a, &actor)))
            }
            Request::Army(ArmyRequest::List {}) => self
                .actor_for(as_country)
                .map(|actor| Value::Array(self.armies.iter().filter(|a| a.owner == actor).map(|a| self.army_json(a, &actor)).collect())),
            Request::Army(ArmyRequest::At { province: ProvinceId(id) }) => {
                let id = *id;
                let player = self.player();
                // None under fog, as the game shows the player.
                self.province(id).map(|p| {
                    let seen = |a: &&Army| p.visible && a.province == Some(id) && a.kind == "army";
                    Value::Array(self.armies.iter().filter(seen).map(|a| self.army_json(a, &player)).collect())
                })
            }
            Request::Army(ArmyRequest::Selected {}) => {
                let player = self.player();
                match self.selected {
                    Some(id) => self.own_land(&player, id).map(|a| json!(a.id)).map_err(|_| army_checks::none_selected()),
                    None => Err(army_checks::panel_not_open()),
                }
            }
            Request::Army(ArmyRequest::RouteTo { army: ArmyId(id), province: ProvinceId(to) }) => {
                self.actor_for(as_country).and_then(|actor| self.routable(&actor, *id).and_then(|a| self.route_from(a, *to, false).map(|r| json!(r))))
            }
            Request::Army(ArmyRequest::CanStep { army: ArmyId(id), from: ProvinceId(from), to: ProvinceId(to) }) => self
                .actor_for(as_country)
                .and_then(|actor| self.own_land(&actor, *id).map(|_| json!(self.passable(*to) && self.neighbors(*from).iter().any(|(n, _)| *n == *to)))),
            Request::Army(ArmyRequest::CanAttack { army: ArmyId(id), target: ArmyId(target) }) => {
                let player = self.player();
                self.own_land(&player, *id).and_then(|own| {
                    let other = self.seen(*target)?;
                    Ok(json!(other.id != own.id && self.hostile(&player, &other.owner)))
                })
            }
            Request::Army(ArmyRequest::Move { army: ArmyId(id), province: ProvinceId(to), transports: _ }) => {
                let (id, to) = (*id, *to);
                let route = self.actor_for(as_country).and_then(|actor| self.movable(&actor, id).and_then(|a| self.route_from(a, to, true)));
                route.map(|route| {
                    if let Some(a) = self.armies.iter_mut().find(|a| a.id == id) {
                        a.route_by = (!route.is_empty()).then(|| "this_mod".into());
                        a.route = route;
                    }
                    Value::Null
                })
            }
            Request::Army(ArmyRequest::Stop { army: ArmyId(id) }) => {
                let id = *id;
                self.actor_for(as_country).and_then(|actor| self.stoppable(&actor, id).map(|_| ())).map(|()| {
                    if let Some(a) = self.armies.iter_mut().find(|a| a.id == id) {
                        a.route.clear();
                        a.route_by = None;
                    }
                    Value::Null
                })
            }
            Request::Script(
                script @ (ScriptRequest::Flag { .. }
                | ScriptRequest::SetFlag { .. }
                | ScriptRequest::ClearFlag { .. }
                | ScriptRequest::Variable { .. }
                | ScriptRequest::SetVariable { .. }),
            ) => {
                let date = self.current_date(calendar);
                self.script(script, date)
            }
            _ => return None,
        })
    }

    /// A flag or a variable read or set, kept by its scope and name: a flag
    /// set on the current session date (or the world's date before days
    /// advance), a variable in thousandths, as the game keeps them. The
    /// scope's country or province must be the world's; a monarch is taken to
    /// be there.
    fn script(&mut self, request: &ScriptRequest, date: Value) -> Result<Value, Error> {
        let (scope, name, use_, what) = match request {
            ScriptRequest::Flag { scope, name } | ScriptRequest::SetFlag { scope, name } | ScriptRequest::ClearFlag { scope, name } => {
                (scope, name.as_str(), Use::Flag, "flag")
            }
            ScriptRequest::Variable { scope, name } | ScriptRequest::SetVariable { scope, name, .. } => (scope, name.as_str(), Use::Variable, "variable"),
            _ => unreachable!("handled by caller match"),
        };
        script_checks::scope(use_, scope.kind(), *scope == Scope::Global(true))?;
        script_checks::name(what, name)?;
        match scope {
            Scope::Country(tag) | Scope::Ruler(tag) | Scope::Heir(tag) | Scope::Consort(tag) if !self.country_known(&tag.to_string()) => {
                return Err(country_checks::not_found(&tag.to_string()));
            }
            Scope::Province(ProvinceId(id)) => {
                self.province(*id)?;
            }
            _ => {}
        }
        let key = format!("{}:{name}", serde_json::to_string(scope).unwrap_or_default());
        Ok(match request {
            ScriptRequest::Flag { .. } => match self.flags.get(&key) {
                Some(day) => json!({"set": true, "day": day}),
                None => json!({"set": false, "day": null}),
            },
            ScriptRequest::SetFlag { .. } => {
                self.flags.insert(key, date);
                Value::Null
            }
            ScriptRequest::ClearFlag { .. } => {
                self.flags.remove(&key);
                Value::Null
            }
            ScriptRequest::Variable { .. } => match self.variables.get(&key) {
                Some(value) => json!({"set": true, "value": value}),
                None => json!({"set": false, "value": 0.0}),
            },
            ScriptRequest::SetVariable { value, .. } => {
                script_checks::value(*value)?;
                self.variables.insert(key, (value * 1000.0).round() / 1000.0);
                Value::Null
            }
            _ => unreachable!("handled by caller match"),
        })
    }
}

/// A date as Lua has it, from its text.
fn date(text: &str) -> Value {
    match eu4_harmony_remote::Date::parse(text) {
        Some(d) => eu4_harmony_remote::form::as_lua(|| serde_json::to_value(d)).unwrap_or(Value::Null),
        None => Value::String(text.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_remote::Code;

    /// Castile: Toledo between Madrid and Valencia, Seville off by a strait
    /// over a sea; Granada hostile.
    fn spain() -> World {
        World::new(json!({
            "player": "CAS",
            "hostile": [["CAS", "GRA"]],
            "provinces": [
                {"id": 217, "name": "Madrid", "owner": "CAS", "neighbors": [219]},
                {"id": 219, "name": "Toledo", "owner": "CAS", "neighbors": [220]},
                {"id": 220, "name": "Valencia", "owner": "ARA"},
                {"id": 223, "name": "Granada", "owner": "GRA", "straits": [219]},
                {"id": 1300, "kind": "sea", "neighbors": [217]},
            ],
            "armies": [
                {"id": 1, "owner": "CAS", "province": 217, "regiments": 10},
                {"id": 2, "owner": "GRA", "province": 223, "regiments": 6, "route": [219]},
            ],
            "selected": 1,
        }))
        .unwrap()
    }

    fn ask_as(world: &mut World, capability: &str, as_country: Option<CountryTag>, mut args: Value) -> Result<Value, Error> {
        let map = args.as_object_mut().expect("request args must be a JSON object");
        // Remote control JSON encodes army IDs as decimal strings.
        for key in ["army", "target"] {
            if let Some(n) = map.get(key).and_then(Value::as_u64) {
                map.insert(key.into(), Value::String(n.to_string()));
            }
        }
        map.insert("capability".into(), Value::String(capability.into()));
        let request = eu4_harmony_remote::request_from_fields(map.clone()).unwrap_or_else(|e| panic!("invalid test request {capability}: {e}"));
        let answer = world.answer(&request, as_country, crate::fake::Calendar::default()).unwrap();
        if let Ok(value) = &answer {
            crate::fake::check(capability, value).unwrap();
        }
        answer
    }

    fn ask(world: &mut World, capability: &str, args: Value) -> Result<Value, Error> {
        ask_as(world, capability, None, args)
    }

    #[test]
    fn the_world_answers_with_the_game_s_shapes() {
        let mut w = spain();
        let cases = [
            ("session.get", json!({})),
            ("country.get", json!({"country": "CAS"})),
            ("country.hostile", json!({"country": "CAS", "other": "GRA"})),
            ("country.opinion", json!({"of": "CAS", "toward": "GRA"})),
            ("country.opinions", json!({"toward": "CAS"})),
            ("province.list", json!({})),
            ("province.get", json!({"province": 219})),
            ("province.neighbors", json!({"province": 219})),
            ("army.get", json!({"army": 1})),
            ("army.list", json!({})),
            ("army.at", json!({"province": 217})),
            ("army.selected", json!({})),
            ("army.route_to", json!({"army": 1, "province": 219})),
            ("army.can_step", json!({"army": 1, "from": 217, "to": 219})),
            ("army.can_attack", json!({"army": 1, "target": 2})),
            ("army.move", json!({"army": 1, "province": 219})),
            ("army.stop", json!({"army": 1})),
            ("script.set_flag", json!({"scope": {"country": "CAS"}, "name": "f"})),
            ("script.flag", json!({"scope": {"country": "CAS"}, "name": "f"})),
            ("script.clear_flag", json!({"scope": {"country": "CAS"}, "name": "f"})),
            ("script.set_variable", json!({"scope": {"country": "CAS"}, "name": "v", "value": 1.25})),
            ("script.variable", json!({"scope": {"country": "CAS"}, "name": "v"})),
        ];
        for (capability, args) in cases {
            ask(&mut w, capability, args).unwrap_or_else(|e| panic!("{capability}: {e}"));
        }
        assert_eq!(ask(&mut w, "session.get", json!({})).unwrap()["date"], json!({"year": 1444, "month": 11, "day": 11}));
        assert_eq!(ask(&mut w, "army.selected", json!({})).unwrap(), json!(1));
    }

    #[test]
    fn routes_go_over_land_and_straits_and_orders_set_them() {
        let mut w = spain();
        assert_eq!(ask(&mut w, "army.route_to", json!({"army": 1, "province": 223})).unwrap(), json!([219, 223]));
        assert_eq!(ask(&mut w, "army.route_to", json!({"army": 1, "province": 217})).unwrap(), json!([]));
        assert_eq!(ask(&mut w, "army.route_to", json!({"army": 1, "province": 1300})).unwrap_err().code, Code::NotFound);
        let neighbors = ask(&mut w, "province.neighbors", json!({"province": 219})).unwrap();
        assert_eq!(neighbors, json!([{"province": 217, "strait": false}, {"province": 220, "strait": false}, {"province": 223, "strait": true}]));
        assert_eq!(ask(&mut w, "army.can_step", json!({"army": 1, "from": 217, "to": 219})).unwrap(), json!(true));
        assert_eq!(ask(&mut w, "army.can_step", json!({"army": 1, "from": 217, "to": 220})).unwrap(), json!(false));
        let listed = ask(&mut w, "province.list", json!({"provinces": [223, 1, 217]})).unwrap();
        assert_eq!(listed.as_array().unwrap().iter().map(|p| p["id"].clone()).collect::<Vec<_>>(), vec![json!(223), json!(217)]);
        assert_eq!(ask(&mut w, "army.can_attack", json!({"army": 1, "target": 2})).unwrap(), json!(true));
        ask(&mut w, "army.move", json!({"army": 1, "province": 220})).unwrap();
        let army = ask(&mut w, "army.get", json!({"army": 1})).unwrap();
        assert_eq!((army["route"].clone(), army["route_by"].clone()), (json!([219, 220]), json!("this_mod")));
        ask(&mut w, "army.stop", json!({"army": 1})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 1})).unwrap()["route"], json!([]));
        // Another country's army: seen where it is, its route not read, not ours to get.
        let at = ask(&mut w, "army.at", json!({"province": 223})).unwrap();
        assert_eq!((at[0]["id"].clone(), at[0]["route"].clone()), (json!(2), json!([])));
        assert_eq!(ask(&mut w, "army.get", json!({"army": 2})).unwrap_err().code, Code::NotFound);
        assert_eq!(ask(&mut w, "country.hostile", json!({"country": "GRA", "other": "CAS"})).unwrap(), json!(true));
        assert_eq!(ask(&mut w, "country.get", json!({"country": "ZZZ"})).unwrap_err().code, Code::NotFound);
    }

    #[test]
    fn the_world_answers_what_countries_think_of_each_other() {
        let mut w = World::new(json!({
            "player": "CAS",
            "opinions": [{"of": "ARA", "toward": "CAS", "opinion": 120, "trust": 80, "favors": 10.0, "parts": [{"text": "Royal marriage", "value": 25}]}],
        }))
        .unwrap();
        let ara = ask(&mut w, "country.opinion", json!({"of": "ARA", "toward": "CAS"})).unwrap();
        assert_eq!((ara["opinion"].clone(), ara["trust"].clone(), ara["parts"][0]["value"].clone()), (json!(120), json!(80), json!(25)));
        // A pair the world leaves out thinks nothing of each other.
        let cas = ask(&mut w, "country.opinion", json!({"of": "CAS", "toward": "ARA"})).unwrap();
        assert_eq!((cas["opinion"].clone(), cas["trust"].clone()), (json!(0), json!(50)));
        assert_eq!(
            ask(&mut w, "country.opinions", json!({"toward": "CAS"})).unwrap(),
            json!([{"country": "ARA", "opinion": 120, "aggressive_expansion": 0.0, "trust": 80, "favors": 10.0}])
        );
        let e = ask(&mut w, "country.opinion", json!({"of": "CAS", "toward": "CAS"})).unwrap_err();
        assert_eq!(e.message, country_checks::of_itself("CAS", "CAS").unwrap().message);
    }

    #[test]
    fn the_world_refuses_as_the_core_does() {
        let mut w = World::new(json!({
            "player": "CAS",
            "hostile": [["CAS", "GRA"]],
            "provinces": [
                {"id": 217, "owner": "CAS", "neighbors": [219]},
                {"id": 219, "owner": "CAS", "neighbors": [300]},
                {"id": 300, "owner": "GRA", "visible": false},
                {"id": 1300, "kind": "sea", "neighbors": [217]},
            ],
            "armies": [
                {"id": 1, "owner": "CAS", "province": 217, "regiments": 10},
                {"id": 2, "owner": "GRA", "province": 219, "regiments": 6},
                {"id": 3, "owner": "CAS", "kind": "navy", "province": 1300},
                {"id": 4, "owner": "CAS", "province": 219, "regiments": 4, "sieging": true, "blocked": ["assaulting"]},
                {"id": 5, "owner": "GRA", "province": 300, "regiments": 3},
                {"id": 6, "owner": "CAS", "province": 217},
                {"id": 7, "owner": "CAS", "province": 217, "regiments": 4, "blocked": ["attached"]},
                {"id": 8, "owner": "CAS", "province": 217, "regiments": 4, "blocked": ["has_followers"]},
                {"id": 9, "owner": "CAS", "province": 217, "regiments": 4, "exiled": true},
                {"id": 10, "owner": "CAS", "province": 217, "regiments": 4, "blocked": ["exiled"]},
                {"id": 11, "owner": "CAS", "province": 217, "regiments": 4, "sieging": true},
                {"id": 12, "owner": "CAS", "province": 217, "regiments": 4, "blocked": ["sieging"]},
                {"id": 13, "owner": "CAS", "province": 217, "regiments": 4, "mission": "drill"},
                {"id": 14, "owner": "CAS", "province": 217, "regiments": 4, "movement_locked": true, "route": [219, 300]},
                {"id": 15, "owner": "CAS", "province": 217, "regiments": 4, "attached_to": 1},
            ],
        }))
        .unwrap();
        let mut refused = |capability: &str, request: Value| {
            let e = ask(&mut w, capability, request).unwrap_err();
            (e.code, e.message)
        };
        let words = |e: Error| (e.code, e.message);
        assert_eq!(refused("army.get", json!({"army": 2})), words(army_checks::not_own(2)));
        assert_eq!(refused("country.get", json!({"country": "ZZZ"})), words(country_checks::not_found("ZZZ")));
        assert_eq!(refused("province.get", json!({"province": 9})), words(province_checks::not_found(9)));
        assert_eq!(refused("army.move", json!({"army": 3, "province": 217})), words(army_checks::not_land()));
        assert_eq!(refused("army.move", json!({"army": 4, "province": 217})).1, "army is assaulting a fort");
        assert_eq!(refused("army.stop", json!({"army": 6})).1, "army has no regiments");
        assert_eq!(refused("army.move", json!({"army": 7, "province": 219})).1, "army is attached to another army");
        assert_eq!(refused("army.stop", json!({"army": 7})).1, "army is attached to another army");
        assert_eq!(refused("army.route_to", json!({"army": 1, "province": 1300})), words(army_checks::no_route(1300)));
        assert_eq!(refused("army.can_attack", json!({"army": 1, "target": 5})), words(army_checks::not_seen(5)));
        assert_eq!(refused("army.selected", json!({})), words(army_checks::panel_not_open()));
        // Legacy has_followers wire values do not block ordering the lead army.
        ask(&mut w, "army.move", json!({"army": 8, "province": 219})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 8})).unwrap()["route"], json!([219]));
        ask(&mut w, "army.stop", json!({"army": 8})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 8})).unwrap()["route"], json!([]));
        // Exiled armies expose exiled=true and remain orderable (including legacy blocked=["exiled"]).
        assert_eq!(ask(&mut w, "army.get", json!({"army": 9})).unwrap()["exiled"], json!(true));
        ask(&mut w, "army.move", json!({"army": 9, "province": 219})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 9})).unwrap()["route"], json!([219]));
        ask(&mut w, "army.stop", json!({"army": 9})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 9})).unwrap()["route"], json!([]));
        assert_eq!(ask(&mut w, "army.get", json!({"army": 10})).unwrap()["exiled"], json!(true));
        assert_eq!(ask(&mut w, "army.get", json!({"army": 10})).unwrap()["blocked"], json!([]));
        ask(&mut w, "army.move", json!({"army": 10, "province": 219})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 10})).unwrap()["route"], json!([219]));
        // Non-assaulting besieging armies expose sieging=true and remain orderable (including legacy blocked=["sieging"]).
        assert_eq!(ask(&mut w, "army.get", json!({"army": 11})).unwrap()["sieging"], json!(true));
        ask(&mut w, "army.move", json!({"army": 11, "province": 219})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 11})).unwrap()["route"], json!([219]));
        ask(&mut w, "army.stop", json!({"army": 11})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 11})).unwrap()["route"], json!([]));
        assert_eq!(ask(&mut w, "army.get", json!({"army": 12})).unwrap()["sieging"], json!(true));
        assert_eq!(ask(&mut w, "army.get", json!({"army": 12})).unwrap()["blocked"], json!([]));
        ask(&mut w, "army.move", json!({"army": 12, "province": 219})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 12})).unwrap()["route"], json!([219]));
        // Native missions expose `mission` and do not block move/stop/route_to.
        assert_eq!(ask(&mut w, "army.get", json!({"army": 13})).unwrap()["mission"], json!("drill"));
        ask(&mut w, "army.move", json!({"army": 13, "province": 219})).unwrap();
        ask(&mut w, "army.stop", json!({"army": 13})).unwrap();
        // Movement-locked armies refuse stop, derive deprecated blocked=["movement_locked"], and route/move after the locked first step.
        assert_eq!(ask(&mut w, "army.get", json!({"army": 14})).unwrap()["blocked"], json!(["movement_locked"]));
        assert_eq!(ask(&mut w, "army.stop", json!({"army": 14})).unwrap_err().message, "army movement is locked");
        assert_eq!(ask(&mut w, "army.route_to", json!({"army": 14, "province": 217})).unwrap(), json!([219, 217]));
        ask(&mut w, "army.move", json!({"army": 14, "province": 217})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 14})).unwrap()["route"], json!([219, 217]));
        ask(&mut w, "army.move", json!({"army": 14, "province": 219})).unwrap();
        assert_eq!(ask(&mut w, "army.get", json!({"army": 14})).unwrap()["route"], json!([219]));
        // Dedicated `attached_to` derives deprecated blocked=["attached"], blocks move/stop, while read-only route_to still succeeds.
        assert_eq!(ask(&mut w, "army.get", json!({"army": 15})).unwrap()["attached_to"], json!(1));
        assert_eq!(ask(&mut w, "army.get", json!({"army": 15})).unwrap()["blocked"], json!(["attached"]));
        assert_eq!(ask(&mut w, "army.move", json!({"army": 15, "province": 219})).unwrap_err().message, "army is attached to another army");
        assert_eq!(ask(&mut w, "army.route_to", json!({"army": 15, "province": 219})).unwrap(), json!([219]));
        // Under fog the player sees no army there.
        assert_eq!(ask(&mut w, "army.at", json!({"province": 300})).unwrap(), json!([]));
        assert_eq!(ask(&mut w, "army.can_attack", json!({"army": 1, "target": 2})).unwrap(), json!(true));
    }

    #[test]
    fn a_world_not_of_the_game_s_shapes_is_refused() {
        assert!(World::new(json!({"armies": [{"id": 1, "owner": "CAS", "kind": "fleet"}]})).unwrap_err().contains("army 1"));
        assert!(World::new(json!({"countries": {"CAS": {"treasure": 5}}})).unwrap_err().contains("treasure is no field of eu4.Country"));
        assert!(World::new(json!({"provinces": [{"id": 1, "nieghbors": []}]})).unwrap_err().contains("nieghbors"));
    }

    #[test]
    fn acting_as_another_country_queries_and_orders_that_countrys_armies() {
        let mut w = spain();
        let gra = Some(CountryTag(*b"GRA"));
        let listed = ask_as(&mut w, "army.list", gra, json!({})).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["id"], 2);
        assert_eq!(listed[0]["route"], json!([219]));
        assert_eq!(ask_as(&mut w, "army.get", gra, json!({"army": 2})).unwrap()["owner"], "GRA");
        assert_eq!(ask_as(&mut w, "army.get", gra, json!({"army": 1})).unwrap_err().message, army_checks::not_own(1).message);
        assert_eq!(ask_as(&mut w, "army.list", Some(CountryTag(*b"ZZZ")), json!({})).unwrap_err().message, country_checks::not_found("ZZZ").message);
        // Unmodeled capabilities still return None even with an unknown as_country tag.
        let mon = eu4_harmony_remote::request_from_json(r#"{"capability":"monument.list"}"#).unwrap();
        assert!(w.answer(&mon, Some(CountryTag(*b"ZZZ")), crate::fake::Calendar::default()).is_none());
    }
}
