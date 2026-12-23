# Requests may switch acting country as the game or from extensions, while objective world queries stay separate from country panels

Most capabilities in Harmony's catalogue are bound to a single country (`Session` / `Ctx`)—originally the country the player plays, or the country in view in observe mode (ADR observe-mode-acts-as-the-country-in-view). As a result, dozens of capabilities whose underlying game state and commands already take a country pointer could only read or act for the player's own country. At the same time, world-wide objective queries (such as every great project in the world) and overlord actions on subject provinces (which EU4 natively permits for the player) represent distinct concepts that should not be conflated.

This decision establishes three clean, non-overlapping layers across the capability catalogue, preserving full backward compatibility for existing Lua extensions and remote clients:

1. **Objective world queries (`world` capabilities)**:
   - World-level reads (such as `province.list`, `province.get`, `country.get`, and `monument.all`) return objective game state without mixing in action-panel `Choice` (`can`/`reasons`/`cost`) fields, and work even in observe mode with no country in view.
   - Where filtering by country is useful (such as `monument.all`), optional `country: Option<CountryTag>` and `include_subjects: Option<bool>` filter the result.
   - Under `View::Full` (Lua extensions and remote `--as-game`), reads are unrestricted by fog of war or terra incognita. Under `View::Player` (`--as-player`), entries in undiscovered provinces or hidden panels are omitted or nulled.
2. **Request-level acting country (`game.as(tag)` / `--as-country`)**:
   - Requests carry an `Acting` envelope (`role: As`, `country: Option<CountryTag>`), serialized as optional top-level `"as_country": "TAG"` beside `"as"`.
   - **Restrictions apply only to remote requests acting as the player (`As::Player`)**: specifying `as_country` as the player is refused centrally with `as_the_game`. Lua extensions (`Caller::Extension`) and remote requests acting as the game (`--as-game`) may specify any valid country tag, and continue to read `View::Full`.
   - Audited country capabilities use the `country` place (`place::Country`, `as_country: true`). Capabilities tied to human-player UI state or human fog-of-war enforcement (`offer.*`, `question.*`, `army.selected`, `army.at`, `army.can_attack`, `building.panel`, `siege.bombard`, `siege.naval_bombard`, `siege.assault`, `siege.sorties`, `trade.*`) stay `game` (`place::Game`, `as_country: false`) and refuse `as_country` with `invalid_argument`.
   - In Lua, `game.as(tag)` returns a lightweight country-scoped proxy exposing every group and capability with `as_country: true`; existing `game.<group>.<action>(...)` calls remain unchanged.
3. **Overlord-on-behalf-of-subject actions (`include_subjects`)**:
   - Where EU4 natively lets an overlord inspect or act on a direct subject's provinces using the overlord's own resources (such as `building.candidates`, `monument.list`, `monument.upgrade`, `monument.evaluate_move`, `monument.move`, `monument.constructions`, `monument.cancel`, `monument.boost`), panel queries consistently use optional `include_subjects: Option<bool>` (defaulting to `false` for backward compatibility) and action capabilities cover the acting country's own and direct subjects' provinces, deferring legality to the game's native checks. This works uniformly for `--as-player`, `--as-game`, and Lua extensions.

## Considered Options

- **Mixing `country` and `scope` filters into action-panel capabilities like `monument.list`**: Putting `country` and `scope = "all"` directly onto `monument.list` creates two overlapping ways to query another country (`monument.list({ country = "MNG" })` vs `game.as("MNG").monument.list()`), evaluates irrelevant `can = false` choices for every foreign monument, fails in observe mode with no country in view, and invents a third scope convention alongside `include_subjects`.
- **Enabling `game.as(tag)` for only one group (`monument`)**: Exposing a top-level `game.as(tag)` entry point with only a single group leaves modders surprised when `army`, `institution`, `government`, `estate`, and other country groups are absent. Auditing and migrating all pure-country groups together makes `game.as(tag)` immediately coherent across the catalogue.
- **Enabling `as_country` blindly on every `place::Game` capability**: A small set of `place::Game` capabilities touch human-only UI state (`offer`, `question`, `army.selected`) or enforce human fog of war (`siege` orders, `army.can_attack`). Keeping an explicit `place::Country` vs `place::Game` split prevents subtle misbehavior and keeps `describe`, `wiki`, and `eu4-harmony types` exact.

## Consequences

- Existing Lua extension calls (`game.<group>.<action>(...)`) and remote JSON/CLI requests remain 100% backward compatible.
- Modders have one clear rule: objective world facts come from `world` capabilities (`monument.all`, `province.list`, `country.get`), acting as any country uses `game.as("TAG").<group>.<action>(...)`, and overlord subject inclusion consistently uses `include_subjects = true`.
- `eu4-harmony-remote` exposes `Acting`, `place::Country`, and `Capability::as_country`; `eu4-harmony game` adds `--as-country <TAG>`; `eu4-harmony types` generates `eu4.CountryGame` covering all audited country groups.
