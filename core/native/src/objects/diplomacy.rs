//! Diplomacy's objects: a diplomatic action, the player's or one made to the
//! player (an offer, C7's), the command that carries one to the game's
//! session, the war goals a declaration of war chooses from, and the peace
//! treaty a peace offer holds (docs/game/diplomacy/diplomacy.md,
//! docs/game/diplomacy/questions-and-offers.md).
use super::{campaign::Tag, Province};
use crate::{
    layout::{NativeObject, NativeString, PtrVec, StructVec, ValVec},
    memory::Memory,
    points::Point,
};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_macros::native_object;

/// Globals, by RVA.
pub mod globals {
    /// The war goal of a war declared without a casus belli, a
    /// [`super::WarGoal`] the declare war window picks when the player
    /// declares without one.
    pub const NO_CASUS_BELLI: usize = 0x2340030;
}

/// Shared native diplomacy functions, by RVA.
pub mod functions {
    use crate::points::GameFunction;

    /// Whether the AI would accept a diplomatic action (`CDiplomaticAction` vtable `+0xb8`).
    pub const ACCEPTS: GameFunction<2> = GameFunction::at(0x4ea1e0);
}

/// Classes, by vtable RVA.
pub mod classes {
    /// The diplomatic actions the framework sends.
    pub const ALLIANCE: usize = 0x1c80720;
    pub const DECLARE_WAR: usize = 0x1c80d90;
    pub const PEACE: usize = 0x1c7b840;
    /// A call to arms, as the diplomacy panel makes one.
    pub const CALL: usize = 0x1c800b0;
    /// The command that carries a diplomatic action to the session.
    pub const ACTION_COMMAND: usize = 0x1c814b0;
    /// The list of war goals the game offers for a declaration of war: it
    /// owns them ([`super::WarGoalList`]).
    pub const WAR_GOALS: usize = 0x1c3d1e0;
    /// The diplomacy panel's list of actions ([`super::ActionList`]).
    pub const ACTION_LIST: usize = 0x1d3a470;
}

native_object! {
    /// A diplomatic action (`CDiplomaticAction`), the base of every kind, whoever
    /// makes it: the player's own, which diplomacy sends, and one made to the
    /// player, an offer, which the country it is made to keeps
    /// ([`super::DiplomacyDialog`]).
    pub struct DiplomaticAction {
        /// Persistent object type ID (`u32`, [`Self::TYPE_ACTION`] for an action).
        object_type: u32 @ 0x08,
        /// Country that makes the action (`Tag`).
        from: Tag @ 0x10,
        /// Acting country (`Tag`, the maker again in actions the framework builds).
        actor: Tag @ 0x18,
        /// Recipient country (`Tag`).
        to: Tag @ 0x20,
        /// Date when the action was made (`i32`; updated on send).
        mut made: i32 @ 0x28,
        /// Date when the action was sent (`i32`).
        sent: i32 @ 0x2c,
        /// AI plan index (`i32`, `-1` for none).
        plan: i32 @ 0x30,
        /// Answer state (`i32`: [`Self::UNANSWERED`], [`Self::DECLINED`], or [`Self::ACCEPTED`]).
        state: i32 @ 0x34,
        /// Nonzero when starting something (an alliance, a war), `0` when ending it
        /// (the trailing byte at `+0x39` is also zeroed by the game's constructor).
        offer: bool @ 0x38,
        /// Offer ID assigned when reaching a human player (`u32`, `0` until then).
        id: u32 @ 0x3c,
    }
}

impl DiplomaticAction {
    /// Persistent object type value at [`Self::OBJECT_TYPE`].
    pub const TYPE_ACTION: u32 = 0x165;
    /// Answer state while a proposal is unanswered.
    pub const UNANSWERED: i32 = 0;
    /// Answer state once declined.
    pub const DECLINED: i32 = 1;
    /// Answer state once accepted.
    pub const ACCEPTED: i32 = 2;

    /// Vtable offset of the destructor `(action, flags)` (flag `1` frees it).
    pub const DESTROY: usize = 0x00;
    /// Vtable offset of `(action, out)` making the command that sends a copy of it.
    pub const MAKE_COMMAND: usize = 0x40;
    /// Vtable offset of `(action, reasons, skip)` checking the action's and player's conditions.
    pub const ALLOWED: usize = 0x88;
    /// Vtable offset of `(action, reasons, skip)` checked by the diplomacy panel before opening the send window.
    pub const OFFERED: usize = 0x90;
    /// Vtable offset of `(action) -> u32` returning the save token of the action's kind.
    pub const KIND: usize = 0x98;
    /// Vtable offset of `(action, factors)` checking whether the AI would accept it.
    pub const ACCEPTS: usize = 0xb8;
    /// Vtable offset of `(action) -> u8` answering whether it needs the recipient's answer.
    pub const NEEDS_ANSWER: usize = 0xd0;
    /// Vtable offset of `(action, out std::string)` returning its name localisation key.
    pub const NAME: usize = 0xe8;
    /// Vtable offset of `(action, breakdown, keep) -> i32` scoring AI acceptance (`>= 1` accepts).
    pub const ACCEPTANCE: usize = 0x120;

    /// Allocation size of an alliance action (`classes::ALLIANCE`).
    pub const ALLIANCE_SIZE: usize = 0x40;

    /// Calls [`Self::KIND`] to read the save token of this action's kind.
    #[inline]
    pub fn kind_token(self, m: &Memory) -> Result<u32> {
        Ok(m.call(self.vslot(m, Self::KIND)?, &[self.addr()])? as u32)
    }

    /// Calls [`Self::KIND`] directly through the vtable without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `CDiplomaticAction` on the simulation thread.
    #[inline(always)]
    pub unsafe fn kind_token_raw(self) -> Option<u32> {
        let method = unsafe { self.vslot_raw(Self::KIND)? };
        let kind_fn: unsafe extern "C" fn(usize) -> u32 = unsafe { std::mem::transmute(method) };
        Some(unsafe { kind_fn(self.addr()) })
    }

    /// Calls [`Self::NEEDS_ANSWER`] to ask whether this action expects a recipient reply.
    #[inline]
    pub fn needs_answer(self, m: &Memory) -> Result<bool> {
        Ok(m.call(self.vslot(m, Self::NEEDS_ANSWER)?, &[self.addr()])? as u8 != 0)
    }

    /// Calls [`Self::DESTROY`] with `flags` (`1` frees the action).
    #[inline]
    pub fn destroy(self, m: &Memory, flags: usize) -> Result<()> {
        let d = self.vslot(m, Self::DESTROY)?;
        m.call(d, &[self.addr(), flags])?;
        Ok(())
    }

    /// Calls [`Self::MAKE_COMMAND`] and returns the constructed command handle.
    #[inline]
    pub fn make_command(self, m: &Memory) -> Result<Option<DiplomaticCommand>> {
        let mut command = 0usize;
        m.call(self.vslot(m, Self::MAKE_COMMAND)?, &[self.addr(), &mut command as *mut usize as usize])?;
        Ok(DiplomaticCommand::from_addr(command))
    }
}

native_object! {
    /// A declaration of war action (`CDeclareWarAction`, subclass of [`DiplomaticAction`]).
    pub struct DeclareWarAction (size = 0x98) {
        /// Owned war goal pointer (`WarGoal*`).
        war_goal: Option<WarGoal> @ 0x48,
        /// Allies called (`attacker` in a save, `std::vector<Tag>`).
        sub called: ValVec<Tag> @ 0x50,
        /// Allies promised land (`promised_land`, `std::vector<Tag>`).
        sub promised_land: ValVec<Tag> @ 0x68,
    }
}

native_object! {
    /// A peace offer action (`CRequestPeaceAction`, subclass of [`DiplomaticAction`]).
    pub struct PeaceAction (size = 0x210) {
        /// Embedded peace treaty (`PeaceTreaty`, [`PeaceTreaty::SIZE`] bytes).
        sub treaty: PeaceTreaty @ 0x48,
    }
}

native_object! {
    /// The diplomacy panel's list of actions offered toward a country (`classes::ACTION_LIST`).
    pub struct ActionList {
        /// Pointer to array of owned `DiplomaticAction*` pointers.
        items: usize @ 0x08,
        /// Capacity of [`Self::ITEMS`] (`i32`).
        capacity: i32 @ 0x10,
        /// Number of actions currently stored (`i32`).
        count: i32 @ 0x14,
        /// Inline pointer buffer starting immediately after [`Self::COUNT`].
        addr inline @ 0x18,
    }
}

native_object! {
    /// One AI acceptance factor (`0x30` bytes) returned in a breakdown or `ACCEPTS` vector.
    pub struct AcceptanceFactor (size = 0x30) {
        /// Signed acceptance weight (`i32`).
        value: i32 @ 0x00,
        /// Localized factor label (`std::string`).
        sub text: NativeString @ 0x08,
    }
}

native_object! {
    /// Command carrying a diplomatic action to the session (`classes::ACTION_COMMAND`).
    pub struct DiplomaticCommand {
        /// Owned copy of the diplomatic action (`DiplomaticAction*`).
        action: Option<DiplomaticAction> @ 0x50,
    }
}

impl DiplomaticCommand {
    /// Vtable offset of the destructor `(command, flags)` (flag `1` frees it and its action).
    pub const DESTROY: usize = 0x00;
    /// Vtable offset of `(command)` executing the command.
    pub const CARRY_OUT: usize = 0x48;
}

native_object! {
    /// A war goal type definition from `common/wargoal_types`.
    pub struct WarGoalType {
        /// Script key such as `take_claim` (`std::string`).
        sub key: NativeString @ 0x18,
    }
}

native_object! {
    /// A casus belli type definition from `common/cb_types`.
    pub struct CasusBelli {
        /// Script key such as `cb_claim` (`std::string`).
        sub key: NativeString @ 0x18,
        /// Nonzero for `exclusive = yes` (hides non-exclusive CBs and no-CB war).
        exclusive: bool @ 0x159,
    }
}

native_object! {
    /// A war goal (`CWarGoal`): what a war is declared for, under a casus belli.
    pub struct WarGoal {
        /// War goal type definition (`WarGoalType*`).
        kind: Option<WarGoalType> @ 0x10,
        /// Target province ID (`i32`, `-1` for none).
        province: i32 @ 0x18,
        /// Target country tag (unaligned; valid when [`Self::TARGET_VALID`] is nonzero).
        target: Tag @ 0x1c,
        /// High validity byte of [`Self::TARGET`].
        target_valid: bool @ 0x23,
        /// Casus belli type (`CasusBelli*`, null for no CB).
        casus_belli: Option<CasusBelli> @ 0x40,
    }
}

impl WarGoal {
    /// Vtable offset of `(war_goal, out std::string)` formatting its display name.
    pub const NAME: usize = 0x40;
}

native_object! {
    /// Owned list of [`WarGoal`] pointers returned for a declaration of war (`classes::WAR_GOALS`).
    pub struct WarGoalList (size = 0x18) {
        /// Pointer to array of `WarGoal*` pointers.
        items: usize @ 0x08,
        /// Number of war goals (`i32`).
        count: i32 @ 0x14,
    }
}

native_object! {
    /// A colonial region definition referenced by a peace term.
    pub struct ColonialRegion {
        /// Colonial region script key (`std::string`).
        sub key: NativeString @ 0x138,
    }
}

native_object! {
    /// Wrapper stored on a colonial-region peace term pointing to [`ColonialRegion`].
    pub struct ColonialRegionRef {
        /// Pointer to the [`ColonialRegion`] definition.
        object: Option<ColonialRegion> @ 0x10,
    }
}

native_object! {
    /// A scripted peace treaty definition (`po_*`).
    pub struct ScriptedTreaty {
        /// Script key (`std::string`).
        sub key: NativeString @ 0x10,
    }
}

native_object! {
    /// One peace treaty term ("peace option", `po_*`): one class per kind.
    ///
    /// Offset `+0x30` ([`Self::PAYLOAD`]) is polymorphic across term subclasses
    /// (`taker`, `gold`, `region`, or `scripted` depending on the term's kind).
    pub struct PeaceTerm {
        /// Nonzero when the player selected this term.
        chosen: bool @ 0x20,
        /// Polymorphic subclass payload slot (`Tag` taker, `i32` gold,
        /// `ColonialRegionRef*`, or `ScriptedTreaty*`).
        addr payload @ 0x30,
        /// Province pointer for kinds in [`Self::WITH_PROVINCE`].
        province: Option<Province> @ 0x38,
    }
}

impl PeaceTerm {
    /// Offset of the other country (`Tag`) for kinds in [`Self::WITH_TAKER`].
    pub const TAKER: usize = Self::PAYLOAD;
    /// Offset of the gold amount (`i32`, thousandths of a ducat) for [`Self::KIND_GOLD`].
    pub const GOLD: usize = Self::PAYLOAD;
    /// Offset of the [`ColonialRegionRef`] pointer for [`Self::KIND_REGION`].
    pub const REGION: usize = Self::PAYLOAD;
    /// Offset of the [`ScriptedTreaty`] pointer for [`Self::KIND_SCRIPTED`].
    pub const SCRIPTED: usize = Self::PAYLOAD;

    /// Vtable offset of `(term, out)` returning kind metadata (starts with `i32` kind).
    pub const KIND: usize = 0x78;
    /// Vtable offset of `(term) -> u32` returning the save token.
    pub const TOKEN: usize = 0xa0;
    /// Vtable offset of `(term, out std::string, treaty)` formatting its display name.
    pub const NAME: usize = 0x100;
    /// Vtable offset of `(term, effects, demand, undo)` applying or reverting effects.
    pub const APPLY: usize = 0x118;
    /// Vtable offset of `(term, treaty, 1) -> i32` returning whole war-score points.
    pub const COST: usize = 0x128;

    /// Term kind IDs in the game's ordering.
    pub const KIND_GOLD: i32 = 0;
    pub const KIND_REGION: i32 = 27;
    pub const KIND_SCRIPTED: i32 = 39;

    /// Term kinds that name another country at [`Self::TAKER`].
    pub const WITH_TAKER: [i32; 14] = [1, 2, 3, 4, 5, 6, 14, 15, 19, 20, 28, 30, 31, 37];
    /// Term kinds that also name a province at [`Self::PROVINCE`].
    pub const WITH_PROVINCE: [i32; 3] = [3, 4, 5];

    #[inline]
    fn checked_payload_addr(self) -> Result<usize> {
        self.addr().checked_add(Self::PAYLOAD).ok_or_else(|| "PeaceTerm::payload address overflow".to_string())
    }

    /// Reads the target country tag from [`Self::TAKER`].
    #[inline]
    pub fn taker(self, m: &Memory) -> Result<Tag> {
        Ok(Tag(m.u64(self.checked_payload_addr()?)?))
    }

    /// Reads the gold amount (thousandths of a ducat) from [`Self::GOLD`].
    #[inline]
    pub fn gold(self, m: &Memory) -> Result<i32> {
        m.i32(self.checked_payload_addr()?)
    }

    /// Writes the gold amount (thousandths of a ducat) into [`Self::GOLD`].
    #[inline]
    pub fn set_gold(self, m: &Memory, amount: i32) -> Result<()> {
        m.write(self.checked_payload_addr()?, &amount.to_le_bytes())
    }

    /// Reads the colonial region wrapper pointer from [`Self::REGION`].
    #[inline]
    pub fn region(self, m: &Memory) -> Result<Option<ColonialRegionRef>> {
        Ok(ColonialRegionRef::from_addr(m.ptr(self.checked_payload_addr()?)?))
    }

    /// Reads the scripted peace treaty definition pointer from [`Self::SCRIPTED`].
    #[inline]
    pub fn scripted(self, m: &Memory) -> Result<Option<ScriptedTreaty>> {
        Ok(ScriptedTreaty::from_addr(m.ptr(self.checked_payload_addr()?)?))
    }

    /// Calls [`Self::TOKEN`] to read this term's save token.
    #[inline]
    pub fn token(self, m: &Memory) -> Result<u32> {
        Ok(m.call(self.vslot(m, Self::TOKEN)?, &[self.addr()])? as u32)
    }

    /// Calls [`Self::COST`] to compute whole war-score points for `treaty`.
    #[inline]
    pub fn war_score_cost(self, m: &Memory, treaty: PeaceTreaty) -> Result<i32> {
        Ok(m.call(self.vslot(m, Self::COST)?, &[self.addr(), treaty.addr(), 1])? as i32)
    }
}

native_object! {
    /// A peace treaty (`CPeaceTreaty`), held inside [`PeaceAction::TREATY`].
    pub struct PeaceTreaty (size = 0x1c0) {
        /// Nonzero when demanding terms (`0` when offering terms).
        demand: bool @ 0x20,
        /// Every term offered by the peace view (`std::vector<CPeaceTerm*>`).
        sub terms: PtrVec<PeaceTerm> @ 0x88,
        /// Embedded accumulated effects passed to [`PeaceTerm::APPLY`].
        addr effects @ 0xe8,
    }
}

native_object! {
    /// Outgoing diplomacy send window (default diplomacy window / declare war window).
    ///
    /// Distinct from incoming offer dialogs ([`super::DiplomacyDialog`], action at `+0x238`).
    /// `SIZE` covers the prefix read by the declare-war ally-call check.
    pub struct SendDiplomacyWindow (size = 0x1c8) {
        /// Action being sent (`DiplomaticAction*`).
        action: Option<DiplomaticAction> @ 0x1c0,
    }
}

native_object! {
    /// One country entry gathered for a side of a declaration of war (`0x18` bytes).
    pub struct WarSide (size = 0x18) {
        /// Country tag.
        country: Tag @ 0x00,
        /// Reason code for joining (`i32`).
        reason: i32 @ 0x08,
        /// Country through which it is called (unaligned `Tag`).
        through: Tag @ 0x0c,
        /// Nonzero when joining automatically without being called.
        joins: bool @ 0x14,
    }
}

native_object! {
    /// Countries gathered on both sides of a declaration of war (`0x38` bytes).
    pub struct WarSides (size = 0x38) {
        /// Declarer's side (`std::vector<WarSide>`).
        sub declarer: StructVec<WarSide> @ 0x00,
        /// Target's side (`std::vector<WarSide>`).
        sub other: StructVec<WarSide> @ 0x18,
    }
}

native_object! {
    /// One ally/enemy entry in the declare war window (`0x80` bytes read by the ally check).
    pub struct WarEntry (size = 0x80) {
        /// Owning declare war window (`SendDiplomacyWindow*`).
        window: Option<SendDiplomacyWindow> @ 0x50,
        /// Embedded copy of the entry's [`WarSide`] item.
        sub side: WarSide @ 0x60,
        /// Nonzero in the allies list (`0` in the enemies list).
        ally: bool @ 0x78,
        /// Promise-land checkbox flag (`1` when created).
        promise_box: bool @ 0x79,
    }
}

pub fn points() -> Vec<Point> {
    use super::{campaign::globals::WORLD, DiplomacyDialog, GuiDialog, GuiListBox, GuiWindow, InGameIdler, World};
    vec![
        // The declaration of war's constructor: the fields of every action,
        // and its class.
        Point::keep(
            0x500492usize,
            "c7 41 08 65 01 00 00 48 89 51 10 48 89 51 18 4c 89 41 20 8b 44 24 50 89 41 28 89 41 2c c7 41 30 ff ff ff ff \
             33 ff 89 79 34 66 c7 41 38 01 00 89 79 3c 48 8d 05 c5 08 78 01 48 89 01",
            "diplomatic action",
        )
        .uses(&[
            DiplomaticAction::OBJECT_TYPE,
            DiplomaticAction::TYPE_ACTION as usize,
            DiplomaticAction::FROM,
            DiplomaticAction::ACTOR,
            DiplomaticAction::TO,
            DiplomaticAction::MADE,
            DiplomaticAction::SENT,
            DiplomaticAction::PLAN,
            DiplomaticAction::STATE,
            DiplomaticAction::OFFER,
            DiplomaticAction::ID,
            classes::DECLARE_WAR,
        ]),
        // Then its war goal, a copy of the one it is given.
        Point::keep(0x5004d6usize, "48 8b 4c 24 58 e8 10 a6 89 00 48 89 43 48", "declaration of war's war goal").uses(&[DeclareWarAction::WAR_GOAL]),
        // The peace offer's constructor: its class, then a copy of the
        // treaty, which ends where its last byte is.
        Point::keep(0x598b2fusize, "48 8d 05 0a 2d 6e 01 48 89 01", "peace offer").uses(&[classes::PEACE]),
        Point::keep(0x598b41usize, "48 83 c1 48 48 8b 54 24 50 e8 f1 d3 3d 00 c6 83 08 02 00 00 00", "peace offer's treaty")
            .uses(&[PeaceAction::TREATY, PeaceAction::TREATY + PeaceTreaty::SIZE]),
        // The alliance's copy, which sets its class.
        Point::keep(0x5130d4usize, "48 8d 05 45 d6 76 01 49 89 00", "alliance").uses(&[classes::ALLIANCE]),
        // The destructors free this much.
        Point::keep(0x129468usize, "ba 40 00 00 00", "alliance size").uses(&[DiplomaticAction::ALLIANCE_SIZE]),
        Point::keep(0x500539usize, "ba 98 00 00 00", "declaration of war size").uses(&[DeclareWarAction::SIZE]),
        Point::keep(0x598b87usize, "ba 10 02 00 00", "peace offer size").uses(&[PeaceAction::SIZE]),
        // Making the command: its class and the action it carries.
        Point::keep(
            0x4e996ausize,
            "48 8d 0d 3f 7b 79 01 33 d2 c7 40 08 65 01 00 00 c6 40 10 00 48 89 50 18 88 50 18 48 89 50 28 48 c7 40 30 0f 00 00 00 48 89 58 50",
            "diplomatic action command",
        )
        .uses(&[classes::ACTION_COMMAND, DiplomaticCommand::ACTION]),
        // Carrying the command out reads its action, then the action's
        // answer; the AI's answer is 1 + whether it accepts.
        Point::keep(0x4e7c65usize, "48 8b 49 50", "diplomatic action command's action").uses(&[DiplomaticCommand::ACTION]),
        Point::keep(0x4e7c9ausize, "41 8b 40 34 85 c0", "diplomatic action answer").uses(&[DiplomaticAction::STATE]),
        Point::keep(0x4e81c7usize, "8b cd 84 c0 0f 95 c1 ff c1 89 4b 34 eb 07 c7 43 34 02 00 00 00", "AI answer")
            .uses(&[DiplomaticAction::STATE, DiplomaticAction::ACCEPTED as usize]),
        // The diplomacy window sending an action: the world's record of the
        // last alliance or peace offer, the day as when it was made, the
        // session from the map manager, and the command made.
        Point::keep(
            0xedfaafusize,
            "48 8b 87 c0 01 00 00 48 8b 15 bb 03 46 01 48 8b 40 10 8b 8a d0 1d 00 00 48 89 82 94 1d 00 00 89 8a 90 1d 00 00 eb 3c \
             48 8b 8f c0 01 00 00 48 8b 01 ff 90 98 00 00 00 3d 3c 29 00 00 75 25 48 8b 87 c0 01 00 00 48 8b 15 7d 03 46 01 \
             48 8b 40 10 8b 8a d0 1d 00 00 48 89 82 a0 1d 00 00 89 8a 9c 1d 00 00",
            "diplomacy window send",
        )
        .uses(&[
            SendDiplomacyWindow::ACTION,
            DiplomaticAction::FROM,
            WORLD,
            World::DATE,
            World::ALLIANCE_OFFER_FROM,
            World::ALLIANCE_OFFER_DATE,
            World::PEACE_OFFER_FROM,
            World::PEACE_OFFER_DATE,
        ]),
        Point::keep(
            0xedfb64usize,
            "48 8b 8f c0 01 00 00 41 8b 80 d0 1d 00 00 89 41 28 48 8b 8f b8 01 00 00 48 8b 01 ff 90 80 00 00 00 48 8b 8f c0 01 00 00 \
             48 8b d8 48 8b 11 4c 8b 42 40",
            "diplomacy window command",
        )
        .uses(&[SendDiplomacyWindow::ACTION, World::DATE, DiplomaticAction::MADE, InGameIdler::SESSION, DiplomaticAction::MAKE_COMMAND]),
        // The war goals: the window's list, which owns them, its count and
        // its items as the game walks them.
        Point::keep(0xee6d40usize, "48 8d 05 99 64 d5 00", "war goal list").uses(&[classes::WAR_GOALS]),
        Point::keep(0xd9ec33usize, "4d 63 7e 14 4d 85 ff 7e 23 0f 1f 40 00 49 8b 46 08", "war goal list items").uses(&[WarGoalList::COUNT, WarGoalList::ITEMS]),
        // A war goal's fields, as the game writes it into a save.
        Point::keep(0xd9bec8usize, "48 8b 73 10 48 83 c6 18", "war goal type").uses(&[WarGoal::KIND, WarGoalType::KEY]),
        Point::keep(0xd9bef8usize, "44 8b 43 18 41 83 f8 ff", "war goal province").uses(&[WarGoal::PROVINCE]),
        Point::keep(0xd9bf0fusize, "80 7b 23 00 0f 84 a6 00 00 00 48 8d 53 1c", "war goal country").uses(&[WarGoal::TARGET_VALID, WarGoal::TARGET]),
        Point::keep(0xd9c036usize, "48 8b 73 40 48 83 c6 18", "war goal casus belli").uses(&[WarGoal::CASUS_BELLI, CasusBelli::KEY]),
        // The war goal list's builder skips the others for an exclusive
        // casus belli.
        Point::keep(0xd9ec23usize, "45 0f b6 a5 59 01 00 00", "exclusive casus belli").uses(&[CasusBelli::EXCLUSIVE]),
        // The window: a war goal's name, and the war goal it picks when the
        // game offers none.
        Point::keep(0xee391ausize, "48 8b 4e 58 48 8b 11 4c 8b 42 40 48 8d 54 24 20 41 ff d0", "war goal name").uses(&[WarGoal::NAME]),
        Point::keep(0xee70e5usize, "48 8b 15 44 8f 45 01", "no casus belli").uses(&[globals::NO_CASUS_BELLI]),
        // A declaration's allies called and promised land, as the game
        // writes them into a save; carrying out a human player's, the game
        // asks whether the ally is among those called before it sends the
        // call to arms.
        Point::keep(0x50bae0usize, "48 8b 46 50 ba f9 28 00 00", "allies called").uses(&[DeclareWarAction::CALLED, 0x28f9]),
        Point::keep(0x50bb80usize, "48 8b 46 68 ba d3 32 00 00", "allies promised land").uses(&[DeclareWarAction::PROMISED_LAND, 0x32d3]),
        Point::keep(0x506851usize, "48 8b 41 58 48 8b 51 50", "call to arms to an ally called").uses(&[DeclareWarAction::CALLED + 8, DeclareWarAction::CALLED]),
        // The declare war window lists its allies from what it gathers, the
        // declarer's side, leaving out the declarer and the country declared
        // on; each entry holds the window and a copy of its side item, and
        // whether it is an ally; its promise land box starts at 1.
        Point::keep(0x503e9ausize, "4c 8b e2 4c 8b f9 33 ff 89 7c 24 50 48 89 3a 48 89 7a 08 48 89 7a 10 4c 8d 6a 18", "sides gathered")
            .uses(&[WarSides::OTHER]),
        Point::keep(0xee633busize, "41 b0 01 48 8d 55 ff 49 8b ce e8 26 db 61 ff", "declare war window gathers"),
        Point::keep(
            0xee6550usize,
            "49 8b 97 c0 01 00 00 48 8b 0f 48 c1 e9 20 48 8b 42 10 48 c1 e8 20 66 3b c8 74 61 48 8b 42 20 48 c1 e8 20 66 3b c8 74 54 \
             b9 20 03 00 00 e8 52 cd b4 00 48 89 45 67 c6 44 24 30 01",
            "declare war window allies",
        )
        .uses(&[SendDiplomacyWindow::ACTION, DiplomaticAction::FROM, DiplomaticAction::TO]),
        Point::keep(
            0xedfcd8usize,
            "49 89 5f 50 49 89 7f 58 48 8b b5 88 00 00 00 0f 10 06 41 0f 11 47 60 f2 0f 10 4e 10 f2 41 0f 11 4f 70 \
             0f b6 85 90 00 00 00 41 88 47 78 66 41 c7 47 79 01 00",
            "declare war window entry",
        )
        .uses(&[WarEntry::WINDOW, WarEntry::SIDE, WarEntry::SIDE + 0x10, WarEntry::ALLY, WarEntry::PROMISE_BOX]),
        // Its call box: the check, with whether the ally is not promised land
        // and no reasons, then the ally put into those called.
        Point::keep(0xee32e7usize, "48 8b 41 50 48 89 5c 24 38 4c 8b 98 c0 01 00 00 48 8b 41 60", "call box").uses(&[
            WarEntry::WINDOW,
            SendDiplomacyWindow::ACTION,
            WarEntry::SIDE,
        ]),
        Point::keep(0xee3301usize, "4d 8b 4b 58 49 8d 5b 50", "call box called").uses(&[DeclareWarAction::CALLED + 8, DeclareWarAction::CALLED]),
        Point::keep(0xee3365usize, "4d 3b c1 41 0f 94 c0 49 8b d3 45 33 c9 48 8b cf e8 76 d0 ff ff", "call box check"),
        Point::keep(0xee3405usize, "4c 3b 4b 10 74 0d 49 89 01 48 83 43 08 08", "call box call").uses(&[0x10, 8]),
        // What the check reads of the entry and its window: the country, its
        // tag's valid byte, whether it joins anyway, whether it is an ally,
        // through which country and why it is there; whether a human player
        // plays it; the window's list of enemies, its own window's list box
        // of that name and the list box's entries; the action the window
        // sends.
        Point::keep(0xee042fusize, "40 38 79 67 0f 84 5e 10 00 00 40 38 79 74 0f 85 54 10 00 00 48 8b 51 60", "ally check entry").uses(&[
            WarEntry::SIDE + 7,
            WarEntry::SIDE + WarSide::JOINS,
            WarEntry::SIDE + WarSide::COUNTRY,
        ]),
        Point::keep(0xee044busize, "48 8b 05 26 fa 45 01 4c 8b 80 48 1d 00 00 48 8b 88 50 1d 00 00", "ally check human").uses(&[
            WORLD,
            World::HUMANS,
            World::HUMANS + 8,
        ]),
        Point::keep(0xee049fusize, "40 38 7e 78", "ally check side").uses(&[WarEntry::ALLY]),
        Point::keep(0xee059fusize, "4c 8d 46 6c", "ally check through").uses(&[WarEntry::SIDE + WarSide::THROUGH]),
        Point::keep(0xee0e85usize, "44 8b 4a 68", "ally check reason").uses(&[WarEntry::SIDE + WarSide::REASON]),
        Point::keep(0xee062fusize, "48 8b 46 50 48 8b 48 08 48 8b 01 4c 8b 80 a8 01 00 00", "ally check window").uses(&[
            WarEntry::WINDOW,
            GuiDialog::WINDOW,
            GuiWindow::FIND_LIST_BOX,
        ]),
        Point::keep(0xee0686usize, "48 8b 10 48 8b c8 ff 52 58 48 8b 18", "ally check enemies").uses(&[GuiListBox::ENTRIES]),
        Point::keep(0xee0398usize, "80 7b 74 00 75 42 48 8b 43 50 48 8b 98 c0 01 00 00", "ally check action").uses(&[
            WarEntry::SIDE + WarSide::JOINS,
            WarEntry::WINDOW,
            SendDiplomacyWindow::ACTION,
        ]),
        // The diplomacy panel's list of actions, as the panel makes it on its
        // stack (at rbp-0x30) with room for 100 inline (from rbp-0x18, its
        // `INLINE`, the room at rbp-0x20, its `CAPACITY`), and as the
        // panel's list maker adds an action: its count and room, then its items.
        Point::keep(0xf0bf2eusize, "0f 57 c0 0f 11 45 d0 48 c7 45 e0 64 00 00 00 48 8d 05 2c e5 e2 00 48 89 45 d0 48 8d 45 e8 48 89 45 d8", "action list")
            .uses(&[classes::ACTION_LIST]),
        Point::keep(0x35c1aeusize, "44 8b 47 14 8b 5f 10", "action list count").uses(&[ActionList::COUNT, ActionList::CAPACITY]),
        Point::keep(0x35c1f3usize, "48 8b 47 08", "action list items").uses(&[ActionList::ITEMS]),
        // The panel asks each action its type and its name, and destroys it
        // with flag 1; its entries ask whether one needs an answer, and how
        // much the AI wants it into a breakdown.
        Point::keep(0xf0bfd1usize, "48 8b 06 48 8b ce ff 90 98 00 00 00", "action type").uses(&[DiplomaticAction::KIND]),
        Point::keep(0xf0bff3usize, "48 8b 06 48 8d 55 a8 48 8b ce ff 90 e8 00 00 00", "action name").uses(&[DiplomaticAction::NAME]),
        Point::keep(0xf0c0fdusize, "48 8b 01 ba 01 00 00 00 ff 10", "action destroyed").uses(&[DiplomaticAction::DESTROY]),
        Point::keep(0xef323dusize, "48 8b 03 48 8b cb ff 90 d0 00 00 00", "action needs an answer").uses(&[DiplomaticAction::NEEDS_ANSWER]),
        Point::keep(0xef2a43usize, "48 8b 06 45 33 c0 48 8b d7 48 8b ce ff 90 20 01 00 00 83 f8 01 7d", "action acceptance")
            .uses(&[DiplomaticAction::ACCEPTANCE]),
        // A factor: its value, then its text; the tooltip walks them.
        Point::keep(0x1c3fafusize, "44 89 01", "breakdown value").uses(&[AcceptanceFactor::VALUE]),
        Point::keep(0x1c3fc6usize, "0f 10 02 0f 11 41 08", "breakdown text").uses(&[AcceptanceFactor::TEXT]),
        Point::keep(0xef2bf0usize, "48 8d 4b 08 e8 67 2a 1a ff 48 83 c3 30", "breakdown items").uses(&[AcceptanceFactor::TEXT, AcceptanceFactor::SIZE]),
        // An action made to the player: it gets its id as it reaches the
        // player; the alliance offer's window shows both countries; the
        // offer's window asks whether the action is still unanswered, and
        // whether it was made no more than two months ago (its day, two
        // months on by the game's adding of months, not before today).
        Point::keep(0x4e82a9usize, "89 43 3c", "diplomatic action id").uses(&[DiplomaticAction::ID]),
        Point::keep(0x1067b19usize, "49 8b 46 10 48 c1 e8 20", "diplomatic action maker").uses(&[DiplomaticAction::FROM]),
        Point::keep(0x1067aacusize, "48 8b 96 38 02 00 00 48 8b 52 20", "diplomatic action recipient").uses(&[DiplomacyDialog::ACTION, DiplomaticAction::TO]),
        Point::keep(0x1066b5dusize, "48 8b 83 38 02 00 00 83 78 34 00 0f 94 c0", "offer's action unanswered").uses(&[
            DiplomacyDialog::ACTION,
            DiplomaticAction::STATE,
            DiplomaticAction::UNANSWERED as usize,
        ]),
        // A peace treaty's terms, as the game writes the treaty: each term
        // its type token, then, when chosen, its place among its kind's.
        Point::keep(0x98179busize, "49 8b 86 90 00 00 00 49 2b 86 88 00 00 00", "treaty terms").uses(&[PeaceTreaty::TERMS, PeaceTreaty::TERMS + 8]),
        Point::keep(0x9817d0usize, "48 8b 07 ff 90 a0 00 00 00", "term token").uses(&[PeaceTerm::TOKEN]),
        Point::keep(0x9817efusize, "80 7f 20 00", "term chosen").uses(&[PeaceTerm::CHOSEN]),
        Point::keep(0x9817f9usize, "48 8b 07 48 8d 54 24 20 48 8b cf ff 50 78", "term kind").uses(&[PeaceTerm::KIND]),
        // The terms' writers: the other country, gold, the province and its
        // number, the colonial region's key, a scripted treaty's key.
        Point::keep(0x99e632usize, "48 83 c3 30", "term other country").uses(&[PeaceTerm::TAKER]),
        Point::keep(0x9b4455usize, "8b 5b 30", "term gold").uses(&[PeaceTerm::GOLD]),
        Point::keep(0x99e80ausize, "48 8b 47 38", "term province").uses(&[PeaceTerm::PROVINCE]),
        Point::keep(0x99e813usize, "44 8b 40 20", "term province number").uses(&[Province::ID]),
        Point::keep(0x9c9e35usize, "48 8b 43 30 ba 4e 2a 00 00 48 8b cf 48 8b 58 10", "term colonial region")
            .uses(&[PeaceTerm::REGION, ColonialRegionRef::OBJECT]),
        Point::keep(0x9c9e45usize, "48 81 c3 38 01 00 00", "colonial region key").uses(&[ColonialRegion::KEY]),
        Point::keep(0xac9befusize, "48 8b 59 30", "term scripted").uses(&[PeaceTerm::SCRIPTED]),
        Point::keep(0xac9c01usize, "48 83 c3 10", "scripted treaty key").uses(&[ScriptedTreaty::KEY]),
        // The peace view's entry: the term's name with the treaty, and its
        // cost, whole points of war score.
        Point::keep(0x1313222usize, "48 8b 4f 60 48 8b 01 4d 8b c5 48 8d 55 07 ff 90 00 01 00 00", "term name").uses(&[PeaceTerm::NAME]),
        Point::keep(0x13132a4usize, "48 8b 4f 60 48 8b 01 41 b0 01 49 8b d5 ff 90 28 01 00 00", "term cost").uses(&[PeaceTerm::COST]),
        // The AI's factors, as the window's tooltip reads them, and as their
        // vector's destructor frees them.
        Point::keep(0x4e8f80usize, "8b c3 49 8b 34 c4 8b 0e", "factor value").uses(&[AcceptanceFactor::VALUE]),
        Point::keep(0x4e8fd8usize, "48 8d 56 08", "factor text").uses(&[AcceptanceFactor::TEXT]),
        Point::keep(0x418413usize, "48 8d 4b 08 e8 44 d2 c7 ff 48 83 c3 30", "factor size").uses(&[AcceptanceFactor::TEXT, AcceptanceFactor::SIZE]),
        // The call to arms' constructor sets its class.
        Point::keep(0x53e06fusize, "48 8d 05 3a 20 74 01 48 89 01", "call to arms").uses(&[classes::CALL]),
        Point::keep(0x1066b16usize, "48 8b 81 38 02 00 00 48 8b d9 48 8d 4c 24 30 8b 50 28 89 54 24 30 ba 02 00 00 00 e8 fa 14 46 00", "offer's action made")
            .uses(&[DiplomacyDialog::ACTION, DiplomaticAction::MADE, DiplomacyDialog::ANSWER_MONTHS]),
    ]
}
