//! Shared UI primitives for framework-owned HTML surfaces.
//!
//! Holds design tokens that actuator, error pages, and first-party plugins
//! (e.g. `autumn-admin-plugin`) all reference so the visual language stays
//! consistent, plus reusable Maud renderers like the
//! [`pagination`] pager control that apps and plugins share.

/// Reusable Maud pagination-nav renderers (offset and cursor).
#[cfg(feature = "maud")]
pub mod pagination;
pub mod theme;
pub mod tokens;

/// Widget component CSS. It lives in [`autumn_ui::widgets_css`], so a UI
/// crate's preview serves the same rules.
///
/// Gated on `maud` like every module it backs (`form`, `widgets`, `wizard`,
/// `pagination`, `storage::form_helper`, `job_tracking`'s render helpers).
/// No widget emits an `autumn-*` class without maud.
#[cfg(feature = "maud")]
pub use autumn_ui::widgets_css::{WIDGETS_COMPONENT_CSS, WIDGETS_CSS, WIDGETS_CSS_PATH};
