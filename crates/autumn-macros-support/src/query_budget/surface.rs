//! The framework methods, macros and types the analysis recognizes.

// ── Recognized framework surface ─────────────────────────────────────

/// diesel / diesel-async executor methods. Calling one *is* the round trip.
pub(super) const EXECUTORS: &[&str] = &[
    "load",
    "load_stream",
    "first",
    "get_result",
    "get_results",
    "execute",
];

/// Repository/`Db` chain methods that refine *how* a later query runs without
/// issuing one themselves. The value they return is still a handle.
pub(super) const HANDLE_BUILDERS: &[&str] = &[
    "on_primary",
    "on_replica",
    "primary",
    "replica",
    "from_shard",
    "for_shard",
    "with_shard",
    "shard",
    "scoped",
    "scope",
    "unscoped",
    "across_tenants",
    "for_tenant",
    "with_actor",
    "acting_as",
    "read_only",
    "as_mut",
    "as_ref",
    "reborrow",
    "clone",
    // Query-DSL refinements on a repository's aggregate/finder builders. They
    // are pure builder calls, so splitting a chain across `let` bindings must
    // not change the count.
    "filter",
    "order",
    "order_by",
    "order_by_aggregate_asc",
    "order_by_aggregate_desc",
    "group_by",
    "having",
    "limit",
    "offset",
    "select",
    "page",
    "per_page",
    // The scoped query builder, `repo.query()`. Only its `load` or `first`
    // runs the query. An awaited `with_deleted()` is the repository's own
    // read, and the analysis counts any awaited chain.
    "query",
    "with_deleted",
    "then_order_by",
];

/// `Option`/`Result` methods that call their closure **at most once**. A
/// query inside one is a fixed cost. An iterator has some of these names
/// too, so the receiver must be known to be an `Option` or a `Result`.
pub(super) const AT_MOST_ONCE_CLOSURE_METHODS: &[&str] = &[
    "take_if",
    "unwrap_or_else",
    "ok_or_else",
    "get_or_insert_with",
    "unwrap_or_default",
    "map",
    "map_err",
    "map_or",
    "map_or_else",
    "and_then",
    "or_else",
    "filter",
    "inspect",
    "inspect_err",
    "is_some_and",
    "is_none_or",
    "is_ok_and",
    "is_err_and",
];

/// Macros that are structurally incapable of issuing a query, however they
/// mention the handle (`tracing::debug!(db = ?db, …)`, `format!("{db:?}")`).
pub(super) const INERT_MACROS: &[&str] = &[
    "format",
    "write",
    "writeln",
    "print",
    "println",
    "eprint",
    "eprintln",
    "panic",
    "todo",
    "unimplemented",
    "unreachable",
    "dbg",
    "vec",
    "matches",
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "trace",
    "debug",
    "info",
    "warn",
    "error",
    "event",
    "span",
    "log",
    // Template macros. Sync by construction, so they cannot drive a future;
    // one that *does* contain an `await` is caught by the check above before
    // this list is consulted.
    "html",
    "maud",
    "json",
];

/// Methods that run their closure **exactly once**, so a query inside is a
/// fixed cost rather than a per-element one. `Db::tx` / `Db::tx_with` are
/// autumn's transaction API (`crates/autumn-web/src/db.rs`); `transaction` is
/// diesel-async's own.
pub(super) const TRANSACTION_METHODS: &[&str] = &["tx", "tx_with", "tx_immediate", "transaction"];

/// Free functions whose closure likewise runs exactly once, and which take the
/// connection as their first argument (`crates/autumn-web/src/db.rs`).
pub(super) const TRANSACTION_FREE_FNS: &[&str] = &[
    "scoped_transaction",
    "scoped_immediate_transaction",
    "maybe_immediate_transaction",
    "savepoint",
];

/// Repository methods that walk a whole table through a keyset cursor. Their
/// query count is the table's size divided by the batch size — unbounded at
/// compile time, however small the budget looks.
pub(super) const UNBOUNDED_METHODS: &[&str] = &["find_in_batches", "find_each"];

/// Free functions that may receive the handle without querying through it.
pub(super) const SAFE_FREE_FNS: &[&str] = &["drop"];

/// Field and accessor names that conventionally *hold* a database handle
/// rather than query through one: `self.repo`, `state.db`, `app.pool()`. A
/// handle reached this way is tracked like one named in the signature, so a
/// query issued through it is still counted.
pub(super) const HANDLE_ACCESSORS: &[&str] =
    &["db", "repo", "repository", "pool", "conn", "connection"];

/// The accessors in [`HANDLE_ACCESSORS`] that give a connection, not a
/// repository. A transaction runs its callback once only on a connection.
pub(super) const DB_ACCESSORS: &[&str] = &["db", "pool", "conn", "connection"];

/// Methods that turn a known `LazyDb` into a live `Db` without a query:
/// `LazyDb::checkout` (crates/autumn-web/src/db.rs, #2264). The call costs nothing and
/// its result is a handle.
///
/// Not in `HANDLE_ACCESSORS`, which matches a name on any receiver:
/// "checkout" is also a domain verb (`autumn-billing`'s
/// `self.checkout(&snapshot)`). It applies only to a receiver known to be a
/// `LazyDb` (`expr_is_lazy_db`).
pub(super) const HANDLE_TRANSITIONS: &[&str] = &["checkout"];

/// `Result`/`Option`-unwrapping methods that stand in for the `?` operator
/// (`ctx.conn().await.expect("connection")`, the documented shape in
/// `crates/autumn-web/src/seed.rs`) without themselves issuing a query. Deliberately
/// narrow: only the two spellings actually used for this in the codebase —
/// `.ok()`, `.unwrap_or_else(...)`, and friends are a known, unaddressed gap
/// (see `docs/guide/query-budgets.md` update tracking #2546).
pub(super) const RESULT_UNWRAP_METHODS: &[&str] = &["expect", "unwrap"];

/// Exact type names that name a database handle.
pub(super) const HANDLE_TYPES: &[&str] = &[
    "Db",
    "LazyDb",
    "ShardedDb",
    "ShardedReadDb",
    "TestDb",
    "AsyncPgConnection",
    "AsyncConnection",
    "PgConnection",
    "SqliteConnection",
    "PooledConnection",
];

/// Wrappers to look inside for a `LazyDb` parameter (`Result<LazyDb, E>`). An
/// allowlist: an unknown wrapper (`Cart<LazyDb>`) may have its own domain
/// `checkout()` (Codex review, PR #2762, round 7).
/// Extractors that hand a handler a value the router shares. What they hold
/// is a handle by the same rule as a parameter type.
pub(super) const STATE_EXTRACTORS: &[&str] = &["State", "Extension"];

pub(super) const LAZY_DB_WRAPPERS: &[&str] =
    &["Result", "Option", "Arc", "Rc", "Box", "Extension", "State"];

/// Methods whose result is a container of what their callback returns:
/// `ids.iter().map(|_| &repo)`, `flag.then(|| &repo)`.
pub(super) const WRAPPING_CALLBACKS: &[&str] = &[
    "map",
    "map_err",
    "then",
    "then_some",
    "ok_or",
    "ok_or_else",
    "reduce",
];

/// Iterator adapters whose items are the parts of what their callback
/// returns: `filter_map(|_| Some(&repo))` yields handles.
pub(super) const FLATTENING_CALLBACKS: &[&str] = &["filter_map", "flat_map", "map_while", "scan"];

/// Methods whose result is what their callback returns, or what their other
/// arguments hold: `fold(init, f)`, `unwrap_or_else(f)`, `find_map(f)`.
pub(super) const DIRECT_CALLBACKS: &[&str] = &[
    "and_then",
    "or",
    "xor",
    "unwrap_or",
    "or_else",
    "find_map",
    "fold",
    "try_fold",
    // Its `Try` result holds the callback's residual: `Err(&repo)`.
    "try_for_each",
    "unwrap_or_else",
    "map_or",
    "map_or_else",
];

/// Element methods whose result is only what their seed and callback give:
/// `map_or(0, |_| 1)` is an `i32`, not an element.
pub(super) const OUTPUT_CALLBACKS: &[&str] = &["map_or", "map_or_else", "fold", "try_fold"];

/// Methods whose result has the receiver's type.
pub(super) const SAME_TYPE_METHODS: &[&str] = &["clone", "to_owned"];

/// Constructors that build a carrier and run no code.
pub(super) const CONTAINER_CONSTRUCTORS: &[&str] = &["Some", "Ok", "Err"];

/// Methods that call a closure argument. A function given by path in its
/// place is opaque.
pub(super) const CALLBACK_METHODS: &[&str] = &[
    "map",
    "map_or",
    "map_or_else",
    "and_then",
    "for_each",
    "try_for_each",
    "filter",
    "filter_map",
    "flat_map",
    "find",
    "find_map",
    "fold",
    "try_fold",
    "any",
    "all",
    "inspect",
    "position",
    "scan",
    "take_while",
    "skip_while",
    "then",
    "unwrap_or_else",
    "ok_or_else",
    "get_or_insert_with",
    "or_else",
    "map_err",
    "is_some_and",
    "is_none_or",
    "is_ok_and",
    "is_err_and",
    "reduce",
    "max_by",
    "min_by",
    "max_by_key",
    "min_by_key",
    "retain",
    "sort_by",
    "sort_by_key",
    "sort_unstable_by",
    "sort_unstable_by_key",
];

/// Smart pointers. They deref to what they hold, so `Arc<PgPostRepository>`
/// is a handle.
pub(super) const SMART_POINTERS: &[&str] = &["Box", "Arc", "Rc"];

/// Standard collection types. One of a handle type (`Vec<Db>`,
/// `HashMap<i64, PgPostRepository>`) is a carrier: a known container method
/// on it is not a query, and its parts are handles.
pub(super) const CARRIER_TYPES: &[&str] = &[
    "Vec",
    "VecDeque",
    "Option",
    "HashMap",
    "HashSet",
    "BTreeMap",
    "BTreeSet",
    "BinaryHeap",
    "LinkedList",
    "IndexMap",
    "IndexSet",
];

/// Methods on a carrier that return nothing, a number or a `bool`: not a
/// part of it.
pub(super) const SCALAR_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "capacity",
    "contains_key",
    "is_some",
    "is_none",
    "is_ok",
    "is_err",
    "is_some_and",
    "is_none_or",
    "is_ok_and",
    "is_err_and",
    "contains",
    "count",
    "any",
    "all",
    "position",
    "for_each",
    "try_for_each",
    "push",
    "push_back",
    "push_front",
    "extend",
    "append",
    "clear",
    "truncate",
    "sort",
    "sort_by",
    "sort_by_key",
    "sort_unstable",
    "sort_unstable_by",
    "sort_unstable_by_key",
    "dedup",
    "reverse",
    "retain",
    "swap",
    "resize",
    "resize_with",
    "reserve",
    "shrink_to_fit",
];

/// Methods on a carrier that return a carrier: a view, an iterator, or an
/// `Option` of a part.
pub(super) const CARRIER_METHODS: &[&str] = &[
    "take_if",
    "as_mut_slice",
    "make_contiguous",
    "split_off",
    "xor",
    "err",
    "map_err",
    "then",
    "then_some",
    "iter",
    "iter_mut",
    "into_iter",
    "as_ref",
    "as_mut",
    "as_slice",
    "clone",
    "cloned",
    "copied",
    "map",
    "filter",
    "filter_map",
    "flat_map",
    "and_then",
    "or",
    "or_else",
    "enumerate",
    "rev",
    "skip",
    "take",
    "replace",
    "chain",
    "zip",
    "peekable",
    "collect",
    "by_ref",
    "first",
    "last",
    "get",
    "get_mut",
    "pop",
    "next",
    "nth",
    "find",
    "find_map",
    "inspect",
    "inspect_err",
    "step_by",
    "chunks",
    "windows",
    "skip_while",
    "take_while",
    "ok",
    "ok_or",
    "ok_or_else",
    "as_deref",
    "as_deref_mut",
    "drain",
    "values",
    "values_mut",
    "into_values",
    "keys",
    "into_keys",
    "pop_back",
    "pop_front",
    "to_vec",
    "flatten",
    // An iterator's extrema are an `Option` of an element.
    "max",
    "min",
    "max_by",
    "min_by",
    "max_by_key",
    "min_by_key",
    "reduce",
];

/// Methods on a carrier that return a part of it, which is a handle.
pub(super) const ELEMENT_METHODS: &[&str] = &[
    "unwrap_err",
    "expect_err",
    "remove",
    "swap_remove",
    "insert",
    "unwrap",
    "expect",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "unwrap_unchecked",
    "map_or",
    "map_or_else",
    "fold",
    "try_fold",
    "get_or_insert",
    "get_or_insert_with",
];

/// The methods of each standard container [`Shape`]. Each list holds only
/// the methods that container type has, and that no extension trait can
/// take over (#2316):
///
/// * not a slice method reached through `Deref` (`Vec::first` is `[T]::first`):
///   a trait method on `Vec<T>` is found first;
/// * not `clone`: `Clone` for a container needs `T: Clone`, and when it does
///   not hold, a trait method of that name runs.
/// * not `extend`: it comes from the `Extend` trait and takes `&mut self`, so
///   a user trait method `extend(&self)` is found first.
///
/// [`Shape`]: super::shape::Shape
pub(super) const BOOL_METHODS: &[&str] = &["then", "then_some"];

pub(super) const VEC_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "split_off",
    "capacity",
    "into_iter",
    "as_slice",
    "as_mut_slice",
    "as_ref",
    "as_mut",
    "pop",
    "push",
    "insert",
    "remove",
    "swap_remove",
    "append",
    "clear",
    "truncate",
    "dedup",
    "retain",
    "resize",
    "resize_with",
    "reserve",
    "shrink_to_fit",
    "drain",
];

/// An array's own methods. Its slice methods come through unsizing, after
/// any trait method on the array.
pub(super) const ARRAY_METHODS: &[&str] =
    &["as_slice", "as_mut_slice", "into_iter", "as_ref", "as_mut"];

/// A slice.
pub(super) const SLICE_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "contains",
    "iter",
    "iter_mut",
    "into_iter",
    "as_ref",
    "as_mut",
    "first",
    "last",
    "get",
    "get_mut",
    "sort",
    "sort_by",
    "sort_by_key",
    "sort_unstable",
    "sort_unstable_by",
    "sort_unstable_by_key",
    "reverse",
    "swap",
    "chunks",
    "windows",
    "to_vec",
];

pub(super) const DEQUE_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "make_contiguous",
    "split_off",
    "capacity",
    "contains",
    "iter",
    "iter_mut",
    "into_iter",
    "get",
    "get_mut",
    "push_back",
    "push_front",
    "pop_back",
    "pop_front",
    "insert",
    "remove",
    "append",
    "clear",
    "truncate",
    "retain",
    "swap",
    "resize",
    "resize_with",
    "reserve",
    "shrink_to_fit",
    "drain",
];

pub(super) const LIST_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "split_off",
    "contains",
    "iter",
    "iter_mut",
    "into_iter",
    "push_back",
    "push_front",
    "pop_back",
    "pop_front",
    "append",
    "clear",
];

pub(super) const HEAP_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "capacity",
    "iter",
    "into_iter",
    "push",
    "pop",
    "append",
    "clear",
    "retain",
    "reserve",
    "shrink_to_fit",
    "drain",
];

pub(super) const ITER_METHODS: &[&str] = &[
    "map",
    "filter",
    "filter_map",
    "flat_map",
    "flatten",
    "enumerate",
    "rev",
    "skip",
    "take",
    "chain",
    "zip",
    "peekable",
    "collect",
    "by_ref",
    "next",
    "nth",
    "find",
    "find_map",
    "inspect",
    "step_by",
    "skip_while",
    "take_while",
    "count",
    "any",
    "all",
    "position",
    "for_each",
    "try_for_each",
    "fold",
    "try_fold",
    "reduce",
    "max",
    "min",
    "max_by",
    "min_by",
    "max_by_key",
    "min_by_key",
    "last",
    "cloned",
    "copied",
];

pub(super) const OPTION_METHODS: &[&str] = &[
    "take_if",
    "is_some",
    "is_none",
    "is_some_and",
    "is_none_or",
    "unwrap",
    "expect",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "map",
    "map_or",
    "map_or_else",
    "and_then",
    "or",
    "xor",
    "or_else",
    "filter",
    "take",
    "replace",
    "insert",
    "get_or_insert",
    "get_or_insert_with",
    "ok_or",
    "ok_or_else",
    "as_ref",
    "as_mut",
    "iter",
    "into_iter",
    "inspect",
];

/// An `Option` of a reference also has `cloned`, `copied` and `as_deref`. On
/// an `Option` of a value, an extension trait may give those names.
pub(super) const OPTION_REF_METHODS: &[&str] = &[
    "take_if",
    "is_some",
    "is_none",
    "is_some_and",
    "is_none_or",
    "unwrap",
    "expect",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "map",
    "map_or",
    "map_or_else",
    "and_then",
    "or",
    "xor",
    "or_else",
    "filter",
    "take",
    "replace",
    "insert",
    "get_or_insert",
    "get_or_insert_with",
    "ok_or",
    "ok_or_else",
    "as_ref",
    "as_mut",
    "iter",
    "into_iter",
    "cloned",
    "copied",
    "as_deref",
    "inspect",
];

pub(super) const RESULT_METHODS: &[&str] = &[
    "is_ok",
    "is_err",
    "is_ok_and",
    "is_err_and",
    "ok",
    "err",
    "map_err",
    "unwrap_err",
    "expect_err",
    "unwrap",
    "expect",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "map",
    "map_or",
    "map_or_else",
    "and_then",
    "or_else",
    "as_ref",
    "as_mut",
    "iter",
    "into_iter",
    "inspect",
    "inspect_err",
];

pub(super) const MAP_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "capacity",
    "contains_key",
    "get",
    "get_mut",
    "insert",
    "remove",
    "keys",
    "values",
    "values_mut",
    "into_keys",
    "into_values",
    "iter",
    "iter_mut",
    "into_iter",
    "clear",
    "retain",
    "drain",
    "reserve",
];

/// `BTreeMap`: no `drain` and no `reserve`.
pub(super) const SORTED_MAP_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "contains_key",
    "get",
    "get_mut",
    "insert",
    "remove",
    "keys",
    "values",
    "values_mut",
    "into_keys",
    "into_values",
    "iter",
    "iter_mut",
    "into_iter",
    "clear",
    "retain",
];

pub(super) const SET_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "capacity",
    "contains",
    "insert",
    "remove",
    "iter",
    "into_iter",
    "clear",
    "retain",
    "drain",
];

/// `BTreeSet`: no `drain`.
pub(super) const SORTED_SET_METHODS: &[&str] = &[
    "len",
    "is_empty",
    "contains",
    "insert",
    "remove",
    "iter",
    "into_iter",
    "clear",
    "retain",
];

pub(super) const TUPLE_METHODS: &[&str] = &[];

/// The methods of each container above that take `self`. Only these are
/// proof of the std method. Rust looks for a `self` method before a `&self`
/// method, and for a `&self` method before a `&mut self` method. So an
/// application trait method `len(self)` on `Vec<PgPostRepository>` runs in
/// place of `Vec::len`. A `self` method cannot be taken over: an inherent
/// method comes before a trait method, and two trait methods with one name
/// do not compile.
pub(super) const CONTAINER_SELF_METHODS: &[&str] = &["into_iter"];

pub(super) const MAP_SELF_METHODS: &[&str] = &["into_iter", "into_keys", "into_values"];

pub(super) const ITER_SELF_METHODS: &[&str] = &[
    "map",
    "filter",
    "filter_map",
    "flat_map",
    "flatten",
    "enumerate",
    "rev",
    "skip",
    "take",
    "chain",
    "zip",
    "peekable",
    "collect",
    "inspect",
    "step_by",
    "skip_while",
    "take_while",
    "count",
    "for_each",
    "fold",
    "reduce",
    "max",
    "min",
    "max_by",
    "min_by",
    "max_by_key",
    "min_by_key",
    "last",
    "cloned",
    "copied",
];

pub(super) const OPTION_SELF_METHODS: &[&str] = &[
    "is_some_and",
    "is_none_or",
    "unwrap",
    "expect",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "map",
    "map_or",
    "map_or_else",
    "and_then",
    "or",
    "xor",
    "or_else",
    "filter",
    "ok_or",
    "ok_or_else",
    "into_iter",
    "inspect",
    "cloned",
    "copied",
];

pub(super) const RESULT_SELF_METHODS: &[&str] = &[
    "is_ok_and",
    "is_err_and",
    "ok",
    "err",
    "map_err",
    "unwrap_err",
    "expect_err",
    "unwrap",
    "expect",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "map",
    "map_or",
    "map_or_else",
    "and_then",
    "or_else",
    "into_iter",
    "inspect",
    "inspect_err",
];
