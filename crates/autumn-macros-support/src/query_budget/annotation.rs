//! Statement annotations.

use super::cost::Cost;

pub(super) enum Annotation {
    Cost(u32),
    Exempt,
}

impl Annotation {
    /// The cost the annotation declares for its statement.
    pub(super) const fn cost(&self) -> Cost {
        match self {
            Self::Cost(n) => Cost::Exact(*n),
            Self::Exempt => Cost::ZERO,
        }
    }
}
