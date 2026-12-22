# ADR 0025: Constela Charges Every Retained Byte at One Seam

- Status: Accepted
- Date: 2026-10-25
- Deciders: Autumn maintainers
- Tags: constela, security, dos, memory
- Issue: #2626

## Context

`autumn_web::constela` renders documents that a language model writes. We
must treat each document as hostile. Before this ADR, the module had several
separate bounds: parse `Limits`, `RenderLimits`, and an allocation budget for
values that `concat`, `array`, `obj` and string `+` build.

Each bound was added for one path. Review of #2623 found three paths that
kept document bytes without a bound. It also found one accessibility bug:

1. A `state`, `var` or `param` read copied its value and charged nothing.
2. Each rendered portal kept a copy of its `target` string.
3. Validation kept one diagnostic per fault, each with a copy of the name.
4. A component with a literal `id`, used two times, rendered the same id two
   times.

The memory test for this ADR found two more paths. Each loop pass copied
every outer binding, and each component call copied its params.

## Decision

### One seam for retained bytes

The private module `constela::budget` holds the only budget type. A render
makes one `Budget`. A dispatch makes one `Budget`. Each copy and each
retained value charges the budget **before** it allocates:

- an evaluator copy of a value it reads,
- a value that the evaluator builds,
- route metadata, handler payloads, portal targets, and rendered ids.

Output bytes use one meter for the full render. The meter counts the body and
all portals. Each write to an output buffer goes through it.

### Read without copy

The evaluator returns `Cow<Value>`. A read of `lit`, `state`, `var` or
`param` borrows. It copies only when the caller must own the value, and that
copy is charged. A text node that shows a state field does not copy it.

The lexical environment holds values behind `Rc`. A loop iteration or a
component call does not copy the outer bindings.

### Bounded diagnostics

`Diagnostic::new` cuts `path` and `message` to
`MAX_DIAGNOSTIC_FIELD_BYTES`. Validation keeps at most `MAX_DIAGNOSTICS`
diagnostics, then adds one `constela.limit` diagnostic that tells the
generator to fix these first.

### Portal targets

Upstream lets a target be `body`, `head`, or any CSS selector. Thus we do not
use an allowlist. Validation rejects a target longer than
`MAX_PORTAL_TARGET_BYTES` (256). Each rendered portal also charges its target
and a fixed overhead to the budget.

### Duplicate ids are an error

The renderer records each rendered `id`. A second element with the same id
stops the render with `constela.duplicate`. The message gives the document id,
the rendered id, and the path of the first use.

Validation also rejects a literal `id` in an `each` body, when no `if` is
between them. A loop over an empty list renders, so only validation can find
this before the list grows.

An id must be one token, so a value with whitespace stops the render with
`constela.eval`. `true` and `""` name no element, so the attribute is omitted,
as for `false` and `null`.

We compared these options:

| Option | Result |
| --- | --- |
| Scope ids per component call or loop pass | Rejected. Ids change when the document changes. A host that targets `#c-email` with htmx or CSS breaks. A `for` that points out of the scope breaks. |
| Reject at validation only | Rejected. Validation cannot see computed ids or loop counts. |
| Reject at render, and reject sure repeats at validation | **Accepted.** HTML requires unique ids in one page; this check covers one render. A rendered id is always `id_prefix` followed by the document id. |

## Consequences

- A new path that copies or keeps a value must call the budget. The memory
  property test (`crates/autumn-web/tests/constela_memory.rs`, now
  `crates/autumn-constela/tests/constela_memory.rs`) and the `constela` fuzz
  target can find a path that does not. They do not prove that each path
  charges.
- Copies now count against the budget. A read that only shows a value does
  not. An action that copies a state value larger than 4 MiB fails. Before,
  the copy was free.
- A document that rendered duplicate ids now fails. The migration guide
  (`docs/migrations/0.9.0.md`) gives the fix.
- The budget bounds what is kept, not the work done. Paths are still built
  as strings for each node, so a very long key makes each path long, and
  comparisons are not metered. With the default `Limits` this costs CPU.
  Under `Limits::unbounded()` it also costs memory. Issue #3445 tracks a work
  meter and lazy paths.
- A `markdown` node is checked on its source length. The shared sanitizer is
  quadratic on deep nesting. Issue #3446 tracks it.

## Amendment: Markdown nodes

A `markdown` node was checked on bytes only (issue #4129). The Markdown parser
and the sanitizer each build a tree, and dense markup makes a node for each
byte or two. The parser then used up to 144 bytes, and the sanitizer up to
210 bytes, for each byte of source: 1.5 MB of `*a* ` peaked over 200 MiB.

- **Both trees have a node limit**, 50 000 or `max_nodes` if that is higher.
  `autumn_rich_text::render_user_content_html_metered` applies it. The trees
  are not alive at the same time, and each stays near 10 MiB at the default.
- **The parser's nodes are estimated from the source**, because the parser
  builds its tree before it gives the first event. The estimate knows which
  bytes start a node, and the cells that the parser adds to short table rows.
  `constela_memory.rs` checks it with dense and random Markdown. A new
  version of the parser can need a change to the estimate.
- **The sanitizer's nodes are counted** as the HTML is written.

We did not limit the source bytes of a node instead. A limit low enough for
dense markup (64 KiB) would refuse ordinary long text. We did not narrow the
memory claim to documents without `markdown`, because a `markdown` node is
the easiest way for a hostile document to use memory.

## Amendment: the evaluated tree

ADR 0060, phase 2, step 1 splits a render in two. `Document::evaluate`
builds an evaluated tree (`constela::tree`), and the serializer writes it as
HTML. This changes what a render holds at once.

- **Output is spent during evaluation.** The output meter spends each byte
  the tree will be written as, in the order it is written, before the markup
  exists. A render fails at the same node, with the same diagnostic, as when
  it wrote markup as it went.
- **The tree has its own meter, `TreeBytes`.** Its limit is
  `max_nodes × STRUCT_PER_NODE + 4 × max_output_bytes`, saturating, with no
  floor. `STRUCT_PER_NODE` is the most fixed structure one counted node can
  keep, computed from the sizes of the tree types: 296 bytes on a 64-bit
  target, a portal record and its target, which validation caps at 256
  bytes. Beyond its structure, no construct keeps more than four bytes for
  each byte of markup it spends. The worst case is an event binding with a
  one-byte event and no action: 65 bytes of tree for 19 of markup. An
  element packs its attribute names and values into one buffer and their
  lengths into another, a byte for each length under 128, so an attribute
  keeps at most three bytes for each one it writes, whatever its name or
  size. Each construct charges the tree after the node meter counted it and
  the output meter spent its markup, so the tree's charge never fails while
  those two hold. The proof is a table on `TreeBytes`. Unit tests pin every
  size and ratio it uses, and the render tests check that each charge is
  the bytes the finished tree holds. At the default limits the bound is
  31 577 216 bytes.
- **The peak is the tree and the output together.** `into_rendered` writes
  the body and each portal while the tree is alive, and drops each part of
  the tree once it is written. The peak of a render is the tree, plus its
  markup, plus what the budget holds. The largest tree we could build at
  the default limits (portals with long targets, empty `code` nodes, and
  elements with many short event bindings) is about 22 MB, and its render
  peaks at about 25 MiB, against about 10 MiB when the renderer wrote markup
  as it went. That is under the 40 MiB fixed headroom of the memory test and
  the fuzz target, and the memory test runs that shape.
- **Text keeps a charged copy.** A text node that showed a state string
  without a copy now keeps one in the tree until it is written, so a string
  shown once is held twice at the peak: in the tree and in the markup. The
  tree meter charges that copy, at its exact length.
