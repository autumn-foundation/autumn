//! Integration tests for the CMS starter.
//!
//! ```text
//! cargo test -p {{project_name}}                                    # smoke tests (no Docker)
//! cargo test -p {{project_name}} -- --include-ignored --test-threads=1   # full flow (needs Docker)
//! ```
//!
//! The ignored tests start a Postgres testcontainer and drive the real
//! registration → author → publish → read flow through the actual routes.
//! Each test gets a new empty database (`TestDb::isolated`) with the migration
//! applied, so no test sees another test's rows. `--test-threads=1` is still
//! not optional: the cached reads and the `bootstrap()` registrations are
//! process-global, and `support::test_db()` holds the database of one test.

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
