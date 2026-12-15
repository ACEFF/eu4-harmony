//! Turns the framework's and mods' `.gui`/`.yml` declarations into per-file
//! splice plans and the list of elements the UI layer binds at runtime.
use eu4_harmony_core_base::{pdx, Result};
pub use eu4_harmony_manifest::ui::{prefix, read_fragments, ButtonSlotSource, ElementKind};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

/// A spliced element as the runtime knows it.
#[derive(Clone, Debug)]
pub struct Element {
    /// Index of the owning mod in discovery order.
    pub owner: usize,
    /// The vanilla `windowType` it was spliced into.
    pub window: String,
    /// What binds it there.
    pub host: eu4_harmony_core_base::hosts::Host,
    pub name: String,
    pub prefixed: String,
    pub kind: ElementKind,
    /// Whether it is in its window's button area.
    pub in_area: bool,
}

/// Dynamic file-aware edit callback receiving `(normalized_path, file_text)`.
pub type DynamicEditFn = Arc<dyn Fn(&str, &str) -> Result<String> + Send + Sync>;
type WantsFn = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;

/// A change to one game file.
#[derive(Clone)]
pub enum Addition {
    /// Text appended to the end of the file.
    Append(String),
    /// What `edit` makes of the file; `what` names it when it fails.
    Edit { what: &'static str, edit: fn(&str) -> Result<String> },
    /// File-aware dynamic edit that inspects the loaded file path and text
    /// (for example to adapt spliced positions to a UI overhaul mod).
    DynamicEdit { what: &'static str, edit: DynamicEditFn },
}

impl fmt::Debug for Addition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Append(text) => f.debug_tuple("Append").field(text).finish(),
            Self::Edit { what, .. } => f.debug_struct("Edit").field("what", what).finish_non_exhaustive(),
            Self::DynamicEdit { what, .. } => f.debug_struct("DynamicEdit").field("what", what).finish_non_exhaustive(),
        }
    }
}

#[derive(Default)]
pub struct Plan {
    /// normalized file path -> additions, applied in order
    by_file: HashMap<String, Vec<Addition>>,
    /// Additions to every file whose normalized path starts and ends so and
    /// whose bytes it is for, applied after those to the file itself.
    everywhere: Vec<Everywhere>,
    pub elements: Vec<Element>,
    pub slots: usize,
}

/// An addition to every file of some paths that it is for.
struct Everywhere {
    start: &'static str,
    end: &'static str,
    /// Whether the file's bytes are for it.
    wants: WantsFn,
    addition: Addition,
}

impl Everywhere {
    fn has_path(&self, normalized: &str) -> bool {
        normalized.starts_with(self.start) && normalized.ends_with(self.end)
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

impl Plan {
    /// Whether the file may have additions, which its bytes then decide
    /// ([`Plan::for_file`]).
    pub fn may_add_to(&self, normalized: &str) -> bool {
        self.by_file.contains_key(normalized) || self.everywhere.iter().any(|e| e.has_path(normalized))
    }

    /// The additions to the file whose bytes are `data`, in order.
    pub fn for_file(&self, normalized: &str, data: &[u8]) -> Vec<Addition> {
        let mut additions = self.by_file.get(normalized).cloned().unwrap_or_default();
        additions.extend(self.everywhere.iter().filter(|e| e.has_path(normalized) && (e.wants)(data)).map(|e| e.addition.clone()));
        additions
    }

    /// Adds `addition` to every file whose normalized path starts with
    /// `start` and ends with `end` and whose bytes `wants`; a file it does
    /// not want is never decoded for it.
    pub fn add_to_every(&mut self, start: &'static str, end: &'static str, wants: fn(&[u8]) -> bool, addition: Addition) {
        self.everywhere.push(Everywhere { start, end, wants: Arc::new(wants), addition });
    }

    /// Splices `text` into the named `windowType` across any `interface/*.gui`
    /// file that defines it (regardless of whether a UI overhaul mod moved the
    /// window out of its vanilla `.gui` file).
    pub fn splice_gui_window(&mut self, window: impl Into<String>, what: &'static str, text: String) {
        self.edit_gui_window(window, what, move |_path, _file, _tokens, _block| Ok(text.clone()));
    }

    /// Matches the named `windowType` across any `interface/*.gui` file,
    /// prefiltering raw bytes before decoding, tokenizing and locating its
    /// [`pdx::Block`], and splicing the text returned by `make_addition`.
    pub fn edit_gui_window<F>(&mut self, window: impl Into<String>, what: &'static str, make_addition: F)
    where
        F: Fn(&str, &str, &[pdx::Token], pdx::Block) -> Result<String> + Send + Sync + 'static,
    {
        let window: Arc<str> = Arc::from(window.into());
        let needle: Arc<[u8]> = Arc::from(window.as_bytes());
        let wants: WantsFn = Arc::new(move |data| contains_bytes(data, &needle));
        let edit: DynamicEditFn = Arc::new(move |path, text| {
            if !text.contains(window.as_ref()) {
                return Ok(text.to_string());
            }
            let tokens = pdx::tokenize(text);
            let Some(block) = pdx::find_window(text, &tokens, window.as_ref()) else {
                return Ok(text.to_string());
            };
            let added = make_addition(path, text, &tokens, block)?;
            if added.is_empty() {
                return Ok(text.to_string());
            }
            let at = tokens[block.close].start;
            let mut out = String::with_capacity(text.len() + added.len());
            out.push_str(&text[..at]);
            out.push_str(&added);
            out.push_str(&text[at..]);
            Ok(out)
        });
        self.everywhere.push(Everywhere { start: "interface/", end: ".gui", wants, addition: Addition::DynamicEdit { what, edit } });
    }

    pub fn add(&mut self, normalized: &str, addition: Addition) {
        self.by_file.entry(normalized.to_string()).or_default().push(addition);
    }
}

/// Applies `additions` to the text of a game file, failing on the first error.
#[cfg(any(test, feature = "testing"))]
pub fn apply(text: &str, additions: &[Addition]) -> Result<String> {
    apply_for_path("", text, additions)
}

/// Like [`apply`], supplying the normalized file path to dynamic edits.
#[cfg(any(test, feature = "testing"))]
pub fn apply_for_path(path: &str, text: &str, additions: &[Addition]) -> Result<String> {
    let mut text = text.to_string();
    for addition in additions {
        match addition {
            Addition::Append(added) => {
                text.push('\n');
                text.push_str(added);
            }
            Addition::Edit { what, edit } => text = edit(&text).map_err(|e| format!("{what}: {e}"))?,
            Addition::DynamicEdit { what, edit } => text = edit(path, &text).map_err(|e| format!("{what}: {e}"))?,
        }
    }
    Ok(text)
}

/// Applies each addition independently so one incompatible target window (for
/// example, renamed by a UI overhaul mod) does not discard unrelated framework
/// edits or other mods' splices on the same file. Returns the resulting text
/// and any per-addition errors.
pub fn apply_best_effort(path: &str, text: &str, additions: &[Addition]) -> (String, Vec<String>) {
    let mut current = text.to_string();
    let mut errors = Vec::new();
    for addition in additions {
        let next = match addition {
            Addition::Append(added) => {
                current.push('\n');
                current.push_str(added);
                continue;
            }
            Addition::Edit { what, edit } => edit(&current).map_err(|e| format!("{what}: {e}")),
            Addition::DynamicEdit { what, edit } => edit(path, &current).map_err(|e| format!("{what}: {e}")),
        };
        match next {
            Ok(updated) => current = updated,
            Err(e) => errors.push(e),
        }
    }
    (current, errors)
}

#[cfg(test)]
mod tests {
    use super::{apply, apply_for_path, prefix, Addition, Plan};

    #[test]
    fn additions_to_every_file_follow_the_file_s_own() {
        let mut plan = Plan::default();
        plan.add("interface/core.gui", Addition::Append("own".into()));
        plan.add_to_every("interface/", ".gui", |data| data.starts_with(b"wanted"), Addition::Append("every".into()));
        let appended = |path, data: &[u8]| {
            plan.for_file(path, data).iter().map(|a| if let Addition::Append(t) = a { t.clone() } else { String::new() }).collect::<Vec<_>>()
        };
        assert_eq!(appended("interface/core.gui", b"wanted"), ["own", "every"]);
        assert_eq!(appended("interface/core.gui", b"other"), ["own"]);
        assert_eq!(appended("interface/topbar.gui", b"wanted"), ["every"]);
        assert!(appended("interface/topbar.gui", b"\xff other").is_empty());
        assert!(plan.may_add_to("interface/topbar.gui") && plan.may_add_to("interface/core.gui"));
        assert!(!plan.may_add_to("interface/core.gfx") && !plan.may_add_to("common/x.gui"));
    }

    #[test]
    fn splice_gui_window_matches_relocated_files_and_skips_comments_and_other_windows() {
        let mut plan = Plan::default();
        plan.splice_gui_window("single_unitpanel", "mod fragment", " iconType = { name = \"x\" } ".into());

        // Matches even if a UI overhaul mod moved the host window into a custom file name.
        let relocated = "guiTypes = { windowType = { name = \"single_unitpanel\" } }";
        let additions = plan.for_file("interface/custom_overhaul_units.gui", relocated.as_bytes());
        assert_eq!(additions.len(), 1);
        let out = apply_for_path("interface/custom_overhaul_units.gui", relocated, &additions).unwrap();
        assert!(out.contains("iconType = { name = \"x\" } }"), "{out}");

        // Files without the window name are never selected.
        let unrelated = "guiTypes = { windowType = { name = \"other\" } }";
        assert!(plan.for_file("interface/other.gui", unrelated.as_bytes()).is_empty());

        // Files mentioning the name only inside a comment are left unchanged.
        let commented = "guiTypes = { # single_unitpanel\n\twindowType = { name = \"other\" } }";
        let comment_adds = plan.for_file("interface/commented.gui", commented.as_bytes());
        assert_eq!(apply_for_path("interface/commented.gui", commented, &comment_adds).unwrap(), commented);
    }

    #[test]
    fn prefix_is_identifier_safe() {
        assert_eq!(prefix("regional-combat"), "eu4harmony_regional_combat_");
        assert_eq!(prefix("Hello.World"), "eu4harmony_hello_world_");
    }

    #[test]
    fn appends_and_best_effort_edits_apply_in_order() {
        let file = "guiTypes = { windowType = { name = \"w\" } }";
        let mut plan = Plan::default();
        plan.add("interface/test.gui", Addition::Append("spriteTypes = {}".into()));
        plan.splice_gui_window("w", "test window", " X ".into());
        let out = apply_for_path("interface/test.gui", file, &plan.for_file("interface/test.gui", file.as_bytes())).unwrap();
        assert!(out.ends_with("\nspriteTypes = {}"));
        assert!(out.contains(" X }"));
        let edited = apply(file, &[Addition::Edit { what: "upper", edit: |t| Ok(t.to_uppercase()) }]).unwrap();
        assert!(edited.starts_with("GUITYPES"));
        let failed = apply(file, &[Addition::Edit { what: "nothing", edit: |_| Err("no".into()) }]);
        assert_eq!(failed.unwrap_err(), "nothing: no");

        let mut best_effort_plan = Plan::default();
        best_effort_plan.edit_gui_window("w", "failing edit", |_, _, _, _| Err("boom".into()));
        best_effort_plan.splice_gui_window("w", "ok splice", " OK ".into());
        let (partial, errors) = super::apply_best_effort("interface/test.gui", file, &best_effort_plan.for_file("interface/test.gui", file.as_bytes()));
        assert_eq!(errors.len(), 1);
        assert!(partial.contains(" OK }"), "{partial}");
    }
}
