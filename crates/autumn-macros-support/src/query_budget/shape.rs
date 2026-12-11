//! Value shapes and type inference.

use syn::Type;
use syn::visit::Visit;

use super::env::Kind;
use super::std_paths::std_prefix;
use super::surface::{
    ARRAY_METHODS, BOOL_METHODS, CONTAINER_SELF_METHODS, DEQUE_METHODS, ELEMENT_METHODS,
    HANDLE_TYPES, HEAP_METHODS, ITER_METHODS, ITER_SELF_METHODS, LIST_METHODS, MAP_METHODS,
    MAP_SELF_METHODS, OPTION_METHODS, OPTION_REF_METHODS, OPTION_SELF_METHODS, RESULT_METHODS,
    RESULT_SELF_METHODS, SET_METHODS, SLICE_METHODS, SMART_POINTERS, SORTED_MAP_METHODS,
    SORTED_SET_METHODS, TUPLE_METHODS, VEC_METHODS,
};
use super::types::{generic_types, type_is_handle_part, type_kind};

/// The kind of standard container a carrier is. A method is known only if
/// this container has it: an extension trait may add a method with a standard
/// name (`ok()` on a `Vec`) that queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shape {
    /// A `bool`: `then` gives an `Option`.
    Bool,
    /// A database connection (`Db`, `PgConnection`): a transaction on it
    /// runs its callback once.
    Db,
    Vec,
    Array,
    Slice,
    /// `VecDeque`.
    Deque,
    /// `LinkedList`.
    List,
    /// `BinaryHeap`.
    Heap,
    /// An iterator over parts.
    Iter,
    /// An iterator over references to parts: `repos.iter()`.
    IterRef,
    Opt,
    /// An `Option` of a reference: `repos.first()`.
    OptRef,
    Res,
    /// `HashMap` or `IndexMap`.
    Map,
    /// `BTreeMap`.
    SortedMap,
    /// `HashSet` or `IndexSet`.
    Set,
    /// `BTreeSet`.
    SortedSet,
    Tuple,
}

impl Shape {
    /// The methods this container has.
    pub(super) const fn methods(self) -> &'static [&'static str] {
        match self {
            Self::Bool => BOOL_METHODS,
            Self::Db => &[],
            Self::Vec => VEC_METHODS,
            Self::Array => ARRAY_METHODS,
            Self::Slice => SLICE_METHODS,
            Self::Deque => DEQUE_METHODS,
            Self::List => LIST_METHODS,
            Self::Heap => HEAP_METHODS,
            Self::Iter | Self::IterRef => ITER_METHODS,
            Self::Opt => OPTION_METHODS,
            Self::OptRef => OPTION_REF_METHODS,
            Self::Res => RESULT_METHODS,
            Self::Map => MAP_METHODS,
            Self::SortedMap => SORTED_MAP_METHODS,
            Self::Set => SET_METHODS,
            Self::SortedSet => SORTED_SET_METHODS,
            Self::Tuple => TUPLE_METHODS,
        }
    }

    pub(super) fn has(self, method: &str) -> bool {
        self.methods().contains(&method)
    }

    /// Does this container's own `method` take `self`? See
    /// [`CONTAINER_SELF_METHODS`].
    pub(super) fn takes_self(self, method: &str) -> bool {
        let methods = match self {
            Self::Bool => BOOL_METHODS,
            Self::Db | Self::Tuple => &[],
            Self::Vec
            | Self::Array
            | Self::Slice
            | Self::Deque
            | Self::List
            | Self::Heap
            | Self::Set
            | Self::SortedSet => CONTAINER_SELF_METHODS,
            Self::Map | Self::SortedMap => MAP_SELF_METHODS,
            Self::Iter | Self::IterRef => ITER_SELF_METHODS,
            Self::Opt | Self::OptRef => OPTION_SELF_METHODS,
            Self::Res => RESULT_SELF_METHODS,
        };
        methods.contains(&method)
    }

    /// Does `method` give a plain value here, where on an `Option` it gives
    /// the part? `Vec::insert` gives `()`, `HashSet::remove` gives `bool`.
    pub(super) fn scalar_result(self, method: &str) -> bool {
        match method {
            "insert" => !matches!(self, Self::Opt | Self::OptRef | Self::Map | Self::SortedMap),
            "remove" => matches!(self, Self::Set | Self::SortedSet),
            _ => false,
        }
    }

    /// Does `method` give an `Option` of a part here, where on a `Vec` it
    /// gives the part? `VecDeque::remove`, `HashMap::insert`.
    pub(super) fn option_of_part(self, method: &str) -> bool {
        match method {
            "remove" => matches!(self, Self::Deque | Self::Map | Self::SortedMap),
            "insert" => matches!(self, Self::Map | Self::SortedMap),
            _ => false,
        }
    }

    /// The shape of what `method` returns, when it returns a carrier.
    pub(super) fn after(self, method: &str) -> Option<Self> {
        if self == Self::Bool {
            return matches!(method, "then" | "then_some").then_some(Self::Opt);
        }
        // What gives references, and what gives values.
        let by_ref = matches!(self, Self::IterRef | Self::OptRef)
            || !matches!(self, Self::Iter | Self::Opt | Self::Res);
        match method {
            "iter" | "iter_mut" | "keys" | "values" | "values_mut" | "chunks" | "windows" => {
                Some(Self::IterRef)
            }
            "into_iter" if self == Self::IterRef => Some(Self::IterRef),
            "into_iter" | "drain" | "into_keys" | "into_values" => Some(Self::Iter),
            // An `Option` of a reference: an element in place.
            "first" | "last" | "get" | "get_mut" | "next" | "nth" | "find" | "max" | "min"
            | "max_by" | "min_by" | "max_by_key" | "min_by_key" | "reduce"
                if by_ref && self != Self::OptRef =>
            {
                Some(Self::OptRef)
            }
            "as_ref" | "as_mut" if matches!(self, Self::Opt | Self::OptRef) => Some(Self::OptRef),
            "first" | "last" | "get" | "get_mut" | "pop" | "pop_back" | "pop_front" | "next"
            | "nth" | "find" | "find_map" | "ok" | "err" | "max" | "min" | "max_by" | "min_by"
            | "max_by_key" | "min_by_key" | "reduce" => Some(Self::Opt),
            // The items are no longer references.
            "map" | "cloned" | "copied" | "enumerate" | "zip" | "filter_map" | "flat_map" => {
                match self {
                    Self::IterRef => Some(Self::Iter),
                    Self::OptRef => Some(Self::Opt),
                    other => Some(other),
                }
            }
            "ok_or" | "ok_or_else" => Some(Self::Res),
            _ if self.option_of_part(method) => Some(Self::Opt),
            // A part has its own shape: `slot.insert(repo)`, `maybe.unwrap()`.
            _ if ELEMENT_METHODS.contains(&method) => None,
            "to_vec" => Some(Self::Vec),
            "as_slice" | "as_mut_slice" | "make_contiguous" => Some(Self::Slice),
            "collect" => None,
            _ => Some(self),
        }
    }
}

/// Does `ty` leave a part to inference (`_`)?
pub(super) fn type_infers(ty: &Type) -> bool {
    struct Infers(bool);
    impl<'a> Visit<'a> for Infers {
        fn visit_type_infer(&mut self, _: &'a syn::TypeInfer) {
            self.0 = true;
        }
    }
    let mut infers = Infers(false);
    infers.visit_type(ty);
    infers.0
}

/// What each side of a `Result` type holds, as the parts `Ok` and `Err`.
/// `None` when a side is left to inference: `Result<_, ()>`.
pub(super) fn result_sides(ty: &Type) -> Option<Vec<(String, Kind)>> {
    let Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    // `custom::Result<T, E>` may define its own variants. A `Result<T>`
    // alias hides its error type.
    if segment.ident != "Result"
        || path.qself.is_some()
        || !std_prefix(&path.path)
        || generic_types(segment).count() != 2
        || generic_types(segment).any(type_infers)
    {
        return None;
    }
    let side = |t: Option<&Type>| match t {
        Some(t) if type_is_handle_part(t) => Kind::Handle,
        Some(t) => type_kind(t),
        None => Kind::Plain,
    };
    let mut args = generic_types(segment);
    let ok = side(args.next());
    let err = side(args.next());
    Some(vec![("Ok".to_string(), ok), ("Err".to_string(), err)])
}

/// The side of a `Result` that callback `arg` of `method` takes: `map_err`
/// takes the error, `map` the value. `None` when not known.
pub(super) fn callback_side(method: &str, arg: usize, args: usize) -> Option<&'static str> {
    match method {
        "map_err" | "or_else" | "unwrap_or_else" | "is_err_and" | "inspect_err" => Some("Err"),
        "map" | "and_then" | "is_ok_and" | "inspect" | "map_or" => Some("Ok"),
        // `map_or_else(default, f)`: the default takes the error.
        "map_or_else" => Some(if arg + 1 == args { "Ok" } else { "Err" }),
        _ => None,
    }
}

/// The shape of the standard container type `name`.
pub(super) fn shape_named(name: &str) -> Option<Shape> {
    match name {
        "bool" => Some(Shape::Bool),
        "Vec" => Some(Shape::Vec),
        "VecDeque" => Some(Shape::Deque),
        "LinkedList" => Some(Shape::List),
        "BinaryHeap" => Some(Shape::Heap),
        "Option" => Some(Shape::Opt),
        "Result" => Some(Shape::Res),
        "HashMap" | "IndexMap" => Some(Shape::Map),
        "BTreeMap" => Some(Shape::SortedMap),
        "HashSet" | "IndexSet" => Some(Shape::Set),
        "BTreeSet" => Some(Shape::SortedSet),
        _ => None,
    }
}

/// The container shape a type names, when it names one.
pub(super) fn type_shape(ty: &Type) -> Option<Shape> {
    match ty {
        Type::Reference(r) => type_shape(&r.elem),
        Type::Paren(p) => type_shape(&p.elem),
        Type::Group(g) => type_shape(&g.elem),
        Type::Array(_) => Some(Shape::Array),
        Type::Slice(_) => Some(Shape::Slice),
        Type::Tuple(_) => Some(Shape::Tuple),
        // `impl AsyncConnection`, `&mut dyn AsyncConnection`: a connection.
        Type::ImplTrait(syn::TypeImplTrait { bounds, .. })
        | Type::TraitObject(syn::TypeTraitObject { bounds, .. }) => bounds
            .iter()
            .any(|bound| {
                matches!(bound, syn::TypeParamBound::Trait(t) if t.path.segments.last().is_some_and(|s| {
                    let name = s.ident.to_string();
                    HANDLE_TYPES.contains(&name.as_str()) && name != "LazyDb"
                }))
            })
            .then_some(Shape::Db),
        Type::Path(path) => {
            let segment = path.path.segments.last()?;
            let std = path.qself.is_none() && std_prefix(&path.path);
            match segment.ident.to_string().as_str() {
                // A connection: not the name suffix, which a user type may have.
                name if HANDLE_TYPES.contains(&name) && name != "LazyDb" => Some(Shape::Db),
                // `custom::Vec<T>` is a user type with its own methods.
                _ if !std => None,
                name if SMART_POINTERS.contains(&name) => {
                    generic_types(segment).next().and_then(type_shape)
                }
                // `Option<&T>`.
                "Option" if matches!(generic_types(segment).next(), Some(Type::Reference(_))) => {
                    Some(Shape::OptRef)
                }
                name => shape_named(name),
            }
        }
        _ => None,
    }
}

/// The shape of a part of the wrapper type `ty`: `Db` for `Option<Db>`.
pub(super) fn type_inner_shape(ty: &Type) -> Option<Shape> {
    match ty {
        Type::Reference(r) => type_inner_shape(&r.elem),
        Type::Paren(p) => type_inner_shape(&p.elem),
        Type::Group(g) => type_inner_shape(&g.elem),
        Type::Path(path) => {
            let segment = path.path.segments.last()?;
            let first = generic_types(segment).next()?;
            if SMART_POINTERS.contains(&segment.ident.to_string().as_str()) {
                type_inner_shape(first)
            } else {
                type_shape(first)
            }
        }
        _ => None,
    }
}
