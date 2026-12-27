//! Design tokens shared by framework-owned HTML surfaces.
//!
//! The tokens live in [`autumn_ui::tokens`], which builds without
//! autumn-web, so an app's UI crate and its preview read the same file. See
//! `docs/guide/widget-styling.md`.
//!
//! ```rust
//! use autumn_web::ui::tokens::TOKENS_CSS;
//!
//! let stylesheet = format!("{TOKENS_CSS}\nbody {{ background: var(--bg); }}");
//! assert!(stylesheet.contains("--bg"));
//! ```

pub use autumn_ui::tokens::{FLASH_CSS, TOKENS_CSS, inspect, table};
