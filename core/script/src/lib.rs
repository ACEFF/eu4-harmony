//! Paradox script reference shared by the game and the command line.
//! Only the game needs the native dispatch code.

#[cfg(feature = "runtime")]
mod on_actions;

/// Collect the dependency points of the script extensions in this build.
#[cfg(feature = "runtime")]
pub fn points() -> Vec<eu4_harmony_core_native::points::Point> {
    on_actions::points()
}

/// A family of script entries with the same syntax and file location.
pub struct Category {
    pub topic: &'static str,
    pub title: &'static str,
    pub files: &'static str,
    pub entries: &'static [Entry],
}

/// One keyword and the context in which the game runs it.
pub struct Entry {
    pub name: &'static str,
    pub summary: &'static str,
    pub scopes: &'static [Scope],
    pub details: &'static str,
    /// Statements inside the keyword's block. The reference supplies the key.
    pub example_body: &'static str,
}

pub struct Scope {
    pub name: &'static str,
    pub kind: &'static str,
    pub role: &'static str,
}

pub const CATALOGUE: &[Category] = &[Category { topic: "on_actions", title: "On actions", files: "common/on_actions/*.txt", entries: &[ON_WAR_DECLARED] }];

const ON_WAR_DECLARED: Entry = Entry {
    name: "on_war_declared",
    summary: "Fires once after a successful declaration of war.",
    scopes: &[
        Scope { name: "ROOT", kind: "country", role: "The country declaring war." },
        Scope { name: "FROM", kind: "country", role: "The original target, even if another country leads the defense." },
    ],
    details: "Both sides have added their initial participants. The scripted diplomatic effect has run. Rejected declarations, joining an existing war and loading a save do not fire this action. Wars created outside the declaration process may bypass it.",
    example_body: "change_variable = { which = my_mod_wars_declared value = 1 }\nFROM = { change_variable = { which = my_mod_wars_received value = 1 } }",
};
