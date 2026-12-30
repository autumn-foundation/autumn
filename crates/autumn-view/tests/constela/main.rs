//! The lowering, end to end: documents parsed and evaluated by
//! `autumn_constela`, lowered, and read back as autumn-view trees.
//!
//! One test binary, so the lowering's tests link once. It builds only with
//! the `constela` feature; the property that renders HTML needs `html` too.

mod actions;
mod forms;
mod hosts;
mod page;
mod payload;
mod preflight;
mod props;
mod structure;
mod support;
mod tables;
mod web_only;
