# The monthly update, and what of it could run on several threads

## What it runs, in order

`0x75d690` (`0x75d690`..`0x75e189`), its phases separated by the check for a frame inside a day (`0x769ea0`, with a code for each place: `0x10d5`, `0x10f8` and others):

| Phase | Where | ms a month (sampled) |
| --- | --- | --- |
| The Empire, imperial influence (`0x7019e0`, "SetImperialInfluence %d", `empirebase.cpp`) and others before | `0x75d6b7`..`0x75d913` | small |
| A parallel stage (`0x780880`, through the pool's `0x179e90`) | `0x75d94f` | about 4 |
| **Every province's month**: `0x9f35c0` for each province of `[world+0x1cd8]` (count `+0x1ce4`), the frame check every 50 | `0x75d9e8`..`0x75da23` | about 55 |
| A loop over `[world+0x1c90]`..`+0x1c98` with random draws (`0x14c71b0`, `0x75f630`) | `0x75da45`..`0x75dc35` | small |
| Three parallel stages (`0x77e9e0`, `0x77ee90`, `0x780d30`) | `0x75dc85`..`0x75dccd` | about 3 |
| **Every country's month**: `0x2f36c0` for each country of `[world+0x1ce8]`..`+0x1cf0` from the second, the frame check every 5 | `0x75dd30`..`0x75dd77` | about 152 |
| Loops over `0x3c2750`, `0x9c0a0` and others | `0x75de20`..`0x75e05f` | about 4 |
| `0x763470` → `0x3bc640` → `0xd54600`, sets of modifiers added (S10) | `0x75e07a` | about 18 |

### Parallel country monthly stage (`0x77e9e0` → `0x2f2f20`)

The first of the three mid-month parallel stages (`0x77e9e0`) dispatches task vtable `0x1caf930` (`+0x10` = `0x789390`, also reached via `0x789220` / `0x1caf9c0` → `0x789300`) through a fork-join work set (`0x1798a0` → `0x179e90`) across the engine's `"Short Task"` worker pool (`0x17a200`) to run `0x2f2f20(country, random_table)` for every country. Inside `0x2f2f20`, the loop over the country's government mechanics (`country+0x1420`) adds each mechanic power's monthly growth (`0x7b51a0`) through `0x7b9a60`. When a power crosses its `min` or `max` bound, `0x7b9a60` immediately executes `on_min_reached` (`+0xd8`) or `on_max_reached` (`+0xa0`) on that pool worker thread. Scripts there (both vanilla mechanics such as `parliament_vs_monarchy` / `cultural_disunity` and modded mechanics) can fire `country_event` → `0x6f4f40` → `0x828c00` (`CEventWindow` `0x10b9a50` → `0x10ba1a0`) and thus reach `0x1596660` (`SetRenderTarget` / `BeginScene`) from a `"Short Task"` pool worker rather than the thread that called `0x758430`.

## A country's month

`0x2f36c0` (18 KB, `0x2f36c0`..`0x2f7e81`), about 152 ms over the countries of `[world+0x1ce8]`..`+0x1cf0` (all 1,380 tag slots in vanilla 1.37.5, starting from index 1; 118 of them living in the sampled 1780 save, [country-knowledge.md](../countries/country-knowledge.md)); a long row of the country's monthly business, each step small. Dead countries still enter `0x2f36c0` and run early modifier/diplomacy maintenance before exiting. By its sampled cost, a month a game day over the run:

| Step | ms a day | What it is |
| --- | --- | --- |
| `0x18f040` → `0x122790` | 0.83 | The AI's budget, set once a month ([ai.md](../ai/ai.md), "A day of the AI"); calls `0x36a540` ~3 times per living country, which calls `0x34a7f0` with its use-cache flag set to 0, bypassing `country+0x990c` and re-running `0x34af20` |
| `0x327dc0` (`country.cpp:10766`) | 0.56 | The country's modifiers made again; resets `country+0x28c8` via `0x93ae10` + `0x939ef0` unconditionally at `0x327f7f` before the early-return checks (running for both living and dead countries) and again at `0x93d146` (`0x93d130`) on the full path, even when the set is already empty and idle (`state == 0`, `owner == *cached_data`, `by_modifier == 1`, `COPIES` and `ADDED` empty) |
| `0x302ee0` | 0.38 | Cores lost: a core not owned nor fought over for years is dropped ("CORELOSS"); for each non-owned core province, scans three province history containers (`+0x88..+0x90`, recursive `0x9fa230`, `+0xa0..+0xa8`) around `0x302ff2` and `0x303114` to obtain `(last_lost_date, last_core_date)` |
| `0x2f9c50` | 0.34 | Not read; its own code |
| `0x329140` | 0.28 | Each unit's month (`0xd3efd0` for each) |
| `0x4109f0` | 0.24 | Mercenary companies no longer available ("MERCENARY_COMPANY_UNAVAILABLE"); `0x411270` (`0x4112d0`) evaluates `0x8fcc00` before testing membership in `country+0x23f0` (count at `+0x23fc`) |
| `0x38b070` | 0.1 to 0.2 | `UpdateTradeNodes`: rebuilds the country's active trade-node vector (`country+0x2368..+0x2370`) by walking every trade node's member list (stride `0xc`) and checking presence via random indexing into `country+0x1510` (the 99 KB relation array), rather than reading the country's trade-power transfer map at `country+0x14f8+0xe0` |
| `0x28ab40` | 0.1 to 0.2 | Updates timed diplomatic actions by scanning all 1,379 relation slots (in vanilla 1.37.5) in `country+0x1510`, even though `rel[i]` maps identically to `(diplo, i)` and the action slots live compactly in `*(diplo+0x38)` (33 KB) |
| `0x2f40e0`..`0x2f4220` (`0xa675b0`, `0xa67550`, `0xa70000`) | 0.1 to 0.2 | Monthly relation maintenance loop inside `0x2f36c0`: iterates all relation slots (`country+0x1510..+0x1518`) and invokes truce expiry (`0xa675b0`), decay-timer ticking (`0xa67550`), and opinion-modifier updates (`0xa70000`); slots with zero opinion modifiers (`op_count == 0`) have no opinion entries for `0xa70000` to visit. Inside `0xa675b0`, `0xa6fd50(out, &truce_date, i32::from(bonus: i8))` computes the truce expiry date from `rel+0x20` (`truce_date`), `rel+0x24` (`truce_bonus`), and startup defines (`0x233dca8`, `0x233ddac`); when `(rel+0x45 & 1) == 0 && *(u8*)(rel+0x44) == 2 && expiry <= cur_date`, `0xa675b0` is a bit-exact no-op (important on early-timeline mods where `prev_date` is negative and falls below uninitialized default `truce_date`). |
| `0x93e760` | 0.1 to 0.2 | Refreshes the country's cached base army upkeep (`country+0x98f8..+0x990c`) via `0x34af20` → `0x34ac60` (`0x3c6970` + `0xae7230` + `0xae7600`); `0x34af20` is also called from `0x34a7f0` (including top-bar alert refresh `0xdf5860` → `0x36a540` while paused), `0x335360`, and `0x743aa0`, on both the main thread and AI worker threads |
| `0xa6bee0`, `0x2ec1d0` | 0.1 to 0.2 each | Among them the triggered modifiers gained and lost (`0x2ec1d0`, "TRIGMOD", "TRIGMODLOST"). `0x2ec1d0` runs two passes calling `0xd2f6b0(mod_ptr, tag)` (which has no other callers in `eu4.exe`): Pass 1 (`0x2ec221..0x2ec9fb`) scans all triggered modifiers in `0xd2fc40` and appends newly active ones to `country+0x220` (tail `+0x228`, `i32` count `+0x230`); Pass 2 (`0x2eca01..0x2ece7d`) walks `country+0x220` and calls `0xd2f6b0` again, removing false entries through `0x190ad0` (which marks nodes for deferred deletion without decrementing `+0x230` when `*(u8*)(country+0x234) != 0`). |

Besides: messages to the player, a leader dismissed ("DISMISSLEADER"), the Treaty of Tordesillas, harmonized religions, war taxes stopped, the knowledge refreshed (`country.cpp:10641`).

## A province's month

`0x9f35c0` (5.5 KB), about 11 µs a province; in order: a random draw (`0x9f3756`, `province.cpp`), two small updates (`0xa12460`, `0xa12ab0`), `0x9f7a80`, **its modifiers recounted** (`0x9f9500` at `0x9f38d4`, 1.60 of its 1.80 ms a day), then a long row with more random draws (`0x9f3f4f`, `0x9f4115`), a change of owner when due (`0xa00270`, [dependency-teardown.md](../diplomacy/dependency-teardown.md)), its trade, its tax text, its effects (`0xa255d0`). Nationalism / separatism timeout queries reach `0xa08c10` (`CProvince::GetNationalismTimeOut`), which walks province owner history (`+0x88..+0x90`), core history (`+0xa0..+0xa8`), the owner's country history (`owner+0x11c8`), and previous-owner tags (`+0x2dfc`, `+0x2e06`), returning either a fixed timeout date or `current_date + extra_nat * 0x2238` (both when the owner matches the previous-owner separatism slot with the include-current flag set, and when `extra_nat > 0` on a fixed date earlier than `current_date`).

## What stops the loops from running on several threads

- **Random draws.** `0x14c7420` and `0x14c74c0` draw from the game's one generator (`0x2325220`, a Mersenne twister `0x14c71b0`), which the game keeps the same on every machine of a multiplayer game. By direct calls a country's month reaches 2,988 functions, 74 of which draw; a province's 2,821, 70 of which draw. Each country takes the numbers after the countries before it, as many as its own state calls for: on several threads, a country would draw others' numbers.
- **Other objects changed.** The same paths change a province's owner (`0xa00270`, which goes on to the countries, `0x3663b0`, `0x364f10`), run effects and events (`0x76c1a0`), and refresh other countries' knowledge; a later country's month reads what an earlier one changed.

So the two loops cannot run on several threads with the same results; any change to their order is a change to what the game computes, of kind C, and would change every draw after it. Since [ADR random-draws-may-change-hands](../../adr/2026-11-08-random-draws-may-change-hands.md) (2026-11-08) the draws no longer stop it, drawn from a stream for each task ([random.md](random.md)); what each country's or province's month changes of the others still does.


## What a province's modifiers read and write

Watched with the write watch on 2026-11-08 ([what a province's modifiers read and write](../../research/performance-evidence.md)): two calls of `0x9f9500`, each read and written, both made as an army arrived in a province (`0xd3fd30` → `0xd404bf`; the recount is called there too, as when a fort is mothballed, [sieges.md](../military/sieges.md)), not by the month; the function is the same.

- **It writes only its own province**: four of the province's fields (`+0x18dc`, `+0x249c`, `+0x24a0`, `+0x24a4`), a block whose size followed the province (0x2870 bytes for one, 0x1438 for the other; _inferred_ its modifiers' values), a few small blocks (0x160, 0xe0, 0x80 bytes) and blocks it made; no static, no country.
- **It reads** about 17,700 times in 7,300 groups: 1,069 heap blocks, most of 0x20 to 0x50 bytes (_inferred_ the definitions of the modifiers it adds up), 73 places of `eu4.exe`'s data (the world `[0x233fe78]`, `0x1fd4b30`, `0x233ff59`, `0x233d850`), its own fields (`+0x20`, `+0x28`, `+0x468`, `+0x9a8`, `+0x9f0` the most, `+0x1888`, `+0x18d0`..`+0x18dc`, `+0x2490`..`+0x24a4`), another province's `+0x28` (index 146, in both calls), and a country's first word (index 201). The report lists only the 300 largest of a reading call's groups, so what else of other objects it reads is not known.

So the recounts of two provinces write nothing the other writes: run at once, they do not race on what they make. Whether a province's recount in the month reads what the provinces before it in the loop changed (an owner, a building, a country's modifiers) is not shown by one call: it decides between working the recounts out before the loop with the same result and working them out ahead and taking each only when its inputs are unchanged.

## Why a province's recount cannot be worked out before its month

Read on 2026-11-08, before a prototype. In a province's month (`0x9f35c0`, the province in `r13`), the steps just before its recount (`0x9f38d4`) change what the recount reads, the province's own fields, each month:

- **Its gold** (`0xa12460`, "GOLD_DEPLETE_CHANCE", and `0xa12ab0`, "GOLDDEPLETED"), with a random draw, and **its recovery from looting** (`0x9f7a80`, "ProvinceNoMoreLootText", when bit 8 of `[+0x28]+0x228` is set).
- **A progress at `+0x8c8`**, raised each month by the define at `[0x233f16c]` up to 1000 once the date has passed `[0x233f178]` × 24 after `+0x8cc` (`0x9f387f`..`0x9f38c2`); what it is was not followed.
- **Its autonomy's bounds** (`0x715920`, at `0x9f38cc`): `+0x2df0` the least autonomy, from `0xa1a9a0`, and `+0x2df4` the most, 100000 or the define at `[0x233dd24]` when the province is its owner's capital (`+0x14b8`), and `+0x2df8` set ([provinces.md](../provinces/provinces.md): the shown autonomy is the stored one clamped between them).

So a recount worked out before the loop reads them as they were before the month: for every province whose progress, bounds, gold or loot moved, it differs from the game's, every month, not now and then; and a province before it in the loop can change it as well (an owner, by `0xa00270`). Taking a recount made ahead only where none of those changed would save only those provinces, a share not counted, of a bound of 1.6 ms a day (about 2%), and checking it needs the recount's 9 KB structure compared (from `+0x988` to the province's end: two containers, a string and about twenty sets of 0x178 bytes, their vectors moved from the recount's own each time, `0x9f95d0`, `0x329f70`). The owner set it aside.

## Not verified

- That the parts said to draw nothing draw nothing through calls by pointer.
- What `0x9f9500` reads beyond the 300 largest groups; a call of it from the month; whether the provinces before it in the loop change what it reads.
- What `0x2f9c50` and `0xa6bee0` do.
- One save, in observe mode.
