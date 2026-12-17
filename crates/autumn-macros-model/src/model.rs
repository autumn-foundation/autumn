//! `#[model]` attribute macro implementation.
//!
//! Generates four types from a single struct:
//! - The query type (original struct) with `Queryable`, `Selectable`
//! - A `NewX` insert type with `Insertable` (ID fields excluded)
//! - An `UpdateX` patch type with `Default` (ID fields excluded, all `Patch<T>`)
//! - A `XField` enum with one variant per mutable field (for audit/CDC payloads)
//!
//! Also generates on `UpdateDraft<Model>`:
//! - `from_patch(current, patch)` — merges a `Patch`-based update into a draft
//! - Per-field `DraftField` accessor methods for inspecting/overriding changes
//!
//! Recognises `#[id]`, `#[indexed]`, and `#[validate(...)]` field attributes.

mod args;
mod association_emit;
mod association_items;
mod associations;
mod classified;
mod collaborative;
mod columns;
mod confidential;
mod derivation;
mod expand;
mod factory;
mod field_attrs;
mod filter;
mod form;
mod normalize;
mod searchable;
mod secret_fields;
mod serde_adapters;
mod serde_attrs;
mod state_machine;
mod time_fields;
mod votable;
mod votable_items;

pub use self::expand::model_macro;
#[cfg(test)]
mod tests;
