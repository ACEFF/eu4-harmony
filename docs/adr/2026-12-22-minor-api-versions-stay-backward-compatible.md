# Minor API versions stay backward compatible within a major version

`API_VERSION` (written as `api_version` in a mod's manifest and answered by `describe`) now follows major/minor compatibility: a framework providing `M.N` loads any mod written for `M.K` with `K <= N`, and refuses mods targeting a different major version (`M' != M`) or a newer minor version (`K > N`). On the `0.x` line, backward compatibility begins at `0.3` (`0.1` and `0.2` predated breaking changes such as `on_save` -> `save_data` and remain refused by `0.3+`).

This supersedes the `0.x` exact-match rule in [ADR one-capability-catalogue](2026-11-03-one-capability-catalogue.md) and starts with `api_version = "0.4"`, which redesigns `Army` state fields and movement checks while keeping `army.blocked` deprecated rather than removed so existing `0.3` mods continue to load without changes.

## Considered Options

- **Keep exact-string matching during `0.x`**: raising `0.3` to `0.4` would refuse every existing `0.3` mod immediately, even when `0.4` only adds fields and deprecates legacy ones.
- **Require `major == provided.major && minor <= provided.minor` (chosen)**: additive and deprecation-only changes raise the minor version without breaking older mods on the same major line; breaking removals wait for a major bump (such as `1.0`).
- **Remove `army.blocked` immediately in `0.4`**: cleaner schema on day one, but breaks every `0.3` extension still reading `army.blocked` before authors migrate to the dedicated state fields (`in_battle`, `sieging`, `assaulting`, `retreating`, `exiled`, `movement_locked`, `attached_to`, `mission`, `mothballed`).

## Consequences

- `Manifest::built_for` parses `<major>.<minor>` pairs and accepts `req_major == prov_major && prov_minor >= req_minor`.
- `API_VERSION` advances from `"0.3"` to `"0.4"`, and the mod template (`eu4-harmony new`) targets `"0.4"` while existing `"0.3"` mods remain supported.
- `Army` exposes each factual unit state on its own field, `army.route_to` / `army.move` / `army.stop` enforce EU4's native rules independently (allowing read-only routing, ordering armies with native missions, and rerouting movement-locked armies after their locked first step), and `army.blocked` remains deprecated for `0.3` compatibility until the next major API version.
