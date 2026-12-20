//! The one place a render or a dispatch spends retained bytes.
//!
//! Each copy of a value, and each value that the pipeline keeps, charges a
//! [`Budget`] **before** it allocates. A new path that copies or keeps bytes
//! must call this module. The memory property test
//! (`crates/autumn-web/tests/constela_memory.rs`) and the `constela` fuzz target can find
//! a path that does not. They do not prove that each path charges. See
//! `docs/adr/0025-constela-retention-accounting.md`.
//!
//! Three byte meters, because they bound three different things:
//!
//! - [`Budget`]: values that the evaluator builds or copies, and values a
//!   render keeps outside its markup (metadata, payloads, portal targets,
//!   ids).
//! - [`Output`]: markup bytes, for the body and every portal together.
//! - [`TreeBytes`]: the evaluated view a render builds before it writes any
//!   markup: its nodes, attributes and bindings, and the text they hold. It
//!   is sized from the node and markup limits so that it never trips before
//!   one of them does.
//!
//! One more meter, fuel, bounds work and not bytes. See [`Budget::burn`].

// autumn-panic-gate: request-path module — it parses, validates and renders a
// document written by a language model, so every panic in it is reachable by
// hostile input and would be a 500 rather than a diagnostic. Production code
// path must be panic-free. See CONTRIBUTING.md "Request-path panic gate".
// Justify exceptions with #[allow(clippy::<lint>, reason = "…")] at the
// narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::borrow::Cow;
use std::cell::Cell;

use serde_json::Value;

use super::error::{ConstelaError, Diagnostic, codes};
use super::path::Path;
use super::tree::{Element, EvaluatedPortal, EventBinding, Island, Node};

/// The nominal bytes one value slot costs, before its contents.
///
/// Nominal, not `size_of::<Value>()`: with this weight a charge stays near the
/// JSON size of the value, which is what a document author can see. The
/// bound stays linear in the real size, which is what it is for.
pub const SLOT_BYTES: usize = 8;

/// Bytes of scanning that cost one unit of fuel.
///
/// A comparison or a search runs at memory speed. One unit buys about as much
/// time as one `eval_ref` call when it covers this many bytes.
pub const SCAN_BLOCK_BYTES: usize = 64;

/// Bytes that a render or a dispatch may build, copy or keep.
///
/// Shared by every expression in one render, or in one dispatch. A budget per
/// expression bounds each value and not the sum.
#[derive(Debug)]
pub struct Budget {
    remaining: Cell<usize>,
    limit: usize,
    fuel: Cell<u64>,
    fuel_limit: u64,
}

impl Budget {
    /// A budget of `limit` bytes.
    pub const fn new(limit: usize) -> Self {
        Self {
            remaining: Cell::new(limit),
            limit,
            fuel: Cell::new(u64::MAX),
            fuel_limit: u64::MAX,
        }
    }

    /// The same budget, with `fuel` units of work. Without this call, work is
    /// not metered.
    #[must_use]
    pub const fn with_fuel(mut self, fuel: u64) -> Self {
        self.fuel = Cell::new(fuel);
        self.fuel_limit = fuel;
        self
    }

    /// Spend `units` of work, or fail with [`codes::RENDER_LIMIT`] at `path`.
    ///
    /// Byte charges bound what a render keeps. Fuel bounds what it does.
    pub fn burn(&self, units: u64, path: Path<'_>) -> Result<(), ConstelaError> {
        let left = self.fuel.get();
        if units > left {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::RENDER_LIMIT,
                format!(
                    "the document asks for more than the {}-unit work fuel limit",
                    self.fuel_limit
                ),
            )));
        }
        self.fuel.set(left.saturating_sub(units));
        Ok(())
    }

    /// Spend fuel for `bytes` that a comparison or a scan reads.
    ///
    /// One unit for each started [`SCAN_BLOCK_BYTES`]. Call it before the scan.
    pub fn burn_scan(&self, bytes: usize, path: Path<'_>) -> Result<(), ConstelaError> {
        let units = u64::try_from(bytes.div_ceil(SCAN_BLOCK_BYTES)).unwrap_or(u64::MAX);
        self.burn(units, path)
    }

    /// The most bytes the fuel left can pay to scan.
    fn scan_cap(&self) -> usize {
        usize::try_from(self.fuel.get())
            .unwrap_or(usize::MAX)
            .saturating_mul(SCAN_BLOCK_BYTES)
    }

    /// Spend fuel for walking all of `value`, as a search or a shift does.
    ///
    /// Measured up to what the fuel left can pay for. Free when work is not
    /// metered.
    pub fn burn_value(&self, value: &Value, path: Path<'_>) -> Result<(), ConstelaError> {
        if self.fuel_limit == u64::MAX {
            return Ok(());
        }
        self.burn_scan(approx_bytes(value, self.scan_cap()), path)
    }

    /// Spend fuel for comparing two values: the size of the smaller one.
    ///
    /// Each value is measured up to what the fuel left can pay for, so the
    /// measuring is bounded too. Free when work is not metered.
    pub fn burn_compare(
        &self,
        left: &Value,
        right: &Value,
        path: Path<'_>,
    ) -> Result<(), ConstelaError> {
        if self.fuel_limit == u64::MAX || !same_shape(left, right) {
            return Ok(());
        }
        let cap = self.scan_cap();
        // Measure one side, then stop the other at that size: the walk of
        // the larger value is bounded by the smaller.
        let first = approx_bytes(left, cap);
        let smaller = first.min(approx_bytes(right, first));
        self.burn_scan(smaller, path)
    }

    /// Spend `bytes`, or fail with [`codes::RENDER_LIMIT`] at `path`.
    pub fn charge(&self, bytes: usize, path: Path<'_>) -> Result<(), ConstelaError> {
        let remaining = self.remaining.get();
        if bytes > remaining {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::RENDER_LIMIT,
                format!(
                    "values built or kept here go over the {}-byte allocation budget",
                    self.limit
                ),
            )));
        }
        self.remaining.set(remaining.saturating_sub(bytes));
        Ok(())
    }

    /// Spend the approximate size of `value`.
    pub fn charge_value(&self, value: &Value, path: Path<'_>) -> Result<(), ConstelaError> {
        self.charge(approx_bytes(value, self.remaining.get()), path)
    }

    /// Own `value`. A borrowed value is charged, then copied. An owned value
    /// was charged when it was built.
    pub fn own(&self, value: Cow<'_, Value>, path: Path<'_>) -> Result<Value, ConstelaError> {
        match value {
            Cow::Owned(value) => Ok(value),
            Cow::Borrowed(value) => {
                self.charge_value(value, path)?;
                Ok(value.clone())
            }
        }
    }

    /// Own `text`. Borrowed text is charged, then copied. Owned text was
    /// charged when it was built.
    pub fn own_str(&self, text: Cow<'_, str>, path: Path<'_>) -> Result<String, ConstelaError> {
        match text {
            Cow::Owned(text) => Ok(text),
            Cow::Borrowed(text) => {
                self.charge(text.len(), path)?;
                Ok(text.to_string())
            }
        }
    }
}

/// A JSON writer that charges a [`Budget`] for each chunk before it keeps it.
///
/// For text whose size is known only while it is written, such as a
/// serialized payload. The charge is exact.
pub struct ChargingWriter<'b> {
    budget: &'b Budget,
    path: Path<'b>,
    out: Vec<u8>,
    refused: Option<ConstelaError>,
}

impl<'b> ChargingWriter<'b> {
    /// A writer that charges `budget`, and reports at `path`.
    pub const fn new(budget: &'b Budget, path: Path<'b>) -> Self {
        Self {
            budget,
            path,
            out: Vec::new(),
            refused: None,
        }
    }

    /// Serialize `value`, charging each chunk as it is written.
    ///
    /// # Errors
    ///
    /// [`codes::RENDER_LIMIT`] when the text goes over the budget, or
    /// [`codes::EVAL`] when the value cannot be serialized.
    pub fn serialize(mut self, value: &impl serde::Serialize) -> Result<String, ConstelaError> {
        let written = serde_json::to_writer(&mut self, value);
        if let Some(refused) = self.refused {
            return Err(refused);
        }
        let path = self.path;
        let failed = |message: String| {
            ConstelaError::Render(Diagnostic::new(path.to_string(), codes::EVAL, message))
        };
        written.map_err(|err| failed(format!("value could not be serialized: {err}")))?;
        String::from_utf8(self.out)
            .map_err(|err| failed(format!("serialized value is not UTF-8: {err}")))
    }
}

impl std::io::Write for ChargingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Err(refused) = self.budget.charge(buf.len(), self.path) {
            self.refused = Some(refused);
            return Err(std::io::Error::other("allocation budget spent"));
        }
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Bytes of markup that one render may write, across all its buffers.
///
/// One meter for the body and every portal. Evaluation spends each byte the
/// evaluated view will be written as, in the order the markup is written, so
/// a render fails at the same node whether or not the markup exists yet.
#[derive(Debug)]
pub struct Output {
    written: Cell<usize>,
    limit: usize,
}

impl Output {
    /// A meter of `limit` bytes.
    pub const fn new(limit: usize) -> Self {
        Self {
            written: Cell::new(0),
            limit,
        }
    }

    /// The bytes that can still be written.
    pub const fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.written.get())
    }

    /// Fail if `extra` more bytes would go over the limit. Writes nothing.
    ///
    /// Call this before an allocation whose result is written later, such as
    /// an escaped copy.
    pub fn check(&self, extra: usize, path: Path<'_>) -> Result<(), ConstelaError> {
        if self.written.get().saturating_add(extra) > self.limit {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::RENDER_LIMIT,
                format!(
                    "render would produce more than {} bytes of markup",
                    self.limit
                ),
            )));
        }
        Ok(())
    }

    /// Spend `bytes` of markup, or fail with [`codes::RENDER_LIMIT`] at
    /// `path` and spend nothing.
    pub fn spend(&self, bytes: usize, path: Path<'_>) -> Result<(), ConstelaError> {
        self.check(bytes, path)?;
        self.written.set(self.written.get().saturating_add(bytes));
        Ok(())
    }
}

/// The bytes of one node's slot in the list that holds it.
pub const NODE_BYTES: usize = size_of::<Node>();

/// The fixed structure an element keeps: its slot, and the boxed
/// [`Element`].
pub const ELEMENT_STRUCT: usize = NODE_BYTES.saturating_add(size_of::<Element>());

/// The fixed structure a `code` node keeps: the `pre` and `code` elements
/// it is written as, and the slot of its text.
pub const CODE_STRUCT: usize = ELEMENT_STRUCT.saturating_mul(2).saturating_add(NODE_BYTES);

/// The fixed structure an island keeps: its slot, and the boxed [`Island`].
pub const ISLAND_STRUCT: usize = NODE_BYTES.saturating_add(size_of::<Island>());

/// The fixed structure a portal keeps: its [`EvaluatedPortal`] record, and
/// its target, which validation caps at
/// [`MAX_PORTAL_TARGET_BYTES`](super::policy::MAX_PORTAL_TARGET_BYTES).
pub const PORTAL_STRUCT: usize =
    size_of::<EvaluatedPortal>().saturating_add(super::policy::MAX_PORTAL_TARGET_BYTES);

/// The most fixed structure one counted node can add to the evaluated view.
///
/// The largest of [`ELEMENT_STRUCT`], [`CODE_STRUCT`], [`ISLAND_STRUCT`],
/// [`PORTAL_STRUCT`] and [`NODE_BYTES`] (a text or `markdown` node). On a
/// 64-bit target that is the portal's, 296 bytes. See [`TreeBytes`].
pub const STRUCT_PER_NODE: usize = max(
    max(ELEMENT_STRUCT, CODE_STRUCT),
    max(max(ISLAND_STRUCT, PORTAL_STRUCT), NODE_BYTES),
);

/// The bytes one event binding keeps besides its strings.
pub const BINDING_STRUCT: usize = size_of::<EventBinding>();

/// Bytes the evaluated view may keep, beyond its fixed structure, for each
/// byte of markup a render spends.
///
/// The largest ratio of kept bytes to markup bytes is an event binding's
/// with a one-byte event and an empty action: 65 bytes of view (the 64-byte
/// [`EventBinding`] and the event) for 19 of markup
/// (` data-constela-on-e`), 65 / 19 ≈ 3.42. Validation requires an action
/// name, so no real binding gets that close: with a one-byte action it is
/// 66 / 23. An attribute keeps at most 3 bytes for each byte it writes,
/// whatever its name. Four covers all of them. See [`TreeBytes`].
pub const TREE_BYTES_PER_OUTPUT_BYTE: usize = 4;

const fn max(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

/// Bytes the evaluated view of one render may keep:
/// `max_nodes × STRUCT_PER_NODE + TREE_BYTES_PER_OUTPUT_BYTE ×
/// max_output_bytes`, saturating.
///
/// Every node, attribute, binding and string of the view is charged here at
/// the bytes its allocation asks for: no `String` or `Vec` with spare
/// capacity stays in the view. Allocator overhead is not counted. The
/// title and metadata are not part of the view; they are on the [`Budget`].
///
/// # Why this meter never trips
///
/// Each counted node charges this meter at most once, after the node meter
/// counted it and after the output meter spent its markup. The charge is
/// fixed structure plus variable bytes. In the table, `n` and `v` are an
/// attribute's name and value bytes, `len(x)` is the 1 to 10 bytes its
/// packed table takes to write the length `x` (1 under 128, and never more
/// than `x` for `x ≥ 1`), and `k` is the element's attribute count:
///
/// | Construct | Structure (64-bit) | Variable bytes kept | Markup spent first |
/// | --- | --- | --- | --- |
/// | element | slot + [`Element`]: 24 + 96 = 120 | attributes: `len(k)`, then per attribute `n + v + len(n) + len(v)` | per attribute ` name`, or ` name="value"` escaped: ≥ 1 + n + v |
/// | | | per binding: 64 + event + action + payload | ` data-constela-on-event`, then `="action"` when there is one: ≥ 18 + event + action, and ` data-constela-payload-event="payload"`: ≥ 26 + event + payload |
/// | | | `ref`: its bytes | ` data-constela-ref`, then `="ref"`: ≥ 18 + ref |
/// | `code` | `pre` and `code`: 2 × 120, and the text's slot: 24, only when there is text; 264 at most | class: `len(1) + len(5) + len(9 + language)` + 5 + 9 + language = 17 + language; text: its bytes | ` class="language-…"`: 18 + language; text escaped: ≥ its bytes |
/// | island | slot + [`Island`]: 24 + 40 = 64 | id | the wrapper with the id escaped: ≥ 55 + id |
/// | text | slot: 24 | text | text escaped: ≥ text |
/// | `markdown` | slot: 24 | sanitized HTML | the same bytes |
/// | portal | [`EvaluatedPortal`] + target: 40 + ≤ 256 = 296 | none | none |
/// | `if`, `each`, `component`, `slot`, boundaries | none | none | none |
///
/// A portal writes no markup of its own, so its target is structure: a
/// [`Document`](super::Document) is always validated, and validation caps a
/// target at [`MAX_PORTAL_TARGET_BYTES`](super::policy::MAX_PORTAL_TARGET_BYTES).
///
/// Structure is at most [`STRUCT_PER_NODE`] per counted node. Variable bytes
/// are at most [`TREE_BYTES_PER_OUTPUT_BYTE`] times the markup the same
/// construct spent:
///
/// - attributes: `len(x) ≤ 1 + x`, and `len(k) ≤ k` gives each attribute at
///   most one byte of count, so each keeps at most
///   `n + v + (1 + n) + (1 + v) + 1 = 3 + 2n + 2v ≤ 3 × (1 + n + v)`: three
///   bytes per markup byte, for a name of any length;
/// - a binding: `64 + e + a ≤ 4 × (18 + e + a)` for any event and action,
///   with 65 / 19 the worst (see [`TREE_BYTES_PER_OUTPUT_BYTE`]); a payload
///   `p ≤ 26 + e + p`, and a `ref` `r ≤ 18 + r`;
/// - the `code` class keeps fewer bytes than it writes, and text, ids and
///   sanitized markup keep at most what they write.
///
/// The markup of different constructs is disjoint, so after `N` nodes and
/// `O` bytes of markup the view holds at most `N × STRUCT_PER_NODE + 4 × O`.
/// The node meter keeps `N ≤ max_nodes`, the output meter keeps
/// `O ≤ max_output_bytes`, and both have passed when the charge is made, so
/// the charge is within this limit.
///
/// While that inequality holds, no document reaches this meter's error: a
/// render that fails, fails on the node, output or allocation meter, at the
/// same place as before the view existed. The meter stays as a check on the
/// inequality, which a new field or a new construct could break. The unit
/// tests pin every size and ratio above, and the render tests compare each
/// charge with the bytes the finished view holds.
///
/// At the default limits the view is at most 50 000 × 296 + 4 × 4 MiB =
/// 31 577 216 bytes. While a list of nodes is being built its `Vec` can also
/// hold up to its length again in spare capacity, which goes when the list
/// is boxed.
#[derive(Debug)]
pub struct TreeBytes {
    remaining: Cell<usize>,
    limit: usize,
}

impl TreeBytes {
    /// The meter for a render under `max_nodes` and `max_output_bytes`.
    pub const fn new(max_nodes: usize, max_output_bytes: usize) -> Self {
        let limit = max_nodes
            .saturating_mul(STRUCT_PER_NODE)
            .saturating_add(max_output_bytes.saturating_mul(TREE_BYTES_PER_OUTPUT_BYTE));
        Self {
            remaining: Cell::new(limit),
            limit,
        }
    }

    /// The bytes this meter allows in all.
    #[cfg(test)]
    pub const fn limit(&self) -> usize {
        self.limit
    }

    /// The bytes charged so far.
    #[cfg(test)]
    pub const fn spent(&self) -> usize {
        self.limit.saturating_sub(self.remaining.get())
    }

    /// Spend `bytes`, or fail with [`codes::RENDER_LIMIT`] at `path` and
    /// spend nothing.
    pub fn charge(&self, bytes: usize, path: Path<'_>) -> Result<(), ConstelaError> {
        let remaining = self.remaining.get();
        if bytes > remaining {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::RENDER_LIMIT,
                format!(
                    "the evaluated view keeps more than its {}-byte budget",
                    self.limit
                ),
            )));
        }
        self.remaining.set(remaining.saturating_sub(bytes));
        Ok(())
    }
}

/// Whether `==` on these values must read their contents.
///
/// Values of two kinds, or containers and strings of two lengths, are
/// unequal at once. That compare reads nothing.
fn same_shape(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::String(a), Value::String(b)) => a.len() == b.len(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len(),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len(),
        _ => std::mem::discriminant(left) == std::mem::discriminant(right),
    }
}

/// The approximate bytes of `value`, counted without recursion and stopping
/// once `cap` is passed.
///
/// No recursion, because the value can come from a document. The early stop
/// is enough, because the only question is "is this too big".
pub fn approx_bytes(value: &Value, cap: usize) -> usize {
    let mut total = 0usize;
    let mut stack = vec![value];
    while let Some(current) = stack.pop() {
        total = total.saturating_add(match current {
            Value::Null | Value::Bool(_) | Value::Number(_) => SLOT_BYTES,
            Value::String(text) => text.len(),
            Value::Array(items) => SLOT_BYTES.saturating_mul(items.len()),
            Value::Object(entries) => entries
                .keys()
                .map(|key| key.len().saturating_add(SLOT_BYTES))
                .fold(0usize, usize::saturating_add),
        });
        // Checked before the children are stacked, so a huge container is
        // refused without a stack entry for each child.
        if total > cap {
            return total;
        }
        match current {
            Value::Array(items) => stack.extend(items.iter()),
            Value::Object(entries) => stack.extend(entries.iter().map(|(_, value)| value)),
            _ => {}
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_charge_spends_and_an_overdraft_fails() {
        let budget = Budget::new(10);
        budget.charge(6, Path::root("a")).expect("fits");
        budget.charge(4, Path::root("b")).expect("fits exactly");
        let err = budget.charge(1, Path::root("c")).expect_err("over");
        assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
        assert_eq!(err.diagnostics()[0].path, "c");
    }

    #[test]
    fn a_failed_charge_spends_nothing() {
        let budget = Budget::new(10);
        budget.charge(11, Path::root("a")).expect_err("over");
        budget
            .charge(10, Path::root("b"))
            .expect("the full budget is still there");
    }

    #[test]
    fn owning_a_borrowed_value_charges_its_size() {
        let budget = Budget::new(100);
        let value = json!("x".repeat(60));
        let owned = budget
            .own(Cow::Borrowed(&value), Path::root("p"))
            .expect("fits");
        assert_eq!(owned, value);
        budget
            .own(Cow::Borrowed(&value), Path::root("p"))
            .expect_err("second copy is over");
    }

    #[test]
    fn owning_an_owned_value_charges_nothing() {
        let budget = Budget::new(0);
        let owned = budget
            .own(Cow::Owned(json!("x".repeat(60))), Path::root("p"))
            .expect("built values were charged when built");
        assert_eq!(owned.as_str().map(str::len), Some(60));
    }

    #[test]
    fn a_charging_writer_charges_the_exact_text() {
        let budget = Budget::new(100);
        let text = ChargingWriter::new(&budget, Path::root("p"))
            .serialize(&json!({"a": "x\"y"}))
            .expect("fits");
        assert_eq!(text, r#"{"a":"x\"y"}"#);
        budget
            .charge(100 - text.len(), Path::root("p"))
            .expect("charged exactly");
        budget.charge(1, Path::root("p")).expect_err("nothing left");
    }

    #[test]
    fn a_charging_writer_stops_at_the_budget() {
        let budget = Budget::new(10);
        let err = ChargingWriter::new(&budget, Path::root("p"))
            .serialize(&json!("x".repeat(100)))
            .expect_err("over");
        assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
    }

    #[test]
    fn output_counts_every_buffer_against_one_limit() {
        let output = Output::new(8);
        // The body's bytes, then a portal's.
        output.spend(4, Path::root("a")).expect("fits");
        output.spend(4, Path::root("b")).expect("fits exactly");
        let err = output.spend(1, Path::root("c")).expect_err("over");
        assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
        assert_eq!(err.diagnostics()[0].path, "c");
        assert_eq!(output.remaining(), 0);
    }

    #[test]
    fn a_failed_spend_spends_nothing() {
        let output = Output::new(8);
        output.spend(9, Path::root("a")).expect_err("over");
        output.spend(8, Path::root("b")).expect("all of it is left");
    }

    #[test]
    fn the_tree_meter_fails_past_its_limit_and_a_failed_charge_spends_nothing() {
        // One node and 2 bytes of markup.
        let tree = TreeBytes::new(1, 2);
        let limit = STRUCT_PER_NODE + 2 * TREE_BYTES_PER_OUTPUT_BYTE;
        tree.charge(limit + 1, Path::root("a")).expect_err("over");
        tree.charge(limit, Path::root("b"))
            .expect("all of it is left");
        let err = tree.charge(1, Path::root("c")).expect_err("over");
        assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
        assert_eq!(err.diagnostics()[0].path, "c");
        assert!(
            err.diagnostics()[0]
                .message
                .contains(&format!("{limit}-byte")),
            "{err}"
        );
    }

    /// The sizes and ratios the proof on [`TreeBytes`] counts.
    mod tree_proof {
        use super::super::*;
        use crate::constela::policy;
        use crate::constela::tree::{
            ISLAND_OPEN, ISLAND_OPEN_END, ISLAND_STRATEGY, PackedAttributes, len_bytes,
        };

        const R: usize = TREE_BYTES_PER_OUTPUT_BYTE;

        #[cfg(target_pointer_width = "64")]
        #[test]
        fn the_sizes_are_the_ones_the_table_states() {
            assert_eq!(size_of::<Node>(), 24);
            assert_eq!(size_of::<Element>(), 96);
            assert_eq!(size_of::<Island>(), 40);
            assert_eq!(size_of::<EvaluatedPortal>(), 40);
            assert_eq!(size_of::<EventBinding>(), 64);
            assert_eq!(ELEMENT_STRUCT, 120);
            assert_eq!(CODE_STRUCT, 264);
            assert_eq!(ISLAND_STRUCT, 64);
            assert_eq!(PORTAL_STRUCT, 296);
            assert_eq!(STRUCT_PER_NODE, 296);
            assert_eq!(
                TreeBytes::new(50_000, 4 * 1024 * 1024).limit(),
                31_577_216,
                "the default-limit bound the docs quote"
            );
        }

        #[test]
        fn every_construct_fits_its_structure_allowance() {
            for structure in [
                ELEMENT_STRUCT,
                CODE_STRUCT,
                ISLAND_STRUCT,
                PORTAL_STRUCT,
                NODE_BYTES,
            ] {
                assert!(structure <= STRUCT_PER_NODE);
            }
            assert_eq!(
                PORTAL_STRUCT,
                size_of::<EvaluatedPortal>() + policy::MAX_PORTAL_TARGET_BYTES
            );
        }

        /// The least markup an attribute is written as.
        fn attribute_markup(name: usize, value: usize) -> usize {
            if value == 0 {
                1 + name
            } else {
                1 + name + 2 + value + 1
            }
        }

        #[test]
        fn an_attribute_keeps_at_most_three_bytes_per_markup_byte() {
            // The bound the proof uses for a length, at every size class.
            for x in (0..=300).chain([16_383, 16_384, 1 << 21, usize::MAX]) {
                assert!(len_bytes(x) <= x.max(1), "{x}");
            }
            // Every allowed name, and the shortest of each family, with a
            // range of values, alone and among many.
            let mut names: Vec<&str> = policy::ALLOWED_ATTRS.to_vec();
            names.extend(policy::URL_ATTRS);
            names.extend(["data-a", "aria-a", "class", "rel"]);
            for name in &names {
                assert!(policy::is_allowed_attr(name), "{name}");
            }
            for value in [0, 1, 2, 127, 128, 300] {
                let value = "v".repeat(value);
                for count in [1, 2, 127, 128, 1_000] {
                    for name in &names {
                        let pairs = vec![(*name, value.as_str()); count];
                        let kept = PackedAttributes::pack(&pairs).heap_bytes();
                        let markup = count * attribute_markup(name.len(), value.len());
                        assert!(kept <= 3 * markup, "{count} × {name}={}", value.len());
                        assert!(kept <= R * markup);
                    }
                }
            }
            // The arithmetic bound, for names and values of any length,
            // even the empty name no document can have.
            for name in 0..300 {
                for value in 0..300 {
                    let kept = name + value + len_bytes(name) + len_bytes(value) + 1;
                    assert!(kept <= 3 * attribute_markup(name, value), "{name}, {value}");
                }
            }
        }

        #[test]
        fn a_binding_keeps_at_most_r_bytes_per_markup_byte() {
            let on = " data-constela-on-".len();
            let payload = " data-constela-payload-".len() + "=\"\"".len();
            for event in 1..32 {
                for action in 0..32 {
                    let markup = on + event + if action == 0 { 0 } else { action + 3 };
                    assert!(
                        BINDING_STRUCT + event + action <= R * markup,
                        "{event} {action}"
                    );
                    // A payload is never empty: JSON text is at least one byte.
                    for json in [1, 2, 100] {
                        assert!(json <= R * (payload + event + json));
                    }
                }
            }
            // The worst case is a one-byte event with no action, and on a
            // 64-bit target four is the least whole ratio that covers it.
            assert_eq!(on + 1, 19);
            if cfg!(target_pointer_width = "64") {
                assert_eq!(BINDING_STRUCT + 1, 65);
                assert!(BINDING_STRUCT + 1 > (R - 1) * (on + 1));
            }
            // `ref`: its bytes, written as ` data-constela-ref="ref"`.
            for name in 0..32 {
                let markup = " data-constela-ref".len() + if name == 0 { 0 } else { name + 3 };
                assert!(name <= R * markup);
            }
        }

        #[test]
        fn code_islands_text_and_markup_keep_at_most_r_bytes_per_markup_byte() {
            // `code`: the class attribute against ` class="language-…"`.
            for language in 1..=32 {
                let class = format!("language-{}", "a".repeat(language));
                let kept = PackedAttributes::pack(&[("class", class)]).heap_bytes();
                assert_eq!(kept, 17 + language);
                let markup = " class=\"language-".len() + language + 1;
                assert!(kept <= markup, "{language}");
            }
            // An island keeps its id, written escaped inside the wrapper.
            let wrapper = ISLAND_OPEN.len() + ISLAND_STRATEGY.len() + ISLAND_OPEN_END.len();
            assert_eq!(wrapper, 55);
            for id in 0..64 {
                assert!(id <= R * (wrapper + id));
            }
            // Text keeps at most the bytes it writes escaped, and sanitized
            // markup exactly the bytes it writes.
            for text in ["", "a", "<&>\"'", "é€"] {
                assert!(text.len() <= R * crate::constela::tree::escaped_len(text));
            }
        }
    }

    #[test]
    fn approx_bytes_counts_strings_keys_and_slots() {
        let value = json!({"ab": ["xyz", 1]});
        let expected = (2 + SLOT_BYTES) + 2 * SLOT_BYTES + 3 + SLOT_BYTES;
        assert_eq!(approx_bytes(&value, usize::MAX), expected);
    }

    #[test]
    fn approx_bytes_stops_once_past_the_cap() {
        let value = json!(["x".repeat(100), "y".repeat(100)]);
        assert!(approx_bytes(&value, 50) > 50);
        assert!(approx_bytes(&value, 50) < 2 * SLOT_BYTES + 200);
    }

    #[test]
    fn fuel_spends_and_an_overdraft_fails() {
        let budget = Budget::new(0).with_fuel(10);
        budget.burn(6, Path::root("a")).expect("fits");
        budget.burn(4, Path::root("b")).expect("fits exactly");
        let err = budget.burn(1, Path::root("c")).expect_err("over");
        assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
        assert_eq!(err.diagnostics()[0].path, "c");
    }

    #[test]
    fn a_scan_burns_one_unit_for_each_started_block() {
        let budget = Budget::new(0).with_fuel(3);
        budget.burn_scan(0, Path::root("p")).expect("free");
        budget.burn_scan(1, Path::root("p")).expect("one block");
        budget
            .burn_scan(SCAN_BLOCK_BYTES + 1, Path::root("p"))
            .expect("two blocks");
        budget
            .burn_scan(1, Path::root("p"))
            .expect_err("fuel is spent");
    }

    #[test]
    fn a_comparison_burns_the_smaller_value() {
        let budget = Budget::new(0).with_fuel(10);
        let big = json!("x".repeat(100_000));
        budget
            .burn_compare(&big, &json!("y"), Path::root("p"))
            .expect("different lengths: nothing is read");
        let err = budget
            .burn_compare(&big, &big, Path::root("p"))
            .expect_err("two big values");
        assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
    }

    #[test]
    fn a_comparison_of_two_kinds_reads_nothing() {
        let budget = Budget::new(0).with_fuel(1);
        let items = json!(vec![0; 100_000]);
        budget
            .burn_compare(&items, &json!(1), Path::root("p"))
            .expect("kinds differ");
        budget
            .burn_compare(&items, &json!([1]), Path::root("p"))
            .expect("lengths differ");
    }

    #[test]
    fn unmetered_work_is_free() {
        let budget = Budget::new(0);
        let big = json!("x".repeat(100_000));
        budget.burn_value(&big, Path::root("p")).expect("free");
        budget
            .burn_compare(&big, &big, Path::root("p"))
            .expect("free");
    }

    #[test]
    fn a_scan_of_a_full_block_costs_one_unit() {
        let budget = Budget::new(0).with_fuel(1);
        budget
            .burn_scan(SCAN_BLOCK_BYTES, Path::root("p"))
            .expect("one block is one unit");
        budget.burn(1, Path::root("p")).expect_err("spent");

        let budget = Budget::new(0).with_fuel(1);
        budget
            .burn_scan(SCAN_BLOCK_BYTES + 1, Path::root("p"))
            .expect_err("one byte more is a second unit");
    }

    #[test]
    fn a_failed_burn_spends_nothing() {
        let budget = Budget::new(0).with_fuel(5);
        budget.burn(6, Path::root("p")).expect_err("over");
        budget
            .burn(5, Path::root("p"))
            .expect("all the fuel is left");
    }

    #[test]
    fn measuring_a_huge_value_stops_at_the_fuel() {
        let budget = Budget::new(0).with_fuel(2);
        let huge = json!(vec!["x".repeat(1000); 10_000]);
        budget
            .burn_value(&huge, Path::root("p"))
            .expect_err("far over two units");
    }

    #[test]
    fn a_failed_burn_names_the_fuel_limit() {
        let budget = Budget::new(0).with_fuel(0);
        let err = budget.burn(1, Path::root("p")).expect_err("over");
        assert!(err.diagnostics()[0].message.contains("fuel"));
    }
}
