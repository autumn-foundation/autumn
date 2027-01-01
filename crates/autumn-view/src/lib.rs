//! One semantic UI tree for Autumn, with a renderer per target.
//!
//! **Experimental.** A proof of concept for ADR 0060
//! (`docs/adr/0060-autumn-view-semantic-ui.md`). The API will change.
//!
//! An app describes a screen as a [`View`]: cards, headings, lists, buttons
//! that run typed actions, and regions an action can replace. Renderers give
//! the same tree to each target:
//!
//! | Target | Module | Feature |
//! |---|---|---|
//! | Tests, no browser | [`headless`] | none |
//! | HTML and htmx, through autumn-ui's widgets | `html` | `html` |
//! | JSON for a native client | `wire` | `wire` |
//!
//! With the `constela` feature, `constela` lowers a Constela document a
//! language model wrote to a [`View`], so generated UI reaches every renderer
//! above.
//!
//! An action returns an [`ActionOutcome`]: the regions it changed and the
//! [`Effect`]s it asks the client for. The web gets the regions as htmx
//! out-of-band swaps; a native client replaces the subtrees under their keys.
//!
//! The core uses std only. `tests/boundary.rs` keeps it so.
//!
//! ```
//! use autumn_view::headless::Screen;
//! use autumn_view::{ActionOutcome, ActionRef, Key, Space, Variant, button, card, region, stack, text};
//!
//! let count = Key::new("count")?;
//! let view = stack(Space::Md, [
//!     region(count.clone(), text("3 tasks")),
//!     card()
//!         .title("Today")
//!         .footer(button("Clear", ActionRef::new("clear")?).variant(Variant::Destructive))
//!         .into(),
//! ]);
//!
//! let mut screen = Screen::new(view)?;
//! let action = screen.click("Clear");
//! assert_eq!(action.name(), "clear");
//!
//! // The app's handler would build this from the action.
//! let outcome = ActionOutcome::new().replace(count, text("0 tasks"));
//! screen.apply(&outcome)?;
//! screen.assert_visible("0 tasks");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]
// Production code in this crate has no `unwrap()`. Keep it at zero.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

/// Compiles the examples of the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

pub mod action;
pub mod headless;
pub mod key;
pub mod outcome;
pub mod token;
pub mod view;

#[cfg(feature = "constela")]
pub mod constela;
#[cfg(feature = "html")]
pub mod html;
#[cfg(feature = "wire")]
pub mod wire;

pub use action::{Action, ActionError, ActionRef, DEFAULT_ACTION_PATH};
pub use key::{Key, KeyError};
pub use outcome::{ActionOutcome, Effect, Pending, Replaced};
pub use token::{Level, Space, Tone, Variant};
pub use view::{
    Button, Card, Choice, Column, Format, Input, Item, MAX_AREA_LEN, MAX_INPUT_LEN,
    MAX_REFRESH_SECONDS, Order, Pick, Picks, Select, Sort, Submit, TableRow, View, ViewError,
    accessible_name, all_picked, button, card, checkbox, choice, details, empty, form, heading,
    input, is_blank, item, link, link_button, list, muted, pick_table, picks, refresh, region, row,
    select, stack, stat, strong, submit, table, table_row, text, warning,
};
