# On actions

An action's name identifies a list of events and effects. A caller supplies the occasion and scope. Loading a name does not schedule it.

## Loading and merging

In InitGame (`0x2043a0`), the path append at `0x2053b3` adds `/on_actions`. The loader `0x945f70` enumerates `.txt` files and calls `0x9465a0` at `0x9462be`. For a top-level entry the reader takes the name from the reader buffer at `+0x34`, allocates a 0xa0-byte object with vtable `0x1c663b0`, copies the name to `+0x18`, constructs the effect block at `+0x68`, calls virtual Read (`+0x18`) and passes the result to `0x945610`. No comparison against the later list of built-in names appears in that sequence.

The member reader `0x9438d0` (slot `+0x20`) handles two tokens specially. Token 0x2d60 calls `0x945880` for weighted entries and 0x2d61 populates the event list at `+0x50`. Other keys go to the embedded [effect block](runtime.md) through its slots `+0x20` and `+0x30`.

`0x945610` compares name lengths and bytes against the manager's vector (`+0x10` to `+0x18`). For a new name it links the object into a hash bucket and appends it to the vector, clearing the incoming pointer. For a matching name it merges into the existing object:

- Transfers the incoming effect pointers (vector at action `+0x78`) and resets the incoming end pointer before destruction.
- Appends the eight-byte weighted entries at `+0x38`, adding their weights to `+0x10`.
- Appends only previously absent four-byte event IDs at `+0x50`.

## Lookup and built-in call sites

`0x9446e0` returns the manager at `0x242bd68`, creating it if absent. Its constructor `0x944730` initializes 511 hash buckets and a separate series of pointer and flag pairs starting at `+0x28`. The C-string lookup `0x945ec0` uses `0x47dcc0` to search the bucket by exact name. A null name or a miss returns the fallback pointer stored at `0x2458e28`. A non-null result alone does not prove a match.

After loading, InitGame calls `0x946e00` at `0x20541c`. It binds named slots through `0x948140`, which looks up the name, stores the pointer and sets the adjacent byte. The 258 sites (257 calls and one tail jump) cover 256 distinct names, matching the top-level declarations in the stock 1.37.5 `common/on_actions/00_on_actions.txt`. Both `on_province_religion_changed` and `on_province_culture_changed` bind twice to their respective slots (`+0x798` and `+0x7b8`). The [barrage](../military/sieges.md) slot `+0xeb8` binds `on_barrage`.

There is also a direct lookup in `0x2f36c0`. At `0x2f4f72` it calls `0x945ec0`, then passes the returned object in RDX and a stack scope in R8 to `0x943d00` at `0x2f4f84`. It destroys the scope immediately afterward. This path needs no dedicated slot for the lookup result.

## Dispatch

`0x943d00` has 185 direct call sites. It returns for a null action or a false result from the action's slot `+0x40`. The loaded action vtable above uses the constant-true method `0x8f440` there. This test alone does not check for a nonempty list.

1. Advance the scope's 32-bit random state at `+0x3c` twice and combine two 15-bit draws. Pass the result, the action, the scope and a local output list to `0x943e80`, which also calls `0x9426d0` for random events.
2. For each returned pointer call the [event manager](scripts.md) (`0x6f2fa0`, `0x6f4f40`) with the same scope. This establishes submission order only. A player's event choice can come later.
3. Execute the embedded block at `+0x68` through slot `+0x78` with that scope and a zero third argument, then free the temporary list.

## Declaration of war

In [declaration execution](../diplomacy/diplomacy.md) (`0x501290`), the action pointer saved on entry is reloaded from the frame at `+0x6f0` at `0x502dea` for the scripted diplomatic effect. The success path then calls `0xd8f950` with the war before entering cleanup at `0x502dff`. Earlier exits via `0x502e48` and `0x502e64` skip this point. Both initial participant passes have finished. Later calls to arms execute a different action.

Harmony dispatches `on_war_declared` here with the declaring country as ROOT and the original target as FROM, even when leadership differs. The name is looked up for each declaration. A missing definition skips scope construction and dispatch. The caller owns both scopes until dispatch returns. The [test mod](../../../xtask/src/scenario/mods/qa-war-declared/common/on_actions/qa_war_declared.txt) exercises the two countries separately.

The hook covers declarations through this action. It does not infer a declaration from a war appearing in a save.

## New wars

The declaration allocates a war at `0x50181f`, populates both sides, then appends it to the world at `0x501921`. The rebel faction's country creation routine (`0xaa5ef0`) instead appends the new war before adding participants. Both reach `0xd85e50` with the war in RCX, from `0x501b49` and `0xaa69d2` respectively. The succession path at `0x2a2db6` can run the same initialization after adding a defender to an existing conflict.

At `0x501b49` the target can still lead the defense until its overlord joins. On a declaration against Athens, the initial defender at this point is Athens, yet Byzantium leads by the time declaration execution finishes. For `on_war_created`, read RBX at the declaration success hook, after the call through `0x502df6` and before dispatching `on_war_declared`. For a rebel war, take only the caller at `0xaa69d2`. Require active world membership and keep just the first tag on each side until frame dispatch. Restoring a war from history or a save is outside these paths.

## Building additions

The `add_building` effect constructs a temporary project in `0x6224c0`, directly calls the same finish routine (`0x253810`) as a queued project at `0x62284d`, then disposes of it. The caller distinguishes the two. The routine follows the chain of obsolete buildings, skipping empty slots at `0x2538d5` and clearing occupied slots at `0x2538f0`. It then calls the province's building setter at `0x2539c9`.

The setter (`0xa047b0`) returns early for an empty definition or an already occupied index. It writes the building and builder into the province's slot at `0xa048c1`. Both history branches converge at `0xa04939` with the province in RDI and building in RSI, before the building's effects. This is the addition point. Only a matching active finish can also report a replacement or construction completion. Multiple obsolete tiers cleared by one installation count once. An explicit removal followed by a separate addition does not establish a replacement.

## Changes during play

The game mutates these objects during an operation. A daily snapshot cannot recover the order of changes such as an opinion modifier added and removed in the same effect block. The script listeners retain scopes by tag or province ID and defer effects until the next playable frame.

- Opinion additions at `0x28c2c0` and `0x28c4f0` and unlinking at `0x28c7a0` affect one directed pair. Compare the multiplicity of each modifier type in that bucket. The truce bit is written at `0xa67681` and cleared at `0xa68554`. The shared epilogue at `0xa6855c` also serves paths that skip the clear. Spy exposure at `0xaef33c` writes both the relation date and the mission flag.
- War participation changes at `0xd89cd0` and `0xd8caf0` for entry and `0xd8ba80` and `0xd8e6b0` for exit. Removal can recurse for dependents or invalidate the war. Read both sides around the outer call and check the world list before following the pointer again. The first tag on each side leads it. A declaration populates both lists before the declaration callback.
- Land battle and siege setup reach `0x2484ba` after the initial sides are assigned. The phase reset at `0x22ca20` precedes the toggle. A branch skips the toggle to `0x22ca35`, so that target must stay independently reachable. A failed assault calls the state setter at `0x23e3f7` with the garrison still alive. Teardown at `0x23a690` also occurs on victory. Check settlement and the controller saved at siege creation before counting abandonment.
- Naval combat removes prizes before recording individual casualties at `0x222fc0`. A whole fleet can instead reach the world removal function at `0x768e20` from `0x21f45b` with ships still attached. Count those remaining ships separately. Individual army detachments can likewise precede destruction, so a cleared battle pointer alone does not establish survival.
- A loan insertion at `0x5d58be` and a maturity change at `0x33d823` are distinct operations. A blockade refresh at `0xa1c550` can clear and restore a flag within one call. Only adjacent ports need comparing across that call. A province discovery sets one bit at `0xa0a284`.
- Personality assignment can append through `0xa4f890` or fill a vacant slot at `0x2b8c01`. Advisor and leader removal can also occur without death. Filtering the known voluntary orders does not identify every cause.

### Identifying the cause of a change

- In `0xa675b0` the prior truce bit is saved at `0xa675d4`. The date calculation at `0xa6fd50` leads to `0xa6766c` on expiry. The age check at `0xa67635` skips this calculation for dates outside the maximum truce window and clears the bit at `0xa6767d`. Both paths store the result at `0xa67681`. Count the falling edge there. War entry branches at `0xa67600` to a different store at `0xa68554`.
- The peace application at `0x98ffb0` has the agreement and the war together. The tags at agreement offsets +0x10 and +0x18 identify the principals. Compare the sides once around the application. Dependents can leave without signing. A full settlement can empty a side before the war leaves the world list.
- The country update selects a failing effect at `0x2f0baf` for a failed condition or a timeout. The completion effect at `0x2f0dc5` follows a successful requirements check. Invalidation selects another effect at `0x2f0c66`. The same slot clear follows all three.
- Advisor deaths through the pool at `0x1b62ab` and `0x1b68ef` clear occupied seats through `0x356890`. Scripted removal can also clear seats, for example at `0x625e75`. The leader death paths at `0x2f0f14` and `0x90dd98` call `0x3071b0` after `0x866e00`. Other callers include dismissal and destruction of rebel placeholders.
- Both army constructors (`0x1a20a0` and `0x1a21a0`) precede country registration at `0x33f250`. The first can run before ID assignment. Match the first registration by object identity within the frame. Transfer can register the same army again. The combat paths into world removal at `0x21eebb`, `0x21f45b` and `0x23a7df` distinguish a casualty from an unrelated removal while retreating.
- The province loot operation at `0x9fce10` debits the remaining fraction at +0x8c8 and writes the date even when the province is empty. A debit identifies each successful raid. For province modifiers the script effect skips insertion at `0x68644c` if the definition is already present. A removal and insertion in one frame can replace an instance while preserving the end date.

### Results of orders

An order can return without changing the game. The useful boundary depends on where the game commits the result and whether other operations share that path.

- A province gains a project at `0xa1a010`. Explicit cancellations can unlink a project at `0xa21920`. Ignore the destructor fallback at `0x24f6df` and relocation at `0x304b1d`. Province transfer at `0xa020f0` can call `0xa1b680`, which invokes the cancellation method, removes the node itself and destroys the project. Missionary recall at `0xa1a1f0` removes its own node. Check the exact item's membership across each call without reading the object after destruction. The completion branch at `0x9f6787` removes its node separately.
- State registration at `0x3f0810` and removal at `0x3f0b70` take the country and map area. Edict replacement at `0xabd570` reads the runtime area at state +0x10 and owner tag at +0x1c. For its effects `0xac2780` walks the map area's province numbers at +0x88 in order until the first matching owner. This choice is independent of which province opened the interface. Removal of the state also removes its active edict, without a separate call to the edict setter.
- Advisor promotion increments the resolved skill at `0x1c68f4` after payment. Debasement credits the treasury at `0x5d4d5e` and writes clamped corruption at `0x5d4d87`. A zero corruption cost can leave the field unchanged.
- Merchant assignment at `0x25c780` links the merchant's mission at +0x10 to a trade task. Return at `0x25ba70` sets phase +0x98 to 2. The arrival update can also request a return if the assignment is no longer valid.
- The building removal routine at `0xa049a0` clears the indexed slot through `0x1ef360` at `0xa04a01`. The [obsolescence loop](#building-additions) uses the same slot routine. Counting every slot clear would also report demolished buildings on upgrades.
- Trade policy selection calls `0xb5db70` at `0xc267c`. Merchant arrival uses the same setter to initialize the default. Only a policy change through the selection call represents a choice.
- The mission reward and script paths call the same set insertion at `0x8d7cd1` and `0x6b9471`. Repeating a completed mission leaves the set size unchanged. Decision effects and rebel demands have distinct continuations at `0x48a21b` and `0xaa9aae`. Reaching one establishes that the effect ran, even when it made no lasting change.
- The split, merge and disband orders at `0xd63b90`, `0xd60020` and `0xd5f1b0` can act on armies created earlier the same day. The unit factory at `0xd5c920` registers an empty child. At placement (`0x247c89`) both armies must have regiments. Detaching a troop type also uses this sequence. A merge removes each consumed unit at `0xd60897`. At `0xd6089c` R12 holds the survivor and RSI the next input node. The loop skips missing IDs, mercenary companies and the survivor itself. The last successful removal can therefore precede the end of the input list. Remember one successful land removal until this invocation returns.
- An explicit whole-unit disband calls world removal at `0xd5f8d6`. The effects `disband_all_units` and `disband_all_regiments` call it at `0x648608` and `0x648f91`, once per affected unit. The latter selects land units. The ship-only effect uses `0x648ab1`. Only the former owner's roster is safe to read on return. The `kill_units` effect instead detaches individual subunits at `0x696cb9` and can remove the empty unit at `0x696d0a`.
- The individual `disband_regiment` order reads a `sub_unit` ID at `0xd5fd50`, checks the parent unit at `0xd5fe30` and detaches the selected regiment at `0xd5fc4d`. Transfers also detach regiments. Moving a single regiment to a new army in the interface and disbanding that army takes the whole-unit path.
- Embargo changes update one directed relation at `0xa6fe82`. A guarantee links both sides at `0xa5f230`. The subsidy path registers one agreement at `0x5479d4` after linking local references. Fabrication at `0x575490` identifies both countries and the province, whereas a claim insertion alone gives no cause.

## Limits

The binding count measures neither firing frequency nor distinct gameplay occasions. The caller determines ROOT, FROM, random state and when it is safe to change the world. The lifetime of cached pointers across database replacement, recursive dispatch and the exact event eligibility rules need separate checks.
