//! Integration tests for the CMS starter.
//!
//! ```text
//! cargo test -p {{project_name}}                                    # smoke tests (no Docker)
//! cargo test -p {{project_name}} -- --include-ignored --test-threads=1   # full flow (needs Docker)
//! ```
//!
//! The ignored tests start a Postgres testcontainer and drive the real
//! registration → author → publish → read flow through the actual routes.
//! `--test-threads=1` is not optional: they share one process-global
//! `TestDb::shared()` container and each test truncates it, so running them
//! concurrently would race each other's data.

mod support;

mod accounts;
mod api;
mod comments;
mod import_export;
mod import_pages;
mod media;
mod menus_widgets;
mod pages;
mod permalinks_search;
mod posts;
mod revisions;
mod scheduling;
mod smoke;
mod taxonomy;
