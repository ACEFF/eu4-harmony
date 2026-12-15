# Harmony

A framework that lets developers extend Europa Universalis IV with Lua scripts, and the mods it loads.

## Language

### Mods and the framework

**Mod**:
What a player subscribes to and enables in the Paradox launcher, that is, a Paradox mod. It may hold only game scripts and assets, or carry an extension as well.
_Avoid_: mod pack

**Harmony mod**:
A mod with a manifest, whether or not it carries an extension.
_Avoid_: framework mod, extension mod

**Extension**:
A mod's Lua scripts, which the framework runs inside the game process in a Lua state of their own. A mod has at most one.
_Avoid_: plugin, module, script mod, DLL mod

**Extension reload**:
Replacing an extension's code and texts with what its files now hold, in the running game, its state carried across through its save data. Only the extension changes; the session goes on.
_Avoid_: reload alone (the game's own `reload` reads a `.gui` file again), hot swap, restart

**Lua state**:
The Lua interpreter the framework gives one extension. Extensions share nothing.
_Avoid_: VM, interpreter on its own, sandbox

**Sandbox**:
What an extension's Lua state can reach: its permitted Lua facilities, its own modules, framework capabilities and the sensitive capabilities declared by its manifest.
_Avoid_: jail, safe mode

**Handler**:
A function an extension gives the framework for one signal, which the framework calls at a safe point; and `save_data`, the framework's question for the extension's data.
_Avoid_: callback, listener, hook

**Task**:
One run of a handler, or of a function an extension starts on its own, that may wait for something, such as an answer from the network, and is taken up again at a later safe point.
_Avoid_: coroutine (that is how it is built), promise, job, thread

**Time limit**:
The longest a task may run without waiting before the framework stops it. Repeated violations stop the extension for the rest of the game.
_Avoid_: budget (remote control's budget is how many requests it answers in one frame), watchdog

**Fake game**:
What `eu4-harmony test` runs a mod's tests against, without the game: the same Lua host, sandbox and time limit, with capability calls checked by the capability catalogue as in the game.
_Avoid_: mock, emulator, test game

**User folder**:
The folder of the player's saves, settings, playset and Harmony files, normally `Documents\Paradox Interactive\Europa Universalis IV`.
_Avoid_: user directory, profile, documents folder

**Data folder**:
An extension's own folder in the user folder, where it keeps files it writes while running, apart from any save.
_Avoid_: data directory, storage, sandbox folder

**Manifest**:
The file that identifies a Harmony mod, declares its capability version and describes the sensitive permissions its extension needs.
_Avoid_: descriptor (that is Paradox's `descriptor.mod`)

**Playset**:
The mods enabled in the Paradox launcher for the next time the game starts.
_Avoid_: load list, mod list

**Framework (Harmony)**:
The program running inside the game process that loads extensions and gives them capabilities. Harmony is its player-facing name; paths and commands use `eu4-harmony`.
_Avoid_: EU4 Harmony where players read it (the name it had before the Workshop release), loader, engine

**Framework files**:
Framework-owned files presented to the game's file system without being written to disk.
_Avoid_: virtual files, framework mod, assets

**Installation**:
The step that makes the game load Harmony: subscribing and copying its proxy, or copying a manual build into the game folder.
_Avoid_: using it for the hooking done at startup

**Developer build**:
A framework build with development tools included, identified as such in its startup report. A player build has none of those tools.
_Avoid_: trace build (an older name, kept in notes written then), debug build (a build without optimizations), test build

**Test game**:
A game started through its holder's claim with a user folder, core and pipe of its own, isolated from player files and the installed framework. It is separate from a mod's tests against the fake game.
_Avoid_: instance (a window's), game copy, slot, sandbox

**Claim**:
A holder's ownership of one test game for the lifetime of that game (created automatically by `cargo xtask game start` and released automatically when the game ends or via `cargo xtask game stop`, or held for a multi-launch scenario run until the run finishes), which keeps its logs and removes its private runtime files on release.
_Avoid_: lock (it survives only in the name of the mutex that guards the claims' record), reservation

**Memory account**:
A development tool that groups the game process's memory by where it lies, using the operating system's process and heap information.
_Avoid_: memory profiler, heap census (that counts the heap's blocks)

**Heap census**:
A development tool that counts live game-heap blocks by allocation site and generation.
_Avoid_: memory profiler, allocation tracker

**Generation**:
The heap census's span of time: one ends at every world reset, and when remote control asks for one to end.

**Leftover**:
A block of the game's heap still live two generations after its own: it outlived two resets of the world it was made in.
_Avoid_: leak (for one block; a leak is what a site's leftovers add up to, session after session)

**Scenario**:
A defined course of play in a real test game, with checks for success and measurements of its result.
_Avoid_: integration test, game test (a test is a mod's, against the fake game)

**Scenario set**:
A named collection of scenarios, each retaining its own outcome. A set may include another set.
_Avoid_: suite, test plan

**Sweep**:
The scenario that asks every capability of the catalogue in every place, with a player's arguments and with values at the edge of their kinds, and checks that each answer is of the capability's shape or a refusal the catalogue has.
_Avoid_: fuzzing (its values are chosen, not random)

**Test mod**:
A Harmony mod of the repository's, under `xtask/src/scenario/mods/`, that a scenario puts in its test game's playset, such as the ones whose extensions go wrong on purpose; it is copied into the claim's folder, never into the player's `mod` folder.
_Avoid_: fixture mod, dummy mod

**Leak run**:
The scenario that plays rounds of sessions on a developer build with the heap census, and the report it writes of what the game's memory kept. The growth scenario plays the same rounds with the memory account only, to measure how much the game grows a round without the census slowing it.

**Quarantine**:
A developer build's keeping of what the framework's repairs let go, filled with a pattern instead of freed, so that the game writing to it or reading it shows the repair let go memory still in use (docs/dev-tools.md).
_Avoid_: guard, sandbox

**Startup**:
What the framework does inside the game process each time the game starts: identify the baseline, hook, load extensions.
_Avoid_: installation

**Startup report**:
The file `report.txt` in the user folder's `eu4-harmony\logs\`, written at every startup and again at every session start and every few minutes: what the framework found and loaded, and how long each extension's handlers have taken so far.
_Avoid_: log (the log is `core.log` beside it, every line in order), status file

**Crash record**:
The two `crash:` lines the framework writes into `core.log` as the game's crash handling begins: what crashed, where, on which thread and at which date, and the calls it was in.
_Avoid_: crash log, crash report (the game's crash reporter is its own program)

**Troubleshooting files**:
The one zip file the About page of the settings window saves on the player's desktop (under 24 MiB, no saves): framework logs, allowlisted game logs (excluding account, multiplayer and chat logs), recent game crash folders and slimmed Harmony/Windows minidumps with module paths redacted, settings and playset (with username paths and player identifiers redacted), and a summary of where they came from.
_Avoid_: diagnostics, dump (a dump is the game's `minidump.dmp`)

**Baseline**:
One particular `eu4.exe` build the framework supports, recognized by where its original sections lie; an exe with that layout is taken as the baseline only when every dependency point holds its bytes. The exe is not hashed.
_Avoid_: version, base exe

**Dependency point**:
One place in the baseline's code or data that the framework relies on: a location, the bytes that should be there, and what the framework changes there (possibly nothing).
_Avoid_: patch point, hook point

**Observer**:
A hook that calls the framework before or after a game function and lets the function itself run as it is. The offline checks check that each forwards at least the arguments its function reads.
_Avoid_: detour (that replaces the function), interceptor, listener

**Repair**:
A defect of the game's own that the framework puts right where the game goes wrong, so that it holds in vanilla's paths too, such as memory a world reset leaks or leaves of a session, the AI changing coalitions on several threads at once, or the overflow in picking a name. Each is a file of its own in one crate of the core, `core/repairs/src/`.
_Avoid_: fix, patch, workaround (where players see them, as on the front page, "bugs fixed" is fine)

**Speed-up**:
One change the framework makes to how the game does its work so that the game runs faster, such as music it knows without reading it at startup, a save's provinces written on several threads, or exact per-search caching of invariant army checks, preserving the game's answers as required by ADR speed-ups-preserve-game-answers. Each lives in `core/speed/src/` (listed in `core/speed/src/lib.rs`) or `core/render/src/` for rendering, composed in `core/app/src/speed_registry.rs`; a developer build can leave any to the game, or check its answers against the game's.
_Avoid_: optimization, fast path, patch

### Capabilities

**Capability**:
One thing the framework lets an extension or a remote client read or change in the game, such as reading an army, ordering a move, adding a button to a panel, or keeping data per save. Extensions and remote clients reach the game only through capabilities, the same ones, named and shaped after what a player sees and does rather than after how the game keeps it.
_Avoid_: API, service, hook

**Capability group**:
The capabilities about one kind of thing, such as armies, provinces or time; the same groups in Lua and in remote control.
_Avoid_: namespace, module

**Capability catalogue**:
The one description of every capability: its group, name, arguments, result and failures, and whether extensions, remote clients or both have it.
_Avoid_: API reference, schema

**Sensitive capability**:
A capability that reaches beyond the game, such as the real time, files or the network. An extension can use one only when its manifest declares it as a permission.
_Avoid_: privilege, dangerous capability

**Permission**:
A sensitive capability as a mod's manifest declares it. In this version the player sees a mod's permissions in the mods window; confirming them is to come.
_Avoid_: grant, right, access

**Frame inside a day**:
A whole frame (`is_normal = 0`) the game runs while a day is still being worked out. It executes no commands and draws no random numbers. With the simulation thread, the OS main thread runs one cooperatively when discrete input arrives (parking the simulation thread briefly at `0x769ea0`) to update the interface and stage the frame.
_Avoid_: inserted frame, nested frame

**Simulation thread**:
The framework thread that runs single-player daily updates (`CWorld::DailyUpdate`) and local autosaves off the OS main thread (ADR simulation-runs-off-the-main-thread). The OS main thread keeps the Win32 window, message pump, input handling, interface updates and Direct3D 9 drawing (`Present` and `Reset`), pacing L1 presentation-only frames at the display's refresh rate or configured frame rate limit while a day is in flight.
_Avoid_: worker thread (for the simulation thread), drawing thread (retired)

**Crossing**:
A place where the simulation thread's day code reaches into the interface's or the graphics' own state, such as a popup made, the map mode set again or a unit's model let go. The simulation thread takes the presentation lock at each crossing, or, where it reads nothing back, defers the call to the OS main thread's next frame instead.
_Avoid_: callback, UI hook

**Presentation lock**:
The one lock between the OS main thread and the simulation thread: the OS main thread holds it for each interface update, frame preparation, draw and `Present`, and the simulation thread takes it only at an un-deferred crossing or ordered game lock, so that the interface's and renderer's objects are never used by both at once.
_Avoid_: render lock, UI mutex

**Performance window**:
A bounded stretch of real time in one game over which completed days, frame submissions and interface updates are measured together. Retrieving its report later does not extend it; a change of session, speed or pause state divides its results into separate segments.
_Avoid_: frame sample (a window contains many frames), benchmark score

**Interface update age**:
The real time since the interface update represented by the last successfully submitted frame became ready. It grows while drawing or updates stall, including while the game is paused, and does not establish the freshness of every value on screen.
_Avoid_: input latency, world lag

**Safe point**:
A moment on the game's main thread when game state can be read and changed safely. The framework calls extensions only at safe points.
_Avoid_: tick

**Snapshot**:
All of a game object's fields at one moment, fetched by an extension in one go.
_Avoid_: view (that is how much of the game a remote client reads), reference

**Content key**:
The name the game's or a mod's script files give a thing the player builds, takes or chooses, such as the building `marketplace` or the subject type `vassal`. Capabilities name such things by it, so what a mod adds is named as the game's own is.
_Avoid_: ID, script name, token (that is the game's numbering of names)

**Modifier**:
One of the game's effects on a country's or a province's numbers, named by its key, such as `discipline` or `local_tax_modifier`; what a country or a province has of it is the sum of everything that gives it, as the game's tooltips total it.
_Avoid_: bonus, buff, effect (that is a script's change to the game)

**Named modifier**:
A modifier the game's or a mod's scripts put on a country or a province under a name of its own, such as an event's `country_modifier`, often until a date.
_Avoid_: event modifier on its own (scripts give them in other ways too), static modifier (the game's own, which nothing adds)

**Opinion**:
What one country thinks of another, as a number the sum of its parts, aggressive expansion among them; a capability that reads it gives the trust and favors between the two beside it.
_Avoid_: relation (that is an alliance, a subject or a rivalry between them), attitude (that is the AI's stance toward another country)

**Legitimacy**:
The value a country's government type makes the measure of its hold on power, of one kind for each: legitimacy itself for a monarchy, republican tradition, devotion, horde unity, or meritocracy for the Celestial Empire's government in place of legitimacy.
_Avoid_: government value, stability (that is another value)

**Government mechanic**:
One of the mechanics a government's reforms give it, defined in the game's or a mod's `common/government_mechanics/`, with mechanic powers and interactions of its own.
_Avoid_: government ability, government power (that is one of its mechanic powers)

**Mechanic power**:
A value of a government mechanic between its own bounds, such as the hussars' or Ming's crisis, which the mechanic's interactions spend or its events change.
_Avoid_: government power on its own, monarch power (that is administrative, diplomatic and military points)

**Extension save data**:
An extension's own data kept with a particular save, written into the save file itself. It is kept only for the extensions loaded when the save is loaded.
_Avoid_: sidecar, companion file, store

**Game console**:
The game's own console, where console commands such as `cash` are typed. The framework offers running a console command in it as a capability. Its window draws in a framework font, in a system font and weight of its own.
_Avoid_: console on its own

**Console command**:
What is typed into the game console, such as `cash 100`. Not a command: the game console changes the game itself.
_Avoid_: cheat, command on its own

**Command**:
One of the game's own instructions that changes the game, such as recruiting a regiment, proposing an alliance or choosing an event's option, which the game checks and carries out. The player's orders, the AI's choices and the game's own daily update all reach the game as commands. Each is of a type, named by the game, and has a written form that says everything it carries.
_Avoid_: order (what the player gives, which the game makes into a command), action, console command

**Map position**:
A point on the game's map, in pixels of the province map (`map/provinces.bmp`): x from its left edge, y from its bottom edge, as `map/positions.txt` writes them. The camera looks at a map position.
_Avoid_: coordinates on their own; screen position (a pixel of the frame the game draws)

**Screen position**:
A pixel of the frame the game draws, as `screenshot` takes it: x from its left edge, y from its top edge. Input is given at screen positions.
_Avoid_: coordinates on their own; map position (a point on the game's map)

**Event**:
One of the game's or a mod's events, defined in its scripts' `events/` and named by its id, such as `flavor_fra.1`, that happens to a country or a province with options to choose from. One that happens to the player waits for the player's answer as a question.
_Avoid_: game event, script event (there is no other kind), signal (that is the framework's)

**Question**:
An event that waits for the player's answer, shown in an event window with the options the player may choose. Answering it is choosing one of those options; one left unanswered for a few months is answered by the game itself.
_Avoid_: game event, popup, decision (the game's decisions are something the player takes, not answers)

**Offer**:
A proposal another country made to the player that waits for the player to accept or decline it, such as an alliance or a royal marriage, shown as a diplomatic message icon or a dialog.
_Avoid_: request, diplomatic request, diplomatic message, question (that is one of the game's events)

### Sessions

**Session**:
One stretch of play of one game, from when a save is loaded or a new game is started until it is left: by returning to the main menu, by an in-game load, or by quitting. Sessions are numbered.
_Avoid_: campaign, game on its own

**Observe mode**:
The game's own way of playing no country: the player watches a game the AI plays for every country, and may put one country in view at a time.
_Avoid_: observer mode, observer (that is a hook), spectator mode, spectating

**Country in view**:
The country the player has chosen to look at in observe mode: the map shows what it sees, and what the player does is done in its name, while the AI still plays it.
_Avoid_: switched player, selected country, country view (the game's panels are views)

**Restart**:
The game ending its own process and starting `eu4.exe` again, as vanilla does on returning to the main menu.
_Avoid_: relaunch, reboot

**Return to the main menu**:
Leaving a session for the main menu, by the game's own question, the end-of-game summary or remote control. It says where the game goes, not how: by a restart or by an in-process return.
_Avoid_: exit, quit (that is leaving the game for the desktop)

**In-process return**:
A return to the main menu without a restart: the process goes on with the game's interface, graphics and scripts still loaded, and only the session is left behind.
_Avoid_: fast return, soft return

**World reset**:
The game putting its world back as a new start has it, without loading its content again: before every in-game load without the game's history, which the save that follows makes up for, and with the history before a new game. It leaves some of a session behind, and some of its memory, which the framework's repairs put right.
_Avoid_: reload, rebuild

**In-game load**:
Loading a save while a session goes on, which ends that session and begins another without the main menu in between. Vanilla offers it only outside ironman.
_Avoid_: switching saves, reload

**Ironman exit save**:
The save the game writes of an ironman session as it is left, from which that ironman game goes on. Leaving without it goes back to the last save.
_Avoid_: autosave (the game's periodic save), checkpoint

**Game checksum**:
The checksum of the game's content files that the main menu shows. A mod that changes those files changes it; vanilla gives no achievements while it is not vanilla's.
_Avoid_: checksum on its own, data checksum

**Save checksum**:
The checksum at the end of a save, over what comes before it. A save whose save checksum does not match counts as modified, and vanilla gives no achievements in a game that loaded one.
_Avoid_: checksum on its own

### Remote control

**Remote control**:
The part of the framework that lets programs outside the game process use capabilities. Each request acts as the player, unless it asks to act as the game.
_Avoid_: API, server, RPC, console (that is the game console)

**As the player**:
How a remote client's request acts unless it asks otherwise: it reads the player's view and does only what the player could, its orders counting as orders the player gave by hand.
_Avoid_: player mode, restricted mode

**As the game**:
How a remote client's request acts when it asks to: it reads the full view and may also change the game as the game's and the mods' scripts do, such as setting a flag or firing an event, which no player could. Extensions always may.
_Avoid_: god mode, cheat mode, admin, unrestricted mode

**Remote client**:
A program outside the game process that uses remote control, such as `eu4-harmony game` or an AI driving it.
_Avoid_: bot, agent

**Player's view**:
How much of the game a request as the player reads: the map as fog of war leaves it, and of other countries what the player's interface shows them. In observe mode, the country in view's fog of war, and with none in view the whole map.
_Avoid_: fog mode, fair mode

**Full view**:
Everything the game keeps, which extensions always read, and a request as the game.
_Avoid_: omniscient, god mode, cheat mode

**Transport**:
How requests and responses travel between remote clients and remote control, such as the named pipe carrying JSON lines.
_Avoid_: protocol adapter, channel, connection

**Input**:
Mouse and keyboard input a remote client gives the game as the player's own: clicks, the wheel, keys and typed text at screen positions. The game takes it as it takes the player's.
_Avoid_: simulated, synthetic or fake input; SendInput (that is how a program outside the game sends input to whatever is in front)

**Hidden start**:
Starting the game without showing its window (`-harmony_hidden`). The game still draws and can later be shown; muting audio (`-harmony_mute`) is a separate switch.
_Avoid_: headless (that also means not drawing, or no graphics card; docs/game/program/headless.md keeps the word to tell those meanings apart), background mode, invisible mode

**Signal**:
Something that happened in the game which extensions hear at a safe point through its handler, such as a new day or a player's army order. Remote control keeps recent signals in numbered order.
_Avoid_: event (that is the game's and the mods' scripts'), notification, message

### Interface

**Window**:
A unit of the game's interface defined by a `windowType` in a `.gui` file, holding elements such as buttons and text boxes; the single army panel and the top bar are examples. The game builds an instance from the definition when it needs to show one, and may later destroy and rebuild it.
_Avoid_: meaning the Windows window (the whole game has only one), dialog

**Window scope**:
The set of independently opened windows whose front-to-back order is considered together, within one containing window or at the top level. An independently opened child belongs to its containing window's scope, separate from the scope containing that window itself.
_Avoid_: layer, z-index

**Host window**:
A vanilla window that a mod or the framework adds its own elements to.
_Avoid_: target window, injection target, parent window

**Binding**:
The link between the framework and the current instance of a host window; through it the framework controls whether added elements show and what they say. It is undone when the instance is destroyed and made again when the window is rebuilt.
_Avoid_: hook (that means intercepting a game function)

**Interface fragment**:
Paradox `.gui` text in a mod's `eu4-harmony/ui/<window>/` that the framework splices into that host window as the game reads it.
_Avoid_: GUI patch, overlay, injected window

**Button area**:
A frame the framework puts beside a vanilla panel, where the extensions' buttons are laid out automatically, and which grows with them.
_Avoid_: toolbar, slot

**Extension window**:
A window an extension lays out in Lua out of game widgets, which the framework builds in the game's own interface, in the look of the game's panels; its game widgets are fixed when the extension loads, and what they show changes while it is open.
_Avoid_: mod window, custom window, framework UI (that is the framework's own)

**Game widget**:
A building block of an extension window's layout, such as a title, a text, a button or a list, made of the game's own elements in the game's look.
_Avoid_: widget alone, part, component; element (one of the game's `.gui`, which a game widget is made of)

**Panel button strip**:
The row of round buttons left of the minimap, against the bottom of the screen, that opens the papacy, the Holy Roman Empire, the Celestial Empire and the game's other such panels; the game shows only the buttons that apply to the player's country.
_Avoid_: menubar (the game's name for the window it is in), floating buttons, bottom bar

**Entry button**:
An extension window's button on the panel button strip, left of the game's own, which opens and closes that window as the game's buttons there do theirs.
_Avoid_: entry alone, launcher, shortcut

**Pop-up**:
A window an extension shows the player with a title, a text and buttons, in the look of the game's own dialogs, answered by pressing one of its buttons; several may be open at once.
_Avoid_: notice (that is the framework's own, in the notice window), dialog, message box, alert

**Framework UI**:
The interface the framework draws on top of the game's picture, without using the game's interface system.
_Avoid_: overlay (that is how it is drawn), HUD

**Framework widget**:
A building block of the framework UI, such as a button or a drop-down list.
_Avoid_: widget alone; element (that means a button, text box and so on in the game's `.gui`)

**Toggle**:
A framework widget that is either on or off, switched by a click.
_Avoid_: checkbox, switch, radio button (a different framework widget: one choice among several)

**Choice bar**:
A framework widget of a few named options side by side in one bar; the chosen one sits under a highlight, which slides to another when it is clicked.
_Avoid_: slider (that sets a number on a scale), radio buttons, segmented control

**Side list**:
A list down a window's left side in the framework UI, one item of which is chosen with a click; the rest of the window shows the chosen one.
_Avoid_: sidebar, tabs, master-detail

**Notice window**:
The framework UI window that displays notices to the player.
_Avoid_: dialog; message box (that is the Windows message box used when the notice window cannot be)

**Settings window**:
The framework UI window where the player edits and saves Harmony preferences, organized into pages chosen from a side list.
_Avoid_: options menu (that is the game's own settings)

**Mods window**:
The framework UI window listing this start's Harmony mods, their descriptions and their declared sensitive permissions.
_Avoid_: mod list (that is a playset), mod manager (it manages nothing)

**Framework settings**:
The player's saved preferences for Harmony, such as language, fonts and achievements. Some apply immediately and others at the next start.
_Avoid_: configuration; game settings (the game's own `settings.txt`)

### Sound

**Volume curve**:
How a volume slider of the game's settings becomes a gain. With the framework, the gain is the square of the slider's position, so each step sounds about as large; vanilla's gain is the position itself.
_Avoid_: volume scale

**Loudness normalization**:
Bringing every track of the music to the same integrated loudness, measured from the track's whole file as it starts; a framework setting.
_Avoid_: volume normalization; compression (that is music leveling)

**Music leveling**:
Bringing quiet and loud passages of the music closer to the target loudness as they play; a framework setting, off unless the player turns it on.
_Avoid_: compression (which also names how saves are written)

### Localisation

**Player language**:
The language used by Harmony and its mods' texts, chosen in the framework settings and initially taken from Windows.
_Avoid_: game language (the language in the game's settings, which for players of a language the game lacks is usually English)

**Localisation file**:
A file of texts in one language that a mod provides under `eu4-harmony/localisation/`. It keeps the game's format but holds plain UTF-8; the framework hands it to the game.
_Avoid_: translation file, language pack

### Text

**Unicode module**:
The part built into the framework that makes the game keep, show and take input of text as UTF-8. It belongs to the framework itself and is not an extension.
_Avoid_: text engine

**Game text**:
Text as the game keeps it once the Unicode module runs: a character Windows-1252 has is its single 1252 byte, as the game always kept it; any other character is its UTF-8 sequence.
_Avoid_: UTF-8 text (formatting codes and European letters are still 1252 bytes), double-byte text

**Bitmap font**:
A font shipped with the game or a mod that stores its glyphs as an image (a `.fnt` character table plus a texture).
_Avoid_: vanilla font, pixel font

**System font**:
A font family installed in Windows, such as Microsoft YaHei, with all its weights.
_Avoid_: external font, TrueType font

**Weight**:
How heavy a system font's strokes are, such as Light, Regular or Bold, numbered from 100 (Thin) to 900 (Black) with Regular at 400. A system font comes only in the weights its maker made.
_Avoid_: boldness, thickness, style (that is upright or italic)

**Body text**:
The smaller interface text used for window contents, tooltips, lists and numbers, as distinct from headings. It uses one system font and weight, or the game's original bitmap fonts in vanilla languages.
_Avoid_: text font, normal text, small text

**Headings**:
The larger interface text used for window titles and headings, with its own system font and weight, or the game's original bitmap fonts in vanilla languages.
_Avoid_: titles (a ruler's title is a game concept), large text

**Framework font**:
A font Harmony supplies for game text that uses a font of its own, such as the game console.
_Avoid_: custom font, own font, console font on its own

**Distance field**:
What the page of the map's font holds for each glyph instead of its pixels' colors: at each texel, the distance from the glyph's ink's edge, inside or out, from which the map's shader draws the ink and the outline at any zoom.
_Avoid_: SDF on its own, distance map

**Legacy escape**:
The escape byte sequences language mods for Chinese, Japanese and Korean, and the saves played with them, use to stand for a character in the game's single-byte text. The mods for each of these languages share one way of writing them.
_Avoid_: double-byte encoding, mojibake
