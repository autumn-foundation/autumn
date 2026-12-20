//! The lowering, end to end: documents parsed and evaluated by
//! `autumn_web::constela`, lowered, and read back as autumn-view trees.
//!
//! One test binary, so the crate links its tests once.

mod actions;
mod boundary;
mod hosts;
mod page;
mod payload;
mod preflight;
mod props;
mod raw;
mod structure;
mod support;
