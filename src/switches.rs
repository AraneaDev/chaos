//! What the files with a switch for every mutant have in common, in every language.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    pub id: u32,
    pub reason: &'static str,
}

/// The only reason that is a fault of Chaos itself, so the text of a report names it.
pub(crate) const NOT_VALID: &str = "its change is not valid Python here";
