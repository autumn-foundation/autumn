//! Server-side rendering of a validated [`Document`](super::Document).
//!
//! A render is two steps. Evaluation, here, expands the document against a
//! [`RenderContext`] into an [`EvaluatedUi`]: every policy check, coercion,
//! id prefix and limit is applied while the tree is built. The serializer in
//! [`tree`](super::tree) then writes the tree as HTML, and is the one place
//! that escapes. See that module for the escaping guarantee.
//!
//! Evaluation spends the output meter for each byte the tree will be written
//! as, in the order the bytes are written, so a render fails with the same
//! diagnostic at the same node whether the markup is written now or later.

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
use std::collections::BTreeMap;
use std::rc::Rc;

use maud::Html;
use serde_json::{Map, Value};

use super::ast::{EventHandler, Expr, Node, PayloadSpec, Prop};
use super::budget::{
    BINDING_STRUCT, Budget, ChargingWriter, ELEMENT_STRUCT, ISLAND_STRUCT, NODE_BYTES, Output,
    TreeBytes,
};
use super::error::{ConstelaError, Diagnostic, codes, excerpt};
use super::eval::{Bound, Env, EvalCtx, RouteValues, eval_ref, text_coerce, truthy};
use super::path::Path;
use super::policy;
use super::tree::{
    self, Element, EvaluatedPortal, EvaluatedUi, EventBinding, Island, PackedAttributes,
    SanitizedHtml, attribute_len, escaped_len,
};

/// Bounds on how much work one render may do.
///
/// Separate from [`Limits`](super::Limits) because they bound different
/// things: parse limits bound the *document*, these bound the *expansion* of
/// that document against runtime state. A 2 KB document that loops over a
/// 100 000-element state list is small and expensive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderLimits {
    /// Maximum view-tree nesting, counting component expansions. Default 128.
    pub max_depth: usize,
    /// Maximum number of nodes rendered in total. Default 50 000.
    ///
    /// Also the most Markdown nodes one `markdown` node may make, when it is
    /// over 50 000. A lower value does not lower that limit.
    pub max_nodes: usize,
    /// Maximum iterations of a single `each`. Default 5 000.
    pub max_each_items: usize,
    /// Maximum bytes of markup one render may produce, across the body and
    /// every portal. Default 4 MiB.
    ///
    /// The node and iteration counts do not imply this one, which is why it
    /// exists separately: a *single* text node can emit as much as the
    /// document is allowed to be. A 512 KiB document can declare a ~480 KiB
    /// string in state and render that field from a 5 000-iteration `each` —
    /// a few dozen nodes, well inside every other bound, and about 2.4 GiB of
    /// output. Counting nodes does not see that; counting bytes does.
    ///
    /// The same number also bounds the bytes one render may build, copy or
    /// keep outside its markup: values that expressions build or copy, route
    /// metadata, handler payloads, portal targets and rendered ids. A
    /// dispatch uses the default for its own budget.
    pub max_output_bytes: usize,
}

impl Default for RenderLimits {
    fn default() -> Self {
        Self {
            max_depth: 128,
            max_nodes: 50_000,
            max_each_items: 5_000,
            max_output_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Units of fuel for each node that [`RenderLimits::max_nodes`] allows.
///
/// With the default 50 000 nodes, a render has 16 000 000 units. One unit pays
/// for one node, one expression, or 64 bytes that a comparison, a string
/// index or a path lookup reads. Nested loops multiply work, and one
/// comparison of two large values is one node, so the node count alone does
/// not bound the work. A dispatch uses the default.
const FUEL_PER_NODE: u64 = 320;

/// The Markdown nodes that one `markdown` node may always make: the default
/// [`RenderLimits::max_nodes`].
///
/// The parser and the sanitizer each hold a tree of these while the node
/// renders, about 200 bytes for each, and no byte limit bounds that. A higher
/// `max_nodes` raises the limit. A lower one does not reduce it, because it
/// counts view nodes, and an ordinary text can have more Markdown nodes than a
/// small view has nodes.
const MARKDOWN_NODES: usize = 50_000;

/// The fuel that `limits` allow. `u64::MAX` turns metering off.
pub fn fuel_for(limits: &RenderLimits) -> u64 {
    u64::try_from(limits.max_nodes)
        .unwrap_or(u64::MAX)
        .saturating_mul(FUEL_PER_NODE)
}

/// Everything a render reads that is not in the document.
#[derive(Debug, Clone)]
pub struct RenderContext {
    /// The state to render against.
    ///
    /// Seeded from the document's declared initials by
    /// [`Document::initial_state`](super::Document::initial_state); replace or
    /// patch entries to render a document against state the server owns.
    pub state: Map<String, Value>,
    /// Route parameters, query parameters and path.
    pub route: RouteValues,
    /// Prefix applied to every element id the document writes, and to every
    /// attribute that references one (`for`, `aria-labelledby`, …).
    ///
    /// This is what makes it safe to let a generated document use `id` at all.
    /// Without it, a document could name an element `id="login"` and shadow
    /// `document.getElementById("login")` in the host page's own scripts — the
    /// DOM-clobbering problem that makes Autumn's rich-text path ban `id`
    /// outright. Prefixing keeps `<label for>` and `aria-labelledby` working
    /// *within* the fragment while making a collision with the host page
    /// impossible.
    ///
    /// Set it to something unique per fragment if a page embeds more than one
    /// document. Defaults to `"c-"`.
    pub id_prefix: String,
    /// Bounds on the render.
    pub limits: RenderLimits,
}

impl Default for RenderContext {
    fn default() -> Self {
        Self {
            state: Map::new(),
            route: RouteValues::default(),
            id_prefix: "c-".to_string(),
            limits: RenderLimits::default(),
        }
    }
}

/// Content a [`Node::Portal`] asked to be placed elsewhere in the host page.
#[derive(Debug, Clone)]
pub struct RenderedPortal {
    /// The requested destination, verbatim from the document — typically
    /// `"head"` or `"body"`.
    pub target: String,
    /// The rendered content.
    pub content: Html,
}

/// The result of rendering a document.
#[derive(Debug, Clone)]
pub struct RenderedUi {
    /// The main markup. Safe to embed in a page.
    pub body: Html,
    /// Portal content, in the order each portal finished: a portal nested in
    /// another comes before it.
    ///
    /// Deliberately *not* spliced into [`Self::body`]: a portal names a
    /// destination in the host page, and only the host layout knows where that
    /// is. Place them, or drop them.
    pub portals: Vec<RenderedPortal>,
    /// The document's `route.title`, evaluated.
    pub title: Option<String>,
    /// The document's `route.meta`, evaluated.
    pub meta: BTreeMap<String, String>,
}

impl RenderedUi {
    /// The portals asking for `target`, in the order they finished, as in
    /// [`Self::portals`].
    #[must_use]
    pub fn portals_for(&self, target: &str) -> Vec<&RenderedPortal> {
        self.portals
            .iter()
            .filter(|portal| portal.target == target)
            .collect()
    }
}

/// The slot content in scope, and the scope it was written in.
///
/// A linked list rather than a single value: a component invocation nested
/// inside another component's slot content needs the *outer* invocation's
/// children when its own view reaches a `slot`.
///
/// `'d` is the document, which the children borrow. `'s` is the scope.
struct SlotCtx<'d, 's> {
    children: &'d [Node],
    env: Env<'s>,
    outer: Option<&'s Self>,
}

/// The evaluated nodes of one parent: the body, a portal, an element, or an
/// island.
type Nodes = Vec<tree::Node>;

/// An element's props, evaluated: its attributes and its handlers.
struct Props<'a> {
    /// Final attribute values, unescaped, in prop-name order.
    attrs: Vec<(String, String)>,
    handlers: Vec<&'a EventHandler>,
    /// The escaped bytes of `attrs`, which are not spent yet.
    pending: usize,
}

/// Carries the render state that is not per-node.
struct Evaluator<'a> {
    document: &'a super::Document,
    ctx: &'a RenderContext,
    nodes: usize,
    portals: Vec<EvaluatedPortal>,
    /// Bytes the **whole render** may build, copy or keep outside its markup.
    ///
    /// One pool for every expression, every portal target, every id, and the
    /// route metadata. A pool per expression bounds each value and not the
    /// sum. See [`Budget`].
    budget: &'a Budget,
    /// Markup bytes, for the body and every portal together. Evaluation
    /// spends each byte the tree will be written as. See [`Output`].
    output: &'a Output,
    /// Bytes the evaluated view keeps. See [`TreeBytes`].
    tree: &'a TreeBytes,
    /// Markup bytes of the buffer being evaluated: the body, or the portal
    /// being evaluated. Sizes that buffer when the tree is written.
    buffer_len: Cell<usize>,
    /// Each element id this render wrote, prefixed, and the path of its first
    /// use. See [`Self::record_id`].
    ids: BTreeMap<String, String>,
}

/// Render `document` against `ctx`: [`evaluate`], then write the tree.
///
/// # Errors
///
/// As [`evaluate`].
pub fn render(
    document: &super::Document,
    ctx: &RenderContext,
) -> Result<RenderedUi, ConstelaError> {
    render_with_fuel(document, ctx, fuel_for(&ctx.limits))
}

/// [`render`], with `fuel` units of work.
pub fn render_with_fuel(
    document: &super::Document,
    ctx: &RenderContext,
    fuel: u64,
) -> Result<RenderedUi, ConstelaError> {
    evaluate_with_fuel(document, ctx, fuel).map(EvaluatedUi::into_rendered)
}

/// Evaluate `document` against `ctx` into the tree a render writes.
///
/// # Errors
///
/// [`ConstelaError::Render`] when the render exceeds a [`RenderLimits`] bound,
/// when a computed URL turns out to use a scheme [`policy::is_allowed_url`]
/// rejects, or when two elements get the same id.
pub fn evaluate(
    document: &super::Document,
    ctx: &RenderContext,
) -> Result<EvaluatedUi, ConstelaError> {
    evaluate_with_fuel(document, ctx, fuel_for(&ctx.limits))
}

/// [`evaluate`], with `fuel` units of work.
pub fn evaluate_with_fuel(
    document: &super::Document,
    ctx: &RenderContext,
    fuel: u64,
) -> Result<EvaluatedUi, ConstelaError> {
    let tree = TreeBytes::new(ctx.limits.max_nodes, ctx.limits.max_output_bytes);
    evaluate_metered(document, ctx, fuel, &tree)
}

/// [`evaluate_with_fuel`], charging the view to `tree`.
fn evaluate_metered(
    document: &super::Document,
    ctx: &RenderContext,
    fuel: u64,
    tree: &TreeBytes,
) -> Result<EvaluatedUi, ConstelaError> {
    let budget = Budget::new(ctx.limits.max_output_bytes).with_fuel(fuel);
    let output = Output::new(ctx.limits.max_output_bytes);
    let mut evaluator = Evaluator {
        document,
        ctx,
        nodes: 0,
        portals: Vec::new(),
        budget: &budget,
        output: &output,
        tree,
        buffer_len: Cell::new(0),
        ids: BTreeMap::new(),
    };
    let env = Env::default();

    let mut body = Vec::new();
    evaluator.node(
        &document.program().view,
        &env,
        None,
        Path::root("view"),
        ctx.limits.max_depth,
        &mut body,
    )?;
    let body_len = evaluator.buffer_len.get();

    let (title, meta) = evaluator.route_metadata(&env)?;

    Ok(EvaluatedUi {
        body: body.into_boxed_slice(),
        body_len,
        portals: evaluator.portals.into_boxed_slice(),
        title,
        meta,
    })
}

/// Bytes of the first-use path that an id keeps. The duplicate message quotes
/// at most this much.
const ID_PATH_BYTES: usize = 256;

impl<'a> Evaluator<'a> {
    /// Evaluate `expr` without a copy where possible. See [`eval_ref`].
    ///
    /// The result borrows the document, the state and `env`, never `self`,
    /// so the caller can keep it across a `&mut self` call.
    fn eval_ref<'c>(
        &self,
        expr: &'c Expr,
        env: &'c Env<'c>,
        path: Path<'_>,
        depth: usize,
    ) -> Result<Cow<'c, Value>, ConstelaError>
    where
        'a: 'c,
    {
        let ctx: &'a RenderContext = self.ctx;
        let document: &'a super::Document = self.document;
        let eval_ctx = EvalCtx {
            state: &ctx.state,
            env,
            route: &ctx.route,
            styles: &document.program().styles,
            depth,
            budget: self.budget,
        };
        eval_ref(expr, &eval_ctx, path)
    }

    /// The text of `value`, without a copy for a string.
    fn text<'v>(&self, value: &'v Value, path: Path<'_>) -> Result<Cow<'v, str>, ConstelaError> {
        text_coerce(value, self.budget, path)
    }

    /// Evaluate `route.title` and `route.meta`.
    fn route_metadata(
        &self,
        env: &Env<'_>,
    ) -> Result<(Option<String>, BTreeMap<String, String>), ConstelaError> {
        let Some(route) = &self.document.program().route else {
            return Ok((None, BTreeMap::new()));
        };
        let depth = self.ctx.limits.max_depth;
        let title_path = Path::root("route.title");
        let title = match &route.title {
            Some(expr) => {
                let value = self.eval_ref(expr, env, title_path, depth)?;
                let text = self.text(&value, title_path)?;
                // Kept and handed back, so charged like any other value kept.
                Some(self.budget.own_str(text, title_path)?)
            }
            None => None,
        };
        let mut meta = BTreeMap::new();
        for (key, expr) in &route.meta {
            let meta_root = Path::root("route.meta");
            let path = meta_root.name(key);
            let value = self.eval_ref(expr, env, path, depth)?;
            let text = self.text(&value, path)?;
            self.budget.charge(key.len(), path)?;
            meta.insert(key.clone(), self.budget.own_str(text, path)?);
        }
        Ok((title, meta))
    }

    /// Spend `bytes` of markup in the buffer being evaluated, through the
    /// output meter.
    fn spend(&self, bytes: usize, path: Path<'_>) -> Result<(), ConstelaError> {
        self.output.spend(bytes, path)?;
        self.buffer_len
            .set(self.buffer_len.get().saturating_add(bytes));
        Ok(())
    }

    /// Spend the markup `text` is written as, escaped.
    ///
    /// The escaped length is measured, so an oversized value is refused before
    /// anything is copied.
    fn spend_escaped(&self, text: &str, path: Path<'_>) -> Result<(), ConstelaError> {
        self.spend(escaped_len(text), path)
    }

    /// Count one node against [`RenderLimits::max_nodes`], and burn one unit of
    /// fuel for it.
    ///
    /// Bytes are not checked here: [`Output`] sees each byte as it is spent.
    fn count_node(&mut self, path: Path<'_>) -> Result<(), ConstelaError> {
        self.budget.burn(1, path)?;
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > self.ctx.limits.max_nodes {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::RENDER_LIMIT,
                format!(
                    "render produced more than {} nodes",
                    self.ctx.limits.max_nodes
                ),
            )));
        }
        Ok(())
    }

    /// Evaluate one node into `out`.
    fn node(
        &mut self,
        node: &'a Node,
        env: &Env<'_>,
        slot: Option<&SlotCtx<'a, '_>>,
        path: Path<'_>,
        depth: usize,
        out: &mut Nodes,
    ) -> Result<(), ConstelaError> {
        self.count_node(path)?;
        let Some(depth) = depth.checked_sub(1) else {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::RENDER_LIMIT,
                format!(
                    "view nests deeper than the {}-level render limit",
                    self.ctx.limits.max_depth
                ),
            )));
        };

        match node {
            Node::Text { value } => self.text_node(value, env, path, depth, out)?,
            Node::Element {
                tag,
                element_ref,
                props,
                children,
            } => self.element(
                tag,
                element_ref.as_deref(),
                props,
                children,
                env,
                slot,
                path,
                depth,
                out,
            )?,
            Node::If {
                condition,
                then,
                otherwise,
            } => {
                let test = self.eval_ref(condition, env, path.key("condition"), depth)?;
                let (branch, label) = if truthy(&test) {
                    (Some(&**then), "then")
                } else {
                    (otherwise.as_deref(), "else")
                };
                if let Some(branch) = branch {
                    self.node(branch, env, slot, path.name(label), depth, out)?;
                }
            }
            Node::Each {
                items,
                binding,
                index,
                body,
                ..
            } => self.each(
                items,
                binding,
                index.as_deref(),
                body,
                env,
                slot,
                path,
                depth,
                out,
            )?,
            Node::Component {
                name,
                props,
                children,
            } => self.component(name, props, children, env, slot, path, depth, out)?,
            Node::Slot { .. } => self.fill_slot(slot, path, depth, out)?,
            Node::Code { language, content } => {
                self.code(language, content, env, path, depth, out)?;
            }
            Node::Markdown { content } => self.markdown(content, env, path, depth, out)?,
            Node::Portal { target, children } => {
                self.portal(target, children, env, slot, path, depth)?;
            }
            Node::Island {
                id,
                strategy,
                content,
            } => self.island(id, *strategy, content, env, slot, path, depth, out)?,
            // Server-side there is nothing pending and nothing has thrown, so
            // both boundaries render their content. The fallbacks are still
            // validated, and are the client runtime's to use.
            Node::Suspense { content, .. } | Node::ErrorBoundary { content, .. } => {
                self.node(content, env, slot, path.key("content"), depth, out)?;
            }
        }
        Ok(())
    }

    /// Evaluate a text node. An empty text writes nothing, so it keeps no
    /// node.
    fn text_node(
        &self,
        value: &Expr,
        env: &Env<'_>,
        path: Path<'_>,
        depth: usize,
        out: &mut Nodes,
    ) -> Result<(), ConstelaError> {
        let value = self.eval_ref(value, env, path.key("value"), depth)?;
        let text = self.text(&value, path)?;
        self.spend_escaped(&text, path)?;
        if !text.is_empty() {
            self.tree
                .charge(NODE_BYTES.saturating_add(text.len()), path)?;
            out.push(tree::Node::Text(text.into_owned().into_boxed_str()));
        }
        Ok(())
    }

    /// Evaluate a Markdown node through the sanitizer.
    fn markdown(
        &self,
        content: &Expr,
        env: &Env<'_>,
        path: Path<'_>,
        depth: usize,
        out: &mut Nodes,
    ) -> Result<(), ConstelaError> {
        let content = self.eval_ref(content, env, path.key("content"), depth)?;
        let source = self.text(&content, path)?;
        // Checked on the source before rendering: the sanitizer would
        // otherwise build the whole HTML string first.
        self.output.check(source.len(), path)?;
        self.budget.burn_scan(source.len(), path)?;
        let max_nodes = self.ctx.limits.max_nodes.max(MARKDOWN_NODES);
        let rendered = render_markdown(&source, self.output.remaining(), max_nodes, path)?;
        self.spend(rendered.len(), path)?;
        if !rendered.is_empty() {
            self.tree
                .charge(NODE_BYTES.saturating_add(rendered.len()), path)?;
            out.push(tree::Node::Markup(SanitizedHtml(rendered.into_boxed_str())));
        }
        Ok(())
    }

    /// Evaluate an island: its content, inside a wrapper carrying the
    /// hydration strategy the document asked for.
    ///
    /// The wrapper is all the server does. Hydrating it — deciding what
    /// `strategy="visible"` should actually cost — is the host app's business,
    /// because Autumn ships no Constela client runtime to make that decision
    /// for it.
    #[expect(
        clippy::too_many_arguments,
        reason = "the island's own parts plus the render state threaded \
                  through every node; see `element`"
    )]
    fn island(
        &mut self,
        id: &str,
        strategy: super::ast::IslandStrategy,
        content: &'a Node,
        env: &Env<'_>,
        slot: Option<&SlotCtx<'a, '_>>,
        path: Path<'_>,
        depth: usize,
        out: &mut Nodes,
    ) -> Result<(), ConstelaError> {
        self.spend(tree::ISLAND_OPEN.len(), path)?;
        self.spend_escaped(id, path)?;
        self.spend(tree::ISLAND_STRATEGY.len(), path)?;
        self.spend(strategy.as_str().len(), path)?;
        self.spend(tree::ISLAND_OPEN_END.len(), path)?;
        self.tree
            .charge(ISLAND_STRUCT.saturating_add(id.len()), path)?;
        let mut children = Vec::new();
        self.node(
            content,
            env,
            slot,
            path.key("content"),
            depth,
            &mut children,
        )?;
        self.spend(tree::ISLAND_CLOSE.len(), path)?;
        out.push(tree::Node::Island(Box::new(Island {
            id: id.into(),
            strategy,
            children: children.into_boxed_slice(),
        })));
        Ok(())
    }

    /// Evaluate the slot content in scope.
    ///
    /// The children are evaluated in the *caller's* environment, and with the
    /// caller's own slot context, because that is where they were written: a
    /// `var` inside slot content reads the loop the invocation sat in, not any
    /// loop inside the component it was passed to.
    fn fill_slot(
        &mut self,
        slot: Option<&SlotCtx<'a, '_>>,
        path: Path<'_>,
        depth: usize,
        out: &mut Nodes,
    ) -> Result<(), ConstelaError> {
        // Validation rejects a `slot` outside a component definition, so a
        // `None` here means a component's view was rendered as the document
        // root, with no invocation to take children from.
        let Some(slot) = slot else {
            return Ok(());
        };
        for (i, child) in slot.children.iter().enumerate() {
            self.node(
                child,
                &slot.env,
                slot.outer,
                path.key("slot").index(i),
                depth,
                out,
            )?;
        }
        Ok(())
    }

    /// Evaluate a portal's children into their own list and record them.
    ///
    /// Deliberately not added to the parent's nodes: a portal names a
    /// destination in the host page, which only the host layout knows how to
    /// reach. See [`RenderedUi::portals`].
    ///
    /// The target and the record are kept, so they charge the budget. An
    /// `each` of empty portals writes no markup, but each one keeps its
    /// target.
    fn portal(
        &mut self,
        target: &str,
        children: &'a [Node],
        env: &Env<'_>,
        slot: Option<&SlotCtx<'a, '_>>,
        path: Path<'_>,
        depth: usize,
    ) -> Result<(), ConstelaError> {
        self.budget.charge(
            target.len().saturating_add(size_of::<RenderedPortal>()),
            path.key("target"),
        )?;
        self.tree.charge(
            size_of::<EvaluatedPortal>().saturating_add(target.len()),
            path.key("target"),
        )?;
        // Its own buffer, but the same output meter as the body.
        let outer_len = self.buffer_len.replace(0);
        let mut inner = Vec::new();
        for (i, child) in children.iter().enumerate() {
            self.node(
                child,
                env,
                slot,
                path.key("children").index(i),
                depth,
                &mut inner,
            )?;
        }
        let html_len = self.buffer_len.replace(outer_len);
        self.portals.push(EvaluatedPortal {
            target: target.into(),
            children: inner.into_boxed_slice(),
            html_len,
        });
        Ok(())
    }

    /// Evaluate an `each`: evaluate the list, then the body once per element
    /// with the loop bindings added to the environment.
    ///
    /// A borrowed list binds borrowed items, and a built list gives its items
    /// up, so no pass copies an item.
    #[expect(
        clippy::too_many_arguments,
        reason = "the loop's own parts plus the render state threaded through \
                  every node; see `element`"
    )]
    fn each(
        &mut self,
        items: &'a Expr,
        binding: &'a str,
        index: Option<&'a str>,
        body: &'a Node,
        env: &Env<'_>,
        slot: Option<&SlotCtx<'a, '_>>,
        path: Path<'_>,
        depth: usize,
        out: &mut Nodes,
    ) -> Result<(), ConstelaError> {
        let items = self.eval_ref(items, env, path.key("items"), depth)?;
        let passes: Box<dyn Iterator<Item = Bound<'_>> + '_> = match items {
            Cow::Borrowed(Value::Array(list)) => {
                self.check_iterations(list.len(), path)?;
                Box::new(list.iter().map(Bound::Borrowed))
            }
            Cow::Owned(Value::Array(list)) => {
                self.check_iterations(list.len(), path)?;
                Box::new(list.into_iter().map(|item| Bound::Shared(Rc::new(item))))
            }
            // A non-list renders nothing, so a bad value degrades the page
            // rather than failing it.
            _ => return Ok(()),
        };
        for (i, item) in passes.enumerate() {
            let mut inner = env.with_var(binding, item);
            if let Some(index_name) = index {
                inner = inner.with_var(index_name, Bound::Shared(Rc::new(Value::from(i))));
            }
            self.node(body, &inner, slot, path.key("body").index(i), depth, out)?;
        }
        Ok(())
    }

    /// Fail if an `each` would run more than [`RenderLimits::max_each_items`]
    /// passes.
    fn check_iterations(&self, len: usize, path: Path<'_>) -> Result<(), ConstelaError> {
        if len > self.ctx.limits.max_each_items {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::RENDER_LIMIT,
                format!(
                    "`each` would iterate {len} times, over the {} limit",
                    self.ctx.limits.max_each_items
                ),
            )));
        }
        Ok(())
    }

    /// Evaluate a component invocation.
    ///
    /// The component's view is evaluated in a *fresh* environment holding only
    /// its evaluated params — a component cannot see the caller's loop
    /// bindings — while its children are remembered as slot content together
    /// with the caller's environment, which is the scope they were written in.
    #[expect(
        clippy::too_many_arguments,
        reason = "the invocation's own parts plus the render state threaded \
                  through every node; see `element`"
    )]
    fn component(
        &mut self,
        name: &str,
        props: &'a BTreeMap<String, Expr>,
        children: &'a [Node],
        env: &Env<'_>,
        slot: Option<&SlotCtx<'a, '_>>,
        path: Path<'_>,
        depth: usize,
        out: &mut Nodes,
    ) -> Result<(), ConstelaError> {
        // Validation proved this resolves; looked up rather than indexed so a
        // broken invariant is an error, not a panic.
        let document: &'a super::Document = self.document;
        let Some(component) = document.program().components.get(name) else {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.key("name").to_string(),
                codes::UNKNOWN_REF,
                format!("no component named {name:?} is declared"),
            )));
        };
        let mut params = BTreeMap::new();
        for (key, expr) in props {
            let value = self.eval_ref(expr, env, path.key("props").name(key), depth)?;
            params.insert(key.as_str(), Bound::from(value));
        }
        let inner = Env {
            params: Rc::new(params),
            vars: Vec::new(),
        };
        let nested = SlotCtx {
            children,
            env: env.clone(),
            outer: slot,
        };
        self.node(
            &component.view,
            &inner,
            Some(&nested),
            path.component(name),
            depth,
            out,
        )
    }

    /// Evaluate an element: its tag, its props, and its children.
    #[expect(
        clippy::too_many_arguments,
        reason = "the element's own parts plus the render state threaded \
                  through every node; bundling them would only move the \
                  arguments into a struct built at one call site"
    )]
    fn element(
        &mut self,
        tag: &str,
        element_ref: Option<&str>,
        props: &'a BTreeMap<String, Prop>,
        children: &'a [Node],
        env: &Env<'_>,
        slot: Option<&SlotCtx<'a, '_>>,
        path: Path<'_>,
        depth: usize,
        out: &mut Nodes,
    ) -> Result<(), ConstelaError> {
        let lower = tag.to_ascii_lowercase();
        // Validation already checked the allowlist. Re-checking means a path
        // that skips validation still cannot emit a `<script>`. The tree keeps
        // the allowlist's own entry.
        let Some(tag) = policy::ALLOWED_TAGS
            .iter()
            .find(|allowed| **allowed == lower)
        else {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::TAG_NOT_ALLOWED,
                format!("tag {lower:?} is not on the allowlist"),
            )));
        };

        let Props {
            mut attrs,
            handlers,
            mut pending,
        } = self.attributes(props, env, path, depth)?;

        let mut events = Vec::new();
        for handler in handlers {
            if let Some(binding) = self.binding(handler, env, path, depth, &mut pending)? {
                events.push(binding);
            }
        }
        let rel_added = harden_blank_target(&mut attrs);

        let attributes = PackedAttributes::pack(&attrs);
        drop(attrs);
        let mut element = Element {
            tag,
            attributes,
            rel_added,
            reference: element_ref.map(Box::from),
            events: events.into_boxed_slice(),
            children: Box::new([]),
        };

        // What the attributes could take, written as ` name="value"`; checked
        // before any of the opening tag is spent.
        let tag_len = tag.len();
        let mut attr_bytes = 0usize;
        let mut open_bytes = tag_len.saturating_add(2); // `<tag>`
        element.visit_attributes(|prefix, name, value| {
            attr_bytes = attr_bytes
                .saturating_add(prefix.len())
                .saturating_add(name.len())
                .saturating_add(escaped_len(value))
                .saturating_add(4);
            open_bytes = open_bytes.saturating_add(attribute_len(prefix, name, value));
        });
        self.output
            .check(attr_bytes.saturating_add(tag_len).saturating_add(2), path)?;
        self.spend(open_bytes, path)?;

        // After the node is counted and its opening tag spent; see
        // `TreeBytes` for why this charge cannot fail.
        self.tree.charge(element_bytes(&element), path)?;

        if element.is_void() {
            out.push(tree::Node::Element(Box::new(element)));
            return Ok(());
        }

        let mut inner = Vec::new();
        for (i, child) in children.iter().enumerate() {
            self.node(
                child,
                env,
                slot,
                path.key("children").index(i),
                depth,
                &mut inner,
            )?;
        }
        self.spend(tag_len.saturating_add(3), path)?; // `</tag>`
        element.children = inner.into_boxed_slice();
        out.push(tree::Node::Element(Box::new(element)));
        Ok(())
    }

    /// Evaluate an element's value props into their final attributes, in
    /// prop-name order, and collect its handlers.
    fn attributes(
        &mut self,
        props: &'a BTreeMap<String, Prop>,
        env: &Env<'_>,
        path: Path<'_>,
        depth: usize,
    ) -> Result<Props<'a>, ConstelaError> {
        let mut attrs: Vec<(String, String)> = Vec::new();
        let mut handlers: Vec<&'a EventHandler> = Vec::new();
        // Escaped attribute bytes not yet spent. Each value is checked with
        // these added, so many large attributes cannot pile up in `attrs`
        // before the element is spent.
        let mut pending = 0usize;

        for (raw_name, prop) in props {
            match prop {
                Prop::Handler(handler) => handlers.push(handler),
                Prop::Value(expr) => {
                    let name = policy::canonical_attr(raw_name);
                    // Reserved first: a `data-constela-*` name passes the
                    // `data-` family rule below, and letting one through would
                    // put a forged event binding next to the renderer's own.
                    if policy::is_reserved_attr(&name) || !policy::is_allowed_attr(&name) {
                        return Err(ConstelaError::Render(Diagnostic::new(
                            path.key("props").name(raw_name).to_string(),
                            codes::ATTR_NOT_ALLOWED,
                            format!("attribute {name:?} is not on the allowlist"),
                        )));
                    }
                    let props = path.key("props");
                    let attr_path = props.name(raw_name);
                    let value = self.eval_ref(expr, env, attr_path, depth)?;
                    if name == "id" && !self.record_id(&value, attr_path)? {
                        continue;
                    }
                    if let Some(value) = self.attribute_value(&name, &value, pending, attr_path)? {
                        pending = pending.saturating_add(escaped_len(&value));
                        attrs.push((name, value));
                    }
                }
            }
        }

        Ok(Props {
            attrs,
            handlers,
            pending,
        })
    }

    /// Check an element id, and record it for the whole render. Returns
    /// whether to write the attribute.
    ///
    /// `false`, `null`, `true` and `""` name no element, so the attribute is
    /// omitted. An id with whitespace is an error: an id is one token. A
    /// second element with the same id is an error: HTML ids are unique, and a
    /// `<label for>` finds only the first. Ids are not renamed per call; see
    /// ADR 0025.
    ///
    /// The map is kept for the whole render, so each entry charges the
    /// budget.
    fn record_id(&mut self, value: &Value, path: Path<'_>) -> Result<bool, ConstelaError> {
        let id = match value {
            Value::Bool(_) | Value::Null => return Ok(false),
            other => self.text(other, path)?,
        };
        if id.is_empty() {
            return Ok(false);
        }
        if id.chars().any(char::is_whitespace) {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::EVAL,
                format!("id {:?} has whitespace; an id is one token", excerpt(&id)),
            )));
        }
        let prefix = &self.ctx.id_prefix;
        let first_use = path.render_clipped(ID_PATH_BYTES);
        self.budget.charge(
            prefix
                .len()
                .saturating_add(id.len())
                .saturating_add(first_use.len())
                .saturating_add(size_of::<String>().saturating_mul(2)),
            path,
        )?;
        let rendered = format!("{prefix}{id}");
        if let Some(first) = self.ids.get(&rendered) {
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::DUPLICATE,
                format!(
                    "id {:?} (rendered {:?}) is already used at {}; give each use its own id: pass a different param value to each use, or build it from the loop index",
                    excerpt(&id),
                    excerpt(&rendered),
                    excerpt(first)
                ),
            )));
        }
        self.ids.insert(rendered, first_use);
        Ok(true)
    }

    /// Turn an evaluated prop into its final, unescaped attribute value, or
    /// `None` to omit the attribute entirely.
    ///
    /// Follows the upstream client renderer: `true` is a bare boolean
    /// attribute, `false`/`null` removes it, and `data-*` always renders even
    /// when nullish.
    ///
    /// `pending` is the escaped bytes of this element's earlier attributes,
    /// which are not spent yet.
    fn attribute_value(
        &self,
        name: &str,
        value: &Value,
        pending: usize,
        path: Path<'_>,
    ) -> Result<Option<String>, ConstelaError> {
        let is_data = name.starts_with("data-");
        let text = match value {
            Value::Bool(true) => return Ok(Some(String::new())),
            Value::Bool(false) | Value::Null if !is_data => return Ok(None),
            other => self.text(other, path)?,
        };

        if policy::is_url_attr(name) && !policy::is_allowed_url(&text) {
            // The last line of defence for a URL assembled at runtime, which
            // validation could only see as an expression.
            return Err(ConstelaError::Render(Diagnostic::new(
                path.to_string(),
                codes::URL_SCHEME,
                format!(
                    "computed URL {:?} uses a scheme that is not allowed",
                    excerpt(&text)
                ),
            )));
        }

        // The raw value, before the id prefix allocates a copy of it.
        self.output
            .check(pending.saturating_add(text.len()), path)?;

        let text = if policy::is_id_ref_attr(name) {
            let prefix = &self.ctx.id_prefix;
            // Measured first: a value of many short ids grows by one prefix
            // per id.
            self.output
                .check(pending.saturating_add(prefixed_len(prefix, &text)), path)?;
            Cow::Owned(prefix_id_refs(prefix, &text))
        } else if policy::is_url_attr(name) {
            prefix_fragment_link(&self.ctx.id_prefix, text)
        } else {
            text
        };

        // Measured as the serializer will escape it.
        self.output
            .check(pending.saturating_add(escaped_len(&text)), path)?;
        Ok(Some(text.into_owned()))
    }

    /// Evaluate one event binding, or `None` when its event name reduces to
    /// nothing.
    fn binding(
        &self,
        handler: &'a EventHandler,
        env: &Env<'_>,
        path: Path<'_>,
        depth: usize,
        pending: &mut usize,
    ) -> Result<Option<EventBinding>, ConstelaError> {
        let event = policy::canonical_event(&handler.event);
        if event.is_empty() {
            return Ok(None);
        }
        let payload = if let Some(spec) = &handler.payload {
            let payload_path = path.key("payload");
            // Serialized from borrowed values, so no value is copied. The text
            // is kept, so it charges the budget for each chunk as it is
            // written.
            let writer = ChargingWriter::new(self.budget, payload_path);
            let serialized = match spec {
                PayloadSpec::Single(expr) => {
                    let value = self.eval_ref(expr, env, payload_path, depth)?;
                    writer.serialize(&value)?
                }
                PayloadSpec::Map(props) => {
                    let mut map = BTreeMap::new();
                    for (key, expr) in props {
                        let entry_path = payload_path.name(key);
                        map.insert(key.as_str(), self.eval_ref(expr, env, entry_path, depth)?);
                    }
                    writer.serialize(&map)?
                }
            };
            let escaped_bytes = escaped_len(&serialized);
            self.output
                .check(pending.saturating_add(escaped_bytes), payload_path)?;
            *pending = pending.saturating_add(escaped_bytes);
            Some(serialized.into_boxed_str())
        } else {
            None
        };
        Ok(Some(EventBinding {
            event: event.into_boxed_str(),
            action: handler.action.as_str().into(),
            payload,
            debounce: handler.debounce,
            throttle: handler.throttle,
        }))
    }

    /// Evaluate a code block: `<pre><code>`, with the language hint reduced to
    /// something safe to put in a class name.
    ///
    /// The content comes from state and is the unbounded part, so its escaped
    /// length is spent before it is kept.
    fn code(
        &self,
        language: &Expr,
        content: &Expr,
        env: &Env<'_>,
        path: Path<'_>,
        depth: usize,
        out: &mut Nodes,
    ) -> Result<(), ConstelaError> {
        let language = self.eval_ref(language, env, path.key("language"), depth)?;
        let content = self.eval_ref(content, env, path.key("content"), depth)?;
        self.spend("<pre><code".len(), path)?;
        let language = self.text(&language, path)?;
        self.budget.burn_scan(language.len(), path)?;
        let language = sanitize_language(&language);
        let attributes = if language.is_empty() {
            PackedAttributes::default()
        } else {
            self.spend(" class=\"language-".len(), path)?;
            self.spend_escaped(&language, path)?;
            self.spend("\"".len(), path)?;
            PackedAttributes::pack(&[("class", format!("language-{language}"))])
        };
        self.spend(">".len(), path)?;
        let content = self.text(&content, path)?;
        self.spend_escaped(&content, path)?;
        self.spend("</code></pre>".len(), path)?;

        // Two elements, each in its parent's list, the class, and the text
        // with its slot when there is any: at most `CODE_STRUCT` of
        // structure.
        let text_bytes = if content.is_empty() {
            0
        } else {
            NODE_BYTES.saturating_add(content.len())
        };
        self.tree.charge(
            ELEMENT_STRUCT
                .saturating_mul(2)
                .saturating_add(attributes.heap_bytes())
                .saturating_add(text_bytes),
            path,
        )?;
        let text: Box<[tree::Node]> = if content.is_empty() {
            Box::new([])
        } else {
            Box::new([tree::Node::Text(content.into_owned().into_boxed_str())])
        };
        let code = Element {
            tag: &"code",
            attributes,
            rel_added: false,
            reference: None,
            events: Box::new([]),
            children: text,
        };
        out.push(tree::Node::Element(Box::new(Element {
            tag: &"pre",
            attributes: PackedAttributes::default(),
            rel_added: false,
            reference: None,
            events: Box::new([]),
            children: Box::new([tree::Node::Element(Box::new(code))]),
        })));
        Ok(())
    }
}

/// The bytes the tree keeps for an element before its children: its slot,
/// the element, its packed attributes, its event bindings with their
/// strings and payloads, and its `ref`.
fn element_bytes(element: &Element) -> usize {
    let events = element
        .events
        .iter()
        .map(|binding| {
            BINDING_STRUCT
                .saturating_add(binding.event.len())
                .saturating_add(binding.action.len())
                .saturating_add(binding.payload.as_deref().map_or(0, str::len))
        })
        .fold(0usize, usize::saturating_add);
    ELEMENT_STRUCT
        .saturating_add(element.attributes.heap_bytes())
        .saturating_add(events)
        .saturating_add(element.reference.as_deref().map_or(0, str::len))
}

/// Render a Markdown node through the sanitizing user-content path — the same
/// allowlist Autumn's user-submitted rich text goes through.
///
/// `max_html` bounds the intermediate HTML. A small source cannot build a
/// large string before the output meter sees it. `max_nodes` bounds the trees
/// that the parser and the sanitizer build.
#[cfg(feature = "markdown")]
fn render_markdown(
    source: &str,
    max_html: usize,
    max_nodes: usize,
    path: Path<'_>,
) -> Result<String, ConstelaError> {
    autumn_rich_text::render_user_content_html_metered(source, max_html, max_nodes).map_err(|err| {
        ConstelaError::Render(Diagnostic::new(
            path.to_string(),
            codes::RENDER_LIMIT,
            err.to_string(),
        ))
    })
}

/// Without the `markdown` feature this is unreachable: validation rejects a
/// `markdown` node with [`codes::FEATURE_REQUIRED`] before a document
/// containing one can become a [`Document`](super::Document).
#[cfg(not(feature = "markdown"))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the same signature as the `markdown` build, which can fail"
)]
const fn render_markdown(
    source: &str,
    max_html: usize,
    max_nodes: usize,
    path: Path<'_>,
) -> Result<String, ConstelaError> {
    let _ = (source, max_html, max_nodes, path);
    Ok(String::new())
}

/// Reduce a language hint to something safe to put in a `language-*` class.
fn sanitize_language(language: &str) -> String {
    language
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '+' || *c == '#')
        .take(32)
        .collect()
}

/// Prefix the target of a same-document fragment link, so `href="#section"`
/// still reaches the element the document called `id="section"`.
///
/// Without this the two halves disagree: the id is rewritten to `c-section`
/// and the link is not, so in-fragment navigation silently stops working —
/// and, worse, `#section` then resolves against whatever the *host* page
/// happens to call `section`. Prefixing both keeps the pair consistent and
/// keeps the fragment inside the document, which is the same property
/// [`RenderContext::id_prefix`] exists to give.
///
/// Only a *pure* fragment is rewritten. `href="/other#section"` points into a
/// different document whose ids this render did not write, and `href="#"` has
/// no target to prefix.
fn prefix_fragment_link<'t>(prefix: &str, value: Cow<'t, str>) -> Cow<'t, str> {
    match value.strip_prefix('#') {
        Some(fragment) if !fragment.is_empty() => Cow::Owned(format!("#{prefix}{fragment}")),
        _ => value,
    }
}

/// The length of `prefix_id_refs(prefix, value)`, measured without building
/// it.
fn prefixed_len(prefix: &str, value: &str) -> usize {
    value
        .split_whitespace()
        .map(|id| prefix.len().saturating_add(id.len()).saturating_add(1))
        .fold(0usize, usize::saturating_add)
        .saturating_sub(1)
}

/// Prefix each whitespace-separated id in `value`, into one buffer.
fn prefix_id_refs(prefix: &str, value: &str) -> String {
    let mut out = String::with_capacity(prefixed_len(prefix, value));
    for id in value.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(prefix);
        out.push_str(id);
    }
    out
}

/// Give every `target="_blank"` link `rel="noopener noreferrer"`. Returns
/// whether a `rel` was appended, rather than an existing one extended.
///
/// Without `noopener` the opened page gets a live `window.opener` handle back
/// to the host page and can navigate it — reverse tabnabbing. A generated
/// document is exactly the place this gets forgotten, so it is added here
/// rather than left to the document to remember.
fn harden_blank_target(attrs: &mut Vec<(String, String)>) -> bool {
    let opens_new_tab = attrs
        .iter()
        .any(|(name, value)| name == "target" && value == "_blank");
    if !opens_new_tab {
        return false;
    }
    if let Some((_, value)) = attrs.iter_mut().find(|(name, _)| name == "rel") {
        let mut tokens: Vec<&str> = value.split_whitespace().collect();
        for required in ["noopener", "noreferrer"] {
            if !tokens.contains(&required) {
                tokens.push(required);
            }
        }
        *value = tokens.join(" ");
        return false;
    }
    attrs.push(("rel".to_string(), "noopener noreferrer".to_string()));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_fuel(source: &str, rows: usize, fuel: u64) -> Result<RenderedUi, ConstelaError> {
        let document =
            crate::Document::parse(source, &crate::Limits::default()).expect("valid document");
        let mut state = document.initial_state();
        for name in ["outer", "inner", "rows"] {
            if state.contains_key(name) {
                state.insert(name.into(), Value::Array(vec![Value::Null; rows]));
            }
        }
        let ctx = RenderContext {
            state,
            ..RenderContext::default()
        };
        render_with_fuel(&document, &ctx, fuel)
    }

    const NESTED_EACH: &str = r#"{"version":"1.0",
      "state":{"outer":{"type":"list","initial":[]},"inner":{"type":"list","initial":[]}},
      "view":{"kind":"each","items":{"expr":"state","name":"outer"},"as":"a",
        "body":{"kind":"each","items":{"expr":"state","name":"inner"},"as":"b",
          "body":{"kind":"text","value":{"expr":"concat","items":[
            {"expr":"lit","value":""},{"expr":"lit","value":""}]}}}}}"#;

    #[test]
    fn default_fuel_is_320_units_for_each_node() {
        assert_eq!(fuel_for(&RenderLimits::default()), 16_000_000);
        let unbounded = RenderLimits {
            max_nodes: usize::MAX,
            ..RenderLimits::default()
        };
        assert_eq!(fuel_for(&unbounded), u64::MAX);
    }

    #[test]
    fn fuel_stops_nested_loops_under_the_node_limit() {
        let err = render_fuel(NESTED_EACH, 100, 1_000).expect_err("10 000 passes");
        assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
        assert!(err.diagnostics()[0].message.contains("fuel"));
    }

    #[test]
    fn a_render_passes_at_exactly_the_fuel_it_needs() {
        assert!(render_fuel(NESTED_EACH, 3, 0).is_err());
        let needed = (1..10_000)
            .find(|fuel| render_fuel(NESTED_EACH, 3, *fuel).is_ok())
            .expect("a small render");
        assert!(render_fuel(NESTED_EACH, 3, needed.saturating_sub(1)).is_err());
        assert!(render_fuel(NESTED_EACH, 3, needed).is_ok());
    }

    #[test]
    fn markdown_and_code_text_burn_fuel_for_their_size() {
        let mut kinds = vec![
            r#"{"kind":"code","language":{"expr":"state","name":"s"},"content":{"expr":"lit","value":""}}"#,
        ];
        if cfg!(feature = "markdown") {
            kinds.push(r#"{"kind":"markdown","content":{"expr":"state","name":"s"}}"#);
        }
        for kind in kinds {
            let source = format!(
                r#"{{"version":"1.0",
                  "state":{{"s":{{"type":"string","initial":"{}"}}}},
                  "view":{kind}}}"#,
                "!".repeat(64 * 1024)
            );
            let err = render_fuel(&source, 0, 100).expect_err("1 024 units of scan");
            assert!(err.diagnostics()[0].message.contains("fuel"), "{kind}");
        }
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn a_markdown_node_has_a_node_limit_that_max_nodes_only_raises() {
        let source = format!(
            r#"{{"version":"1.0","view":{{"kind":"markdown","content":{{"expr":"lit","value":"{}"}}}}}}"#,
            "*a* ".repeat(20_000)
        );
        let small = r#"{"version":"1.0","view":{"kind":"markdown",
          "content":{"expr":"lit","value":"- *a*\n- *b*\n"}}}"#;
        let render = |source: &str, max_nodes| {
            let document =
                crate::Document::parse(source, &crate::Limits::default()).expect("valid");
            let mut ctx = RenderContext::default();
            ctx.limits.max_nodes = max_nodes;
            document.render(&ctx)
        };
        let err = render(&source, 50_000).expect_err("about 80 000 nodes");
        assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
        assert_eq!(err.diagnostics()[0].path, "view");
        assert!(err.diagnostics()[0].message.contains("50000 nodes"));
        assert!(render(&source, 100_000).is_ok());
        assert!(render(small, 1).is_ok());
    }

    #[test]
    fn language_hints_are_reduced_to_class_safe_text() {
        assert_eq!(sanitize_language("rust"), "rust");
        assert_eq!(sanitize_language("c++"), "c++");
        assert_eq!(sanitize_language("a\" onload=\"x"), "aonloadx");
    }

    #[test]
    fn id_refs_are_prefixed_token_by_token() {
        assert_eq!(prefix_id_refs("c-", "a"), "c-a");
        assert_eq!(prefix_id_refs("c-", "a  b"), "c-a c-b");
        assert_eq!(prefix_id_refs("c-", ""), "");
        for value in ["", "a", "a  b", " a b c "] {
            assert_eq!(
                prefixed_len("c-", value),
                prefix_id_refs("c-", value).len(),
                "{value:?}"
            );
        }
    }

    #[test]
    fn same_document_fragment_links_are_prefixed_like_the_ids_they_target() {
        let link = |value: &'static str| prefix_fragment_link("c-", Cow::Borrowed(value));
        assert_eq!(link("#section"), "#c-section");
        // A bare `#` has no target, and a cross-document fragment points at a
        // document whose ids this render did not write.
        assert_eq!(link("#"), "#");
        assert_eq!(link("/other#section"), "/other#section");
        assert_eq!(link("https://x/y#z"), "https://x/y#z");
        assert_eq!(link(""), "");
    }

    fn rel_of(attrs: &[(String, String)]) -> Option<&str> {
        attrs
            .iter()
            .find(|(name, _)| name == "rel")
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn blank_targets_get_noopener() {
        let mut attrs = vec![("target".into(), "_blank".into())];
        assert!(harden_blank_target(&mut attrs), "appended");
        assert_eq!(rel_of(&attrs), Some("noopener noreferrer"));
    }

    #[test]
    fn existing_rel_is_extended_not_replaced() {
        let mut attrs = vec![
            ("target".into(), "_blank".into()),
            ("rel".into(), "nofollow noopener".into()),
        ];
        assert!(!harden_blank_target(&mut attrs), "extended in place");
        assert_eq!(rel_of(&attrs), Some("nofollow noopener noreferrer"));
    }

    #[test]
    fn same_tab_links_are_left_alone() {
        let mut attrs = vec![("target".into(), "_self".into())];
        assert!(!harden_blank_target(&mut attrs));
        assert!(attrs.iter().all(|(n, _)| n != "rel"));
    }

    // ---------------------------------------------------------------------
    // The evaluated tree
    // ---------------------------------------------------------------------

    fn document(source: &str) -> crate::Document {
        crate::Document::parse(source, &crate::Limits::default()).expect("valid document")
    }

    fn ctx_for(document: &crate::Document) -> RenderContext {
        RenderContext {
            state: document.initial_state(),
            ..RenderContext::default()
        }
    }

    fn evaluate_doc(source: &str) -> EvaluatedUi {
        let document = document(source);
        evaluate(&document, &ctx_for(&document)).expect("evaluates")
    }

    fn only_element(nodes: &[tree::Node]) -> &Element {
        match nodes {
            [tree::Node::Element(element)] => element,
            other => panic!("expected one element, got {other:?}"),
        }
    }

    /// Writing the tree gives the bytes the output meter counted, buffer by
    /// buffer, so each buffer is sized exactly.
    fn assert_lengths_match(ui: &EvaluatedUi) {
        let rendered = ui.to_rendered();
        assert_eq!(
            rendered.body.clone().into_string().len(),
            ui.body_len,
            "body"
        );
        for (portal, written) in ui.portals.iter().zip(&rendered.portals) {
            assert_eq!(
                written.content.clone().into_string().len(),
                portal.html_len,
                "portal"
            );
        }
    }

    #[test]
    fn an_element_keeps_its_final_attribute_values_unescaped() {
        let ui = evaluate_doc(
            r##"{"version":"1.0","view":{"kind":"element","tag":"A","props":{
                "className":{"expr":"lit","value":"x \"y\" <z>"},
                "href":{"expr":"lit","value":"#top"},
                "id":{"expr":"lit","value":"top"},
                "aria-labelledby":{"expr":"lit","value":"a  b"},
                "hidden":{"expr":"lit","value":true},
                "title":{"expr":"lit","value":false},
                "data-n":{"expr":"lit","value":null},
                "target":{"expr":"lit","value":"_blank"}},
              "children":[{"kind":"text","value":{"expr":"lit","value":"é & <b>"}}]}}"##,
        );
        let element = only_element(ui.body());
        assert_eq!(element.tag(), "a");
        let attributes: Vec<(&str, &str)> = element
            .attributes()
            .map(|attribute| (attribute.name(), attribute.value()))
            .collect();
        assert_eq!(
            attributes,
            [
                ("aria-labelledby", "c-a c-b"),
                ("class", "x \"y\" <z>"),
                ("data-n", ""),
                ("hidden", ""),
                ("href", "#c-top"),
                ("id", "c-top"),
                ("target", "_blank"),
                ("rel", "noopener noreferrer"),
            ]
        );
        assert_eq!(element.attribute("rel"), Some("noopener noreferrer"));
        assert_eq!(element.attribute("title"), None, "false removes it");
        assert_eq!(
            element.children(),
            [tree::Node::Text("é & <b>".into())].as_slice()
        );
        assert_eq!(
            ui.to_rendered().body.into_string(),
            concat!(
                r#"<a aria-labelledby="c-a c-b" class="x &quot;y&quot; &lt;z&gt;" data-n hidden"#,
                r##" href="#c-top" id="c-top" target="_blank" rel="noopener noreferrer">"##,
                "é &amp; &lt;b&gt;</a>"
            )
        );
        assert_lengths_match(&ui);
    }

    #[test]
    fn event_bindings_stay_structured_and_are_written_as_data_attributes() {
        let ui = evaluate_doc(
            r#"{"version":"1.0",
                "state":{"n":{"type":"number","initial":7}},
                "actions":[{"name":"save","steps":[]},{"name":"tap","steps":[]}],
                "view":{"kind":"element","tag":"button","ref":"btn","props":{
                  "onClick":{"event":"Click","action":"save",
                    "payload":{"id":{"expr":"state","name":"n"},"q":{"expr":"lit","value":"a\"<"}},
                    "debounce":250},
                  "onKeyDown":{"event":"keydown","action":"tap","throttle":10},
                  "type":{"expr":"lit","value":"button"}}}}"#,
        );
        let element = only_element(ui.body());
        assert_eq!(element.element_ref(), Some("btn"));
        let events = element.events();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event(), "click");
        assert_eq!(events[0].action(), "save");
        assert_eq!(events[0].payload_json(), Some(r#"{"id":7,"q":"a\"<"}"#));
        assert_eq!(events[0].debounce_ms(), Some(250));
        assert_eq!(events[0].throttle_ms(), None);
        assert_eq!(events[1].event(), "keydown");
        assert_eq!(events[1].action(), "tap");
        assert_eq!(events[1].payload_json(), None);
        assert_eq!(events[1].throttle_ms(), Some(10));
        assert_eq!(
            ui.to_rendered().body.into_string(),
            concat!(
                r#"<button type="button" data-constela-ref="btn" data-constela-on-click="save""#,
                r#" data-constela-payload-click="{&quot;id&quot;:7,&quot;q&quot;:&quot;a\&quot;&lt;&quot;}""#,
                r#" data-constela-debounce-click="250" data-constela-on-keydown="tap""#,
                r#" data-constela-throttle-keydown="10"></button>"#
            )
        );
        assert_lengths_match(&ui);
    }

    #[test]
    fn an_island_keeps_its_id_as_written_while_element_ids_are_prefixed() {
        let ui = evaluate_doc(
            r#"{"version":"1.0","view":{"kind":"island","id":"cart","strategy":"visible",
                "content":{"kind":"element","tag":"div","props":{"id":{"expr":"lit","value":"cart"}}}}}"#,
        );
        let [tree::Node::Island(island)] = ui.body() else {
            panic!("expected an island, got {:?}", ui.body());
        };
        assert_eq!(island.id(), "cart");
        assert_eq!(island.strategy(), crate::ast::IslandStrategy::Visible);
        assert_eq!(
            only_element(island.children()).attribute("id"),
            Some("c-cart")
        );
        assert_eq!(
            ui.to_rendered().body.into_string(),
            r#"<div data-constela-island="cart" data-constela-strategy="visible"><div id="c-cart"></div></div>"#
        );
        assert_lengths_match(&ui);
    }

    #[test]
    fn control_flow_leaves_no_node_of_its_own() {
        let ui = evaluate_doc(
            r#"{"version":"1.0",
                "state":{"rows":{"type":"list","initial":["a","b"]}},
                "components":{"Row":{"params":{"v":{"type":"string"}},
                  "view":{"kind":"element","tag":"li","children":[
                    {"kind":"text","value":{"expr":"param","name":"v"}},{"kind":"slot"}]}}},
                "view":{"kind":"element","tag":"ul","children":[
                  {"kind":"each","items":{"expr":"state","name":"rows"},"as":"r",
                   "body":{"kind":"component","name":"Row","props":{"v":{"expr":"var","name":"r"}},
                     "children":[{"kind":"if","condition":{"expr":"lit","value":true},
                       "then":{"kind":"text","value":{"expr":"lit","value":"!"}}}]}},
                  {"kind":"text","value":{"expr":"lit","value":""}}]}}"#,
        );
        let list = only_element(ui.body());
        assert_eq!(
            list.children().len(),
            2,
            "two items; the empty text keeps no node"
        );
        let item = match &list.children()[1] {
            tree::Node::Element(item) => item,
            other => panic!("expected an element, got {other:?}"),
        };
        assert_eq!(
            item.children(),
            [tree::Node::Text("b".into()), tree::Node::Text("!".into())].as_slice()
        );
        assert_eq!(
            ui.to_rendered().body.into_string(),
            "<ul><li>a!</li><li>b!</li></ul>"
        );
        assert_lengths_match(&ui);
    }

    #[test]
    fn a_code_block_is_the_pre_and_code_elements_it_is_written_as() {
        let ui = evaluate_doc(
            r#"{"version":"1.0","view":{"kind":"code",
                "language":{"expr":"lit","value":"ru\"st"},
                "content":{"expr":"lit","value":"<fn>"}}}"#,
        );
        let pre = only_element(ui.body());
        assert_eq!(pre.tag(), "pre");
        let code = only_element(pre.children());
        assert_eq!(code.tag(), "code");
        assert_eq!(code.attribute("class"), Some("language-rust"));
        assert_eq!(
            code.children(),
            [tree::Node::Text("<fn>".into())].as_slice()
        );
        assert_eq!(
            ui.to_rendered().body.into_string(),
            r#"<pre><code class="language-rust">&lt;fn&gt;</code></pre>"#
        );
        assert_lengths_match(&ui);
    }

    #[test]
    fn portals_keep_their_own_nodes_and_finish_inner_first() {
        let ui = evaluate_doc(
            r#"{"version":"1.0","view":{"kind":"element","tag":"main","children":[
                {"kind":"portal","target":"body","children":[
                  {"kind":"element","tag":"p","children":[{"kind":"text","value":{"expr":"lit","value":"outer"}}]},
                  {"kind":"portal","target":"head","children":[
                    {"kind":"text","value":{"expr":"lit","value":"inner"}}]}]}]}}"#,
        );
        assert!(only_element(ui.body()).children().is_empty());
        let targets: Vec<&str> = ui.portals().iter().map(EvaluatedPortal::target).collect();
        assert_eq!(targets, ["head", "body"]);
        assert_eq!(
            ui.portals()[0].children(),
            [tree::Node::Text("inner".into())].as_slice()
        );
        let rendered = ui.to_rendered();
        assert_eq!(rendered.body.clone().into_string(), "<main></main>");
        assert_eq!(
            rendered.portals[1].content.clone().into_string(),
            "<p>outer</p>"
        );
        assert_lengths_match(&ui);
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn markdown_is_the_one_trusted_markup_node() {
        let ui = evaluate_doc(
            r#"{"version":"1.0","view":{"kind":"markdown",
                "content":{"expr":"lit","value":"*hi* <script>x</script>"}}}"#,
        );
        let [tree::Node::Markup(html)] = ui.body() else {
            panic!("expected markup, got {:?}", ui.body());
        };
        assert!(html.as_str().contains("<em>hi</em>"), "{}", html.as_str());
        assert!(!html.as_str().contains("<script"), "{}", html.as_str());
        assert_eq!(ui.to_rendered().body.into_string(), html.as_str());
        assert_lengths_match(&ui);
    }

    #[test]
    fn route_metadata_is_carried_by_the_tree() {
        let document = document(
            r#"{"version":"1.0",
                "route":{"path":"/p/:id","title":{"expr":"route","name":"id","source":"param"},
                  "meta":{"description":{"expr":"lit","value":"d"}}},
                "view":{"kind":"element","tag":"div"}}"#,
        );
        let mut ctx = ctx_for(&document);
        ctx.route.params.insert("id".into(), "42".into());
        let ui = evaluate(&document, &ctx).expect("evaluates");
        assert_eq!(ui.title(), Some("42"));
        assert_eq!(ui.meta().get("description").map(String::as_str), Some("d"));
        let rendered = ui.clone().into_rendered();
        assert_eq!(rendered.title.as_deref(), Some("42"));
        assert_eq!(rendered.meta, ui.to_rendered().meta);
    }

    /// An `each` of elements carrying `attrs` bare `data-*` attributes each.
    /// Every attribute is a few bytes of markup, and its name and two bytes
    /// of length in the tree.
    fn attribute_flood(rows: usize, attrs: usize) -> (crate::Document, RenderContext) {
        let props: Vec<String> = (0..attrs)
            .map(|i| format!(r#""data-a{i}":{{"expr":"lit","value":true}}"#))
            .collect();
        let document = document(&format!(
            r#"{{"version":"1.0",
                "state":{{"rows":{{"type":"list","initial":[]}}}},
                "view":{{"kind":"each","items":{{"expr":"state","name":"rows"}},"as":"r",
                  "body":{{"kind":"element","tag":"i","props":{{{}}}}}}}}}"#,
            props.join(",")
        ));
        let mut ctx = ctx_for(&document);
        ctx.state
            .insert("rows".into(), Value::Array(vec![Value::Null; rows]));
        (document, ctx)
    }

    /// The bytes the finished view holds, counted from the tree itself: each
    /// slot, boxed record, attribute name, value and length, binding and
    /// string. Independent of the charges evaluation made.
    fn held_bytes(ui: &EvaluatedUi) -> usize {
        fn list(nodes: &[tree::Node]) -> usize {
            nodes.iter().map(node).sum()
        }
        fn attributes(element: &Element) -> usize {
            let count = element.attributes().len();
            if count == 0 {
                return 0;
            }
            element
                .attributes()
                .map(|a| {
                    let (name, value) = (a.name().len(), a.value().len());
                    name + value + tree::len_bytes(name) + tree::len_bytes(value)
                })
                .sum::<usize>()
                + tree::len_bytes(count)
        }
        fn node(node: &tree::Node) -> usize {
            size_of::<tree::Node>()
                + match node {
                    tree::Node::Element(element) => {
                        size_of::<Element>()
                            + attributes(element)
                            + element
                                .events()
                                .iter()
                                .map(|binding| {
                                    size_of::<EventBinding>()
                                        + binding.event().len()
                                        + binding.action().len()
                                        + binding.payload_json().map_or(0, str::len)
                                })
                                .sum::<usize>()
                            + element.element_ref().map_or(0, str::len)
                            + list(element.children())
                    }
                    tree::Node::Text(text) => text.len(),
                    tree::Node::Island(island) => {
                        size_of::<Island>() + island.id().len() + list(island.children())
                    }
                    tree::Node::Markup(html) => html.as_str().len(),
                }
        }
        list(ui.body())
            + ui.portals()
                .iter()
                .map(|portal| {
                    size_of::<EvaluatedPortal>() + portal.target().len() + list(portal.children())
                })
                .sum::<usize>()
    }

    /// `evaluate` and `render` agree, the tree meter is not what fails, and
    /// when the render succeeds the meter charged exactly the bytes the view
    /// holds.
    ///
    /// The outcome: the markup the body and portals take, or `None` on an
    /// error.
    fn assert_never_the_tree(document: &crate::Document, ctx: &RenderContext) -> Option<usize> {
        let rendered = render(document, ctx);
        let tree = TreeBytes::new(ctx.limits.max_nodes, ctx.limits.max_output_bytes);
        match evaluate_metered(document, ctx, fuel_for(&ctx.limits), &tree) {
            Ok(ui) => {
                let rendered = rendered.expect("render is evaluate, then write");
                let written = ui.to_rendered();
                assert_eq!(
                    written.body.clone().into_string(),
                    rendered.body.clone().into_string()
                );
                assert_eq!(written.title, rendered.title);
                assert_eq!(written.meta, rendered.meta);
                assert_eq!(written.portals.len(), rendered.portals.len());
                for (a, b) in written.portals.iter().zip(&rendered.portals) {
                    assert_eq!(
                        (&a.target, &a.content.clone().into_string()),
                        (&b.target, &b.content.clone().into_string())
                    );
                }
                assert_lengths_match(&ui);
                assert_eq!(
                    tree.spent(),
                    held_bytes(&ui),
                    "the tree meter charged what the view holds"
                );
                assert!(tree.spent() <= tree.limit());
                Some(ui.body_len + ui.portals.iter().map(|p| p.html_len).sum::<usize>())
            }
            Err(err) => {
                let rendered = rendered.expect_err("render is evaluate, then write");
                assert_eq!(err.diagnostics(), rendered.diagnostics());
                for diagnostic in err.diagnostics() {
                    assert!(
                        !diagnostic.message.contains("evaluated view"),
                        "the tree meter tripped: {diagnostic:?}"
                    );
                }
                None
            }
        }
    }

    /// The least value of the limit `set` changes at which the render
    /// succeeds, searching `0..=high`, where it succeeds.
    fn least_limit(
        document: &crate::Document,
        ctx: &RenderContext,
        high: usize,
        set: impl Fn(&mut RenderLimits, usize),
    ) -> usize {
        let renders = |value: usize| {
            let mut ctx = ctx.clone();
            set(&mut ctx.limits, value);
            render(document, &ctx).is_ok()
        };
        assert!(renders(high), "renders at the upper bound");
        let (mut low, mut high) = (0usize, high);
        while low < high {
            let mid = low + (high - low) / 2;
            if renders(mid) {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        low
    }

    /// Run `document` at the fewest nodes and the smallest markup cap it
    /// renders at, and just under each, and at caps further under: it
    /// renders at the exact limits, and every failure below them is a node,
    /// markup or allocation failure, never the tree.
    ///
    /// At the exact limits the tree's bound is as tight as the document can
    /// make it, so a wrong ratio or structure allowance trips it, and under
    /// them an element whose tree charge came before its markup was checked
    /// trips it.
    fn assert_never_the_tree_at_exact_limits(document: &crate::Document, ctx: &RenderContext) {
        let nodes = least_limit(document, ctx, ctx.limits.max_nodes, |l, n| l.max_nodes = n);
        let mut exact = ctx.clone();
        exact.limits.max_nodes = nodes;
        let cap = least_limit(document, &exact, ctx.limits.max_output_bytes, |l, c| {
            l.max_output_bytes = c;
        });
        exact.limits.max_output_bytes = cap;
        assert!(
            assert_never_the_tree(document, &exact).is_some(),
            "renders at {nodes} nodes and {cap} bytes"
        );
        let mut under = exact;
        for c in [
            cap.saturating_sub(1),
            cap - cap / 16,
            cap * 3 / 4,
            cap / 2,
            cap / 4,
            0,
        ] {
            if c < cap {
                under.limits.max_output_bytes = c;
                assert!(assert_never_the_tree(document, &under).is_none(), "{c}");
            }
        }
        under.limits.max_output_bytes = cap;
        if nodes > 0 {
            under.limits.max_nodes = nodes - 1;
            assert!(assert_never_the_tree(document, &under).is_none());
        }
    }

    /// A document whose view is `view`, with an action `a`, at the default
    /// limits.
    fn single(view: &str) -> (crate::Document, RenderContext) {
        let document = document(&format!(
            r#"{{"version":"1.0","actions":[{{"name":"a","steps":[]}}],"view":{view}}}"#
        ));
        let ctx = ctx_for(&document);
        (document, ctx)
    }

    fn bare_attributes(count: usize) -> String {
        (0..count)
            .map(|i| format!(r#""data-a{i}":{{"expr":"lit","value":true}}"#))
            .collect::<Vec<_>>()
            .join(",")
    }

    fn short_bindings(count: usize) -> String {
        (0..count)
            .map(|i| {
                let event = char::from(b'a' + u8::try_from(i).expect("under 26"));
                format!(r#""on{event}":{{"event":"{event}","action":"a"}}"#)
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn an_element_spends_its_markup_before_the_tree_is_charged() {
        // A `div` holding an `i` with a hundred bare attributes, at exactly
        // its two nodes. Under a 5-byte cap the `i` keeps over 1 100 bytes
        // of view against a 612-byte bound, so charging the view before its
        // opening tag is checked against the cap would fail on the tree; it
        // fails on the markup, as the render always did.
        let (document, mut ctx) = single(&format!(
            r#"{{"kind":"element","tag":"div","children":[
                {{"kind":"element","tag":"i","props":{{{}}}}}]}}"#,
            bare_attributes(100)
        ));
        ctx.limits.max_nodes = 2;
        ctx.limits.max_output_bytes = 5;
        let err = render(&document, &ctx).expect_err("over 5 bytes");
        assert_eq!(err.diagnostics()[0].path, "view.children[0]");
        assert_eq!(
            err.diagnostics()[0].message,
            "render would produce more than 5 bytes of markup"
        );
        assert_never_the_tree(&document, &ctx);
        for cap in 0..1_000 {
            ctx.limits.max_output_bytes = cap;
            assert_never_the_tree(&document, &ctx);
        }
        assert_never_the_tree_at_exact_limits(&document, &ctx_for(&document));
    }

    #[test]
    fn each_construct_renders_at_its_exact_limits() {
        let views = [
            // The structure of a `code` node with no text or class: 240
            // bytes, against one node and its 24 bytes of markup.
            r#"{"kind":"code","language":{"expr":"lit","value":""},"content":{"expr":"lit","value":""}}"#.to_owned(),
            r#"{"kind":"code","language":{"expr":"lit","value":"rust"},"content":{"expr":"lit","value":"x"}}"#.to_owned(),
            // Twenty-six bindings of one-byte events: 66 bytes of view for
            // each 23 of markup, the closest a real document comes to the
            // ratio.
            format!(r#"{{"kind":"element","tag":"i","props":{{{}}}}}"#, short_bindings(26)),
            format!(r#"{{"kind":"element","tag":"br","props":{{{}}}}}"#, bare_attributes(100)),
            r#"{"kind":"element","tag":"br"}"#.to_owned(),
            format!(
                r#"{{"kind":"portal","target":"{}","children":[]}}"#,
                "t".repeat(policy::MAX_PORTAL_TARGET_BYTES)
            ),
            r#"{"kind":"island","id":"x","strategy":"load","content":{"kind":"text","value":{"expr":"lit","value":"a"}}}"#.to_owned(),
            r#"{"kind":"text","value":{"expr":"lit","value":"a"}}"#.to_owned(),
        ];
        for view in views {
            let (document, ctx) = single(&view);
            assert_never_the_tree_at_exact_limits(&document, &ctx);
        }
        // An `each` of the bindings element, under a lowered markup cap.
        let (document, mut ctx) = repeated(
            &format!(
                r#"{{"kind":"element","tag":"i","props":{{{}}}}}"#,
                short_bindings(26)
            ),
            300,
        );
        ctx.limits.max_output_bytes = 256 * 1024;
        assert_never_the_tree_at_exact_limits(&document, &ctx);
    }

    #[test]
    fn an_attribute_flood_fails_on_the_markup_and_never_on_the_tree() {
        let (document, mut ctx) = attribute_flood(5_000, 20);
        let markup = render(&document, &ctx).expect("fits the default limits");
        let written = markup.body.clone().into_string().len();
        let element_len =
            "<i></i>".len() + (0..20).map(|i| format!(" data-a{i}").len()).sum::<usize>();
        assert_eq!(written, 5_000 * element_len);

        // Before each opening tag the output meter checks ` name=""` for
        // every bare attribute, three bytes more than it writes. For the last
        // element that is 60 bytes over, less the four of its `</i>`, so the
        // markup fits a cap of `written + 56` and not one byte less. The
        // tree, at about the size of the markup, is never what decides.
        ctx.limits.max_output_bytes = written + 56;
        let ui = evaluate(&document, &ctx).expect("the markup fits, so the tree fits");
        assert_eq!(
            ui.to_rendered().body.into_string(),
            markup.body.into_string()
        );
        assert_never_the_tree(&document, &ctx);

        ctx.limits.max_output_bytes = written + 55;
        let err = evaluate(&document, &ctx).expect_err("one byte short");
        assert!(
            err.diagnostics()[0].message.contains("bytes of markup"),
            "{err}"
        );
        assert_never_the_tree(&document, &ctx);

        // A hundred attributes on each of 5 000 elements is over 4 MiB of
        // markup, and fails there.
        let (document, ctx) = attribute_flood(5_000, 100);
        let err = evaluate(&document, &ctx).expect_err("over 4 MiB of markup");
        assert!(
            err.diagnostics()[0].message.contains("bytes of markup"),
            "{err}"
        );
        assert_never_the_tree(&document, &ctx);
    }

    /// An `each` of `rows` elements written by `body`, in a `div`, with an
    /// action `a`.
    fn repeated(body: &str, rows: usize) -> (crate::Document, RenderContext) {
        let document = document(&format!(
            r#"{{"version":"1.0",
                "state":{{"rows":{{"type":"list","initial":[]}}}},
                "actions":[{{"name":"a","steps":[]}}],
                "view":{{"kind":"element","tag":"div","children":[
                  {{"kind":"each","items":{{"expr":"state","name":"rows"}},"as":"r","body":{body}}}]}}}}"#
        ));
        let mut ctx = ctx_for(&document);
        ctx.state
            .insert("rows".into(), Value::Array(vec![Value::Null; rows]));
        ctx.limits.max_each_items = rows;
        (document, ctx)
    }

    #[test]
    fn short_elements_under_a_lowered_markup_cap_render_as_the_markup_allows() {
        let br = r#"{"kind":"element","tag":"br"}"#;
        let b = r#"{"kind":"element","tag":"b"}"#;
        let td = r#"{"kind":"element","tag":"tr","children":[
            {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}}},
            {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}}},
            {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}}},
            {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}}},
            {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}}},
            {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}}}]}"#;
        // (body, rows, markup cap, markup it writes)
        let cases = [
            (br, 16_000, 64 * 1024, 11 + 16_000 * 4),
            (br, 16_000, 256 * 1024, 11 + 16_000 * 4),
            (b, 45_000, 1024 * 1024, 11 + 45_000 * 7),
            (td, 5_000, 1024 * 1024, 11 + 5_000 * (9 + 6 * 19)),
        ];
        for (body, rows, cap, markup) in cases {
            let (document, mut ctx) = repeated(body, rows);
            ctx.limits.max_output_bytes = cap;
            let ui = evaluate(&document, &ctx).expect("the markup fits the cap");
            let written = ui.to_rendered().body.into_string();
            assert_eq!(written.len(), markup, "{body}");
            assert_never_the_tree(&document, &ctx);
        }
    }

    #[test]
    fn the_tree_limit_is_structure_per_node_plus_four_bytes_per_markup_byte() {
        let limits = RenderLimits::default();
        let meter = TreeBytes::new(limits.max_nodes, limits.max_output_bytes);
        assert_eq!(
            meter.limit(),
            50_000 * super::super::budget::STRUCT_PER_NODE + 4 * 4 * 1024 * 1024
        );
        // No floor: no nodes and no markup keep nothing.
        assert_eq!(TreeBytes::new(0, 0).limit(), 0);
        assert_eq!(TreeBytes::new(usize::MAX, 1).limit(), usize::MAX);
    }

    #[test]
    fn a_table_at_the_node_limit_fits_the_tree_budget() {
        // 4 999 rows of a row and four cells with a class and text: 44 991
        // nodes, under the default 50 000.
        let document = document(
            r#"{"version":"1.0",
                "state":{"rows":{"type":"list","initial":[]}},
                "view":{"kind":"each","items":{"expr":"state","name":"rows"},"as":"r",
                  "body":{"kind":"element","tag":"tr","children":[
                    {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}},
                     "children":[{"kind":"text","value":{"expr":"var","name":"r"}}]},
                    {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}},
                     "children":[{"kind":"text","value":{"expr":"var","name":"r"}}]},
                    {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}},
                     "children":[{"kind":"text","value":{"expr":"var","name":"r"}}]},
                    {"kind":"element","tag":"td","props":{"class":{"expr":"lit","value":"c"}},
                     "children":[{"kind":"text","value":{"expr":"var","name":"r"}}]}]}}}"#,
        );
        let mut ctx = ctx_for(&document);
        ctx.state.insert(
            "rows".into(),
            Value::Array(vec![Value::String("x".repeat(64)); 4_999]),
        );
        let ui = evaluate(&document, &ctx).expect("fits every default limit");
        assert_eq!(ui.body().len(), 4_999);
        assert_lengths_match(&ui);
    }

    /// A small deterministic generator of documents, driven by a proptest
    /// seed: nested `each` of elements with random allowed attributes,
    /// bindings, `ref`s, text, code, islands, portals and (with the feature)
    /// `markdown`.
    struct DocGen {
        state: u64,
        islands: usize,
    }

    impl DocGen {
        fn next(&mut self) -> u64 {
            // xorshift64*
            self.state ^= self.state >> 12;
            self.state ^= self.state << 25;
            self.state ^= self.state >> 27;
            self.state.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: usize) -> usize {
            usize::try_from(self.next() % n as u64).expect("small")
        }

        fn pick<'s>(&mut self, items: &[&'s str]) -> &'s str {
            items[self.below(items.len())]
        }

        /// `loops` is how many `each` enclose this node: `r{n}` and `i{n}`
        /// are bound for each `n` below it.
        fn node(&mut self, depth: usize, loops: usize) -> String {
            let leaf = depth >= 4;
            let kinds = if cfg!(feature = "markdown") { 10 } else { 9 };
            match self.below(if leaf { 3 } else { kinds }) {
                0 | 1 | 8 => self.element(depth, loops),
                2 => self.text(loops),
                3 => {
                    let rows = loops;
                    format!(
                        r#"{{"kind":"each","items":{{"expr":"state","name":"rows"}},"as":"r{rows}","index":"i{rows}","body":{}}}"#,
                        self.node(depth + 1, loops + 1)
                    )
                }
                4 => format!(
                    r#"{{"kind":"code","language":{{"expr":"lit","value":"{}"}},"content":{}}}"#,
                    self.pick(&["rust", "", "c++", "a\\\"b"]),
                    self.value(loops)
                ),
                5 => {
                    self.islands += 1;
                    let id = self.islands;
                    let strategy = self.pick(&["load", "idle", "visible"]);
                    let content = self.node(depth + 1, loops);
                    format!(
                        r#"{{"kind":"island","id":"i\"{id}","strategy":"{strategy}","content":{content}}}"#
                    )
                }
                6 => {
                    let children: Vec<String> = (0..self.below(3))
                        .map(|_| self.node(depth + 1, loops))
                        .collect();
                    format!(
                        r#"{{"kind":"portal","target":"{}","children":[{}]}}"#,
                        self.pick(&["body", "head", "#modal-root"]),
                        children.join(",")
                    )
                }
                7 => format!(
                    r#"{{"kind":"if","condition":{{"expr":"lit","value":{}}},"then":{}}}"#,
                    self.pick(&["true", "false"]),
                    self.node(depth + 1, loops)
                ),
                _ => format!(r#"{{"kind":"markdown","content":{}}}"#, self.value(loops)),
            }
        }

        fn value(&mut self, loops: usize) -> String {
            if loops > 0 && self.below(3) == 0 {
                let n = self.below(loops);
                return format!(r#"{{"expr":"var","name":"{}{n}"}}"#, self.pick(&["r", "i"]));
            }
            format!(
                r#"{{"expr":"lit","value":{}}}"#,
                self.pick(&[
                    "true",
                    "false",
                    "null",
                    "0",
                    "\"\"",
                    "\"x\"",
                    "\"c\"",
                    "\"#top\"",
                    "\"_blank\"",
                    "\"a  b\"",
                    "\"<&\\\"'>\"",
                    "\"é€\"",
                    "\"*hi* <b>x</b>\"",
                    "\"https://e.x/a?b=1&c=2\"",
                ])
            )
        }

        fn text(&mut self, loops: usize) -> String {
            format!(r#"{{"kind":"text","value":{}}}"#, self.value(loops))
        }

        fn element(&mut self, depth: usize, loops: usize) -> String {
            let tag = self.pick(&[
                "div", "span", "br", "b", "i", "td", "img", "input", "a", "p", "hr", "li", "wbr",
            ]);
            let mut props = Vec::new();
            for _ in 0..self.below(7) {
                let name = self.pick(&[
                    "id",
                    "class",
                    "title",
                    "dir",
                    "rel",
                    "hidden",
                    "alt",
                    "href",
                    "src",
                    "target",
                    "data-a",
                    "data-bb",
                    "aria-label",
                    "for",
                    "aria-labelledby",
                    "lang",
                    "tabindex",
                    "className",
                    "htmlFor",
                    "min",
                ]);
                let value = if name == "id" && loops > 0 {
                    format!(r#"{{"expr":"var","name":"i{}"}}"#, loops - 1)
                } else {
                    self.value(loops)
                };
                props.push(format!(r#""{name}":{value}"#));
            }
            for _ in 0..self.below(3) {
                let event = self.pick(&["click", "x", "KeyDown", "-", "input"]);
                let payload = match self.below(3) {
                    0 => String::new(),
                    1 => format!(r#","payload":{}"#, self.value(loops)),
                    _ => format!(
                        r#","payload":{{"a":{},"b":{}}}"#,
                        self.value(loops),
                        self.value(loops)
                    ),
                };
                let timing = match self.below(3) {
                    0 => "",
                    1 => r#","debounce":250"#,
                    _ => r#","throttle":5"#,
                };
                props.push(format!(
                    r#""on{event}":{{"event":"{event}","action":"{}"{payload}{timing}}}"#,
                    self.pick(&["go", "a"])
                ));
            }
            // Now and then a flood: many bare attributes, or many bindings
            // of one-byte events, which keep the most view per markup byte.
            if self.below(6) == 0 {
                for i in 0..self.below(40) {
                    props.push(format!(r#""data-f{i}":{{"expr":"lit","value":true}}"#));
                }
            }
            if self.below(6) == 0 {
                for i in 0..self.below(27) {
                    let event = char::from(b'a' + u8::try_from(i).expect("under 26"));
                    props.push(format!(
                        r#""on{event}":{{"event":"{event}","action":"{}"}}"#,
                        self.pick(&["go", "a"])
                    ));
                }
            }
            props.sort();
            props.dedup_by(|a, b| a.split(':').next() == b.split(':').next());
            let reference = match self.below(3) {
                0 => r#","ref":"r""#,
                1 => r#","ref":"a_longer_ref""#,
                _ => "",
            };
            let children: Vec<String> = if policy::VOID_TAGS.contains(&tag) {
                Vec::new()
            } else {
                (0..self.below(4))
                    .map(|_| self.node(depth + 1, loops))
                    .collect()
            };
            format!(
                r#"{{"kind":"element","tag":"{tag}"{reference},"props":{{{}}},"children":[{}]}}"#,
                props.join(","),
                children.join(",")
            )
        }
    }

    /// 0 for `exp == 0`, else a number in `2^(exp-1)..2^exp`: spread evenly
    /// over the powers of two.
    fn log_spread(exp: u32, mantissa: u64) -> usize {
        if exp == 0 {
            return 0;
        }
        let low = 1u64 << (exp - 1);
        usize::try_from(low + mantissa % low.max(1)).expect("fits")
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            cases: 384,
            ..proptest::prelude::ProptestConfig::default()
        })]

        /// For any document and any limits, the tree meter never trips,
        /// writing the tree is the render, and the meter charged what the
        /// view holds. A document that renders is run again at the fewest
        /// nodes and smallest cap it renders at, and under them.
        #[test]
        fn the_tree_meter_never_trips_under_any_limits(
            seed in 1u64..,
            rows in 0usize..=400,
            output_exp in 0u32..=22,
            output_mantissa in proptest::prelude::any::<u64>(),
            nodes_exp in 0u32..=16,
            nodes_mantissa in proptest::prelude::any::<u64>(),
            max_depth in 0usize..=12,
            each_exp in 0u32..=13,
            each_mantissa in proptest::prelude::any::<u64>(),
        ) {
            let mut generator = DocGen { state: seed, islands: 0 };
            let view = generator.element(0, 0);
            let source = format!(
                r#"{{"version":"1.0",
                    "state":{{"rows":{{"type":"list","initial":[]}}}},
                    "actions":[{{"name":"go","steps":[]}},{{"name":"a","steps":[]}}],
                    "view":{view}}}"#
            );
            let Ok(document) =
                crate::Document::parse(&source, &crate::Limits::default())
            else {
                return Err(proptest::test_runner::TestCaseError::reject("invalid document"));
            };
            let mut ctx = ctx_for(&document);
            ctx.state.insert(
                "rows".into(),
                Value::Array((0..rows).map(|i| Value::from(format!("v{i}"))).collect()),
            );
            ctx.limits = RenderLimits {
                max_depth,
                max_nodes: log_spread(nodes_exp, nodes_mantissa).min(60_000),
                max_each_items: log_spread(each_exp, each_mantissa).min(5_000),
                max_output_bytes: log_spread(output_exp, output_mantissa).min(2 * 1024 * 1024),
            };
            if assert_never_the_tree(&document, &ctx).is_some() {
                assert_never_the_tree_at_exact_limits(&document, &ctx);
            }
        }
    }

    #[test]
    fn the_tree_types_stay_small() {
        // The tree budget's proof counts these sizes; a field added to a node
        // type shows up here first. The `tree_proof` tests in `budget` pin
        // the exact values on a 64-bit target.
        assert!(size_of::<tree::Node>() <= 24, "{}", size_of::<tree::Node>());
        assert!(size_of::<Element>() <= 96, "{}", size_of::<Element>());
        assert!(
            size_of::<tree::Attribute<'_>>() <= 32,
            "{}",
            size_of::<tree::Attribute<'_>>()
        );
    }
}
