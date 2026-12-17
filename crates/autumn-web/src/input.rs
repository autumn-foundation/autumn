//! Who may submit an input type.
//!
//! Each type that [`Valid`](crate::Valid) accepts declares a [`SubmitLevel`]
//! with `#[derive(Input)]` and `#[input(submit = …)]`. `Valid<T>` does not
//! compile when `T` has no declaration. The route macros compare the level
//! with the route guard. A route with a weaker guard does not compile.
//!
//! ```rust,ignore
//! use autumn_web::prelude::*;
//!
//! #[derive(Deserialize, Validate, Input)]
//! #[input(submit = secured("admin"))]
//! pub struct UpdateUserRole {
//!     pub role: String,
//! }
//!
//! #[post("/admin/users/{id}/role")]
//! #[secured("admin")]
//! async fn update_role(Valid(Json(input)): Valid<Json<UpdateUserRole>>) -> &'static str {
//!     "ok"
//! }
//! ```
//!
//! See the [forms guide](https://github.com/autumn-foundation/autumn/blob/trunk/docs/guide/forms.md#who-may-submit-an-input).

use std::fmt;

/// The callers that may submit an input type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitLevel {
    /// Any caller, also a guest.
    Public,
    /// An authenticated caller: a session, or a token on a scopes-only
    /// `#[secured]` route. When `roles` is not empty, the caller must have
    /// one of the roles.
    Secured {
        /// The roles. Empty means any authenticated caller.
        roles: &'static [&'static str],
    },
    /// A caller that the policy for `resource` lets do `action`.
    Authorize {
        /// The policy action, for example `"update"`.
        action: &'static str,
        /// The resource type name, as written.
        resource: &'static str,
    },
    /// The route macro does not check this input. Use it when a guard that
    /// the macro cannot see does the work, for example a tower layer.
    Unchecked {
        /// Which guard does the work.
        reason: &'static str,
    },
}

impl SubmitLevel {
    /// Whether this level skips the route check.
    #[must_use]
    pub const fn is_unchecked(&self) -> bool {
        matches!(self, Self::Unchecked { .. })
    }

    /// The `unchecked` reason, if this level has one.
    #[must_use]
    pub const fn unchecked_reason(&self) -> Option<&'static str> {
        match self {
            Self::Unchecked { reason } => Some(reason),
            _ => None,
        }
    }
}

/// Writes the level in the `#[input(submit = …)]` syntax.
impl fmt::Display for SubmitLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Public => f.write_str("public"),
            Self::Secured { roles: [] } => f.write_str("secured"),
            Self::Secured { roles } => {
                f.write_str("secured(")?;
                write_quoted_list(f, roles)?;
                f.write_str(")")
            }
            Self::Authorize { action, resource } => {
                write!(f, "authorize({action:?}, resource = {resource})")
            }
            Self::Unchecked { .. } => f.write_str("unchecked"),
        }
    }
}

fn write_quoted_list(f: &mut fmt::Formatter<'_>, items: &[&str]) -> fmt::Result {
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{item:?}")?;
    }
    Ok(())
}

/// Declares who may submit a type.
///
/// Derive it with `#[derive(Input)]` and `#[input(submit = …)]`. Write the
/// impl by hand only when you cannot derive it, for example on a `#[model]`
/// write type.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not declare who may submit it",
    label = "no `#[input(submit = …)]` declaration",
    note = "add `#[derive(autumn_web::Input)]` and `#[input(submit = …)]` to the type; \
            the levels are `public`, `secured`, `secured(\"role\", …)`, \
            `authorize(\"action\", resource = Type)` and `unchecked, reason = \"…\"`"
)]
pub trait SubmitAuthority {
    /// The declared level.
    const SUBMIT: SubmitLevel;
}

/// The guard of a route, as the route macro sees it.
///
/// The route macro builds this value. At compile time, it asserts that
/// [`RouteGuard::satisfies`] is `true` for the level of each input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteGuard {
    /// The route requires an authenticated caller (`#[secured]`).
    pub secured: bool,
    /// The roles from `#[secured("role", …)]`. The caller has one of them.
    pub roles: &'static [&'static str],
    /// The `(action, resource)` pairs from `#[authorize]`.
    pub authorize: &'static [(&'static str, &'static str)],
}

impl RouteGuard {
    /// A route with no guard. Anyone can call it.
    pub const OPEN: Self = Self {
        secured: false,
        roles: &[],
        authorize: &[],
    };

    /// Whether every caller that this guard lets through may submit an input
    /// with `level`.
    ///
    /// - `public` and `unchecked`: always.
    /// - `secured`: the route is `#[secured]`.
    /// - `secured(roles)`: the route is `#[secured]` with roles, and each route
    ///   role is in `roles`.
    /// - `authorize(action, resource)`: the route has that `#[authorize]` pair.
    #[must_use]
    pub const fn satisfies(&self, level: &SubmitLevel) -> bool {
        match level {
            SubmitLevel::Public | SubmitLevel::Unchecked { .. } => true,
            SubmitLevel::Secured { roles: [] } => self.secured,
            SubmitLevel::Secured { roles } => {
                self.secured && !self.roles.is_empty() && all_in(self.roles, roles)
            }
            SubmitLevel::Authorize { action, resource } => {
                let mut i = 0;
                while i < self.authorize.len() {
                    let (a, r) = self.authorize[i];
                    if str_eq(a, action) && str_eq(r, resource) {
                        return true;
                    }
                    i += 1;
                }
                false
            }
        }
    }
}

// `str` comparison is not `const`, and `satisfies` runs in a `const` item.

/// Whether two strings are equal byte for byte.
const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether each item of `items` is in `list`.
const fn all_in(items: &[&str], list: &[&str]) -> bool {
    let mut i = 0;
    while i < items.len() {
        let mut found = false;
        let mut j = 0;
        while j < list.len() {
            if str_eq(items[i], list[j]) {
                found = true;
            }
            j += 1;
        }
        if !found {
            return false;
        }
        i += 1;
    }
    true
}

/// The input of a route, for the route listing and `autumn routes audit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputDoc {
    /// The input type, as written in the handler.
    pub type_name: &'static str,
    /// The declared level.
    pub submit: SubmitLevel,
}

/// Support code for the route macros. Not a public API.
#[doc(hidden)]
pub mod __private {
    use core::marker::PhantomData;

    use super::{InputDoc, SubmitAuthority, SubmitLevel};
    use crate::validation::{AsValidatable, Valid};

    /// Finds the level of a handler parameter type.
    ///
    /// The compiler resolves aliases and renamed imports, so the route macro
    /// does not have to read the type name. A `Valid<I>` parameter, also in
    /// an `Option` or a `Result`, gets the level of its inner type. The
    /// inherent `SUBMIT` const applies first. Every other type gets
    /// [`NotAnInput::SUBMIT`], which is `None`.
    pub struct Probe<T: ?Sized>(PhantomData<T>);

    /// The level of a parameter that is not a `Valid<I>` input.
    pub trait NotAnInput {
        /// No level: the route macro does not check this parameter.
        const SUBMIT: Option<SubmitLevel> = None;

        /// Nothing to require.
        fn declared() {}
    }

    impl<T: ?Sized> NotAnInput for Probe<T> {}

    impl<I> Probe<Valid<I>>
    where
        I: AsValidatable,
        I::Inner: SubmitAuthority,
    {
        /// The level of the inner type.
        pub const SUBMIT: Option<SubmitLevel> = Some(<I::Inner as SubmitAuthority>::SUBMIT);
    }

    // The where clause is on the method, so the impl applies to every
    // `Valid<I>`. A call fails with the `SubmitAuthority` diagnostic when the
    // inner type has no declaration.
    impl<I: AsValidatable> Probe<Valid<I>> {
        /// Requires a declaration on the inner type.
        pub const fn declared()
        where
            I::Inner: SubmitAuthority,
        {
        }
    }

    impl<I> Probe<Option<Valid<I>>>
    where
        I: AsValidatable,
        I::Inner: SubmitAuthority,
    {
        /// The level of the inner type.
        pub const SUBMIT: Option<SubmitLevel> = Some(<I::Inner as SubmitAuthority>::SUBMIT);
    }

    impl<I, E> Probe<Result<Valid<I>, E>>
    where
        I: AsValidatable,
        I::Inner: SubmitAuthority,
    {
        /// The level of the inner type.
        pub const SUBMIT: Option<SubmitLevel> = Some(<I::Inner as SubmitAuthority>::SUBMIT);
    }

    /// The input doc of one parameter, or `None` when it is not an input.
    #[must_use]
    pub const fn doc(type_name: &'static str, submit: Option<SubmitLevel>) -> Option<InputDoc> {
        match submit {
            Some(submit) => Some(InputDoc { type_name, submit }),
            None => None,
        }
    }

    /// The number of inputs in `docs`.
    #[must_use]
    pub const fn count(docs: &[Option<InputDoc>]) -> usize {
        let mut n = 0;
        let mut i = 0;
        while i < docs.len() {
            if docs[i].is_some() {
                n += 1;
            }
            i += 1;
        }
        n
    }

    /// The inputs in `docs`, in order. `N` must be [`count`] of `docs`.
    #[must_use]
    pub const fn compact<const N: usize>(docs: &[Option<InputDoc>]) -> [InputDoc; N] {
        let mut out = [InputDoc {
            type_name: "",
            submit: SubmitLevel::Public,
        }; N];
        let mut n = 0;
        let mut i = 0;
        while i < docs.len() {
            if let Some(doc) = docs[i] {
                out[n] = doc;
                n += 1;
            }
            i += 1;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADMIN: SubmitLevel = SubmitLevel::Secured { roles: &["admin"] };
    const ADMIN_OR_EDITOR: SubmitLevel = SubmitLevel::Secured {
        roles: &["admin", "editor"],
    };
    const SIGNED_IN: SubmitLevel = SubmitLevel::Secured { roles: &[] };
    const UPDATE_POST: SubmitLevel = SubmitLevel::Authorize {
        action: "update",
        resource: "Post",
    };
    const UNCHECKED: SubmitLevel = SubmitLevel::Unchecked {
        reason: "a layer checks the token",
    };

    const fn secured(roles: &'static [&'static str]) -> RouteGuard {
        RouteGuard {
            secured: true,
            roles,
            authorize: &[],
        }
    }

    #[test]
    fn an_open_route_accepts_only_public_and_unchecked_inputs() {
        let open = RouteGuard::OPEN;
        assert!(open.satisfies(&SubmitLevel::Public));
        assert!(open.satisfies(&UNCHECKED));
        assert!(!open.satisfies(&SIGNED_IN));
        assert!(!open.satisfies(&ADMIN));
        assert!(!open.satisfies(&UPDATE_POST));
    }

    #[test]
    fn a_secured_route_accepts_public_and_signed_in_inputs() {
        let guard = secured(&[]);
        assert!(guard.satisfies(&SubmitLevel::Public));
        assert!(guard.satisfies(&SIGNED_IN));
        assert!(!guard.satisfies(&ADMIN), "no role on the route");
    }

    #[test]
    fn a_role_route_accepts_an_input_that_lists_each_route_role() {
        assert!(secured(&["admin"]).satisfies(&ADMIN));
        assert!(secured(&["admin"]).satisfies(&ADMIN_OR_EDITOR));
        assert!(secured(&["admin"]).satisfies(&SIGNED_IN));
        assert!(secured(&["editor", "admin"]).satisfies(&ADMIN_OR_EDITOR));
    }

    #[test]
    fn a_role_route_refuses_an_input_that_misses_a_route_role() {
        // The route lets a guest role in, and the input does not allow it.
        assert!(!secured(&["admin", "guest"]).satisfies(&ADMIN));
        assert!(!secured(&["editor"]).satisfies(&ADMIN));
    }

    #[test]
    fn an_authorize_input_needs_the_same_pair_on_the_route() {
        let guard = RouteGuard {
            secured: false,
            roles: &[],
            authorize: &[("show", "Post"), ("update", "Post")],
        };
        assert!(guard.satisfies(&UPDATE_POST));
        assert!(
            !guard.satisfies(&SIGNED_IN),
            "authorize does not prove sign-in"
        );
        let wrong_action = RouteGuard {
            authorize: &[("delete", "Post")],
            ..guard
        };
        assert!(!wrong_action.satisfies(&UPDATE_POST));
        let wrong_resource = RouteGuard {
            authorize: &[("update", "Comment")],
            ..guard
        };
        assert!(!wrong_resource.satisfies(&UPDATE_POST));
        assert!(!secured(&["admin"]).satisfies(&UPDATE_POST));
    }

    #[test]
    fn satisfies_runs_in_a_const_context() {
        const OK: bool = RouteGuard {
            secured: true,
            roles: &["admin"],
            authorize: &[],
        }
        .satisfies(&ADMIN);
        const _: () = assert!(OK);
    }

    #[test]
    fn display_uses_the_attribute_syntax() {
        assert_eq!(SubmitLevel::Public.to_string(), "public");
        assert_eq!(SIGNED_IN.to_string(), "secured");
        assert_eq!(ADMIN_OR_EDITOR.to_string(), r#"secured("admin", "editor")"#);
        assert_eq!(
            UPDATE_POST.to_string(),
            r#"authorize("update", resource = Post)"#
        );
        assert_eq!(UNCHECKED.to_string(), "unchecked");
    }

    #[test]
    fn only_unchecked_has_a_reason() {
        assert!(UNCHECKED.is_unchecked());
        assert_eq!(
            UNCHECKED.unchecked_reason(),
            Some("a layer checks the token")
        );
        assert!(!ADMIN.is_unchecked());
        assert_eq!(SubmitLevel::Public.unchecked_reason(), None);
    }

    mod probe {
        use super::super::__private::{NotAnInput as _, Probe, compact, count, doc};
        use super::super::{InputDoc, SubmitAuthority, SubmitLevel};
        use crate::validation::Valid;

        struct Admin;
        impl SubmitAuthority for Admin {
            const SUBMIT: SubmitLevel = SubmitLevel::Secured { roles: &["admin"] };
        }
        struct Plain;
        type AdminJson = Valid<axum::Json<Admin>>;
        use crate::validation::Valid as Checked;

        const ADMIN: Option<SubmitLevel> = Some(SubmitLevel::Secured { roles: &["admin"] });

        #[test]
        fn a_valid_parameter_has_the_level_of_its_inner_type() {
            assert_eq!(<Probe<Valid<axum::Json<Admin>>>>::SUBMIT, ADMIN);
            assert_eq!(<Probe<Valid<axum::extract::Query<Admin>>>>::SUBMIT, ADMIN);
        }

        #[test]
        fn an_alias_or_a_renamed_import_has_the_same_level() {
            assert_eq!(<Probe<AdminJson>>::SUBMIT, ADMIN);
            assert_eq!(<Probe<Checked<axum::Json<Admin>>>>::SUBMIT, ADMIN);
        }

        #[test]
        fn an_optional_or_fallible_input_has_the_level() {
            assert_eq!(<Probe<Option<AdminJson>>>::SUBMIT, ADMIN);
            assert_eq!(<Probe<Result<AdminJson, String>>>::SUBMIT, ADMIN);
        }

        #[test]
        fn other_parameters_have_no_level() {
            assert_eq!(<Probe<axum::Json<Admin>>>::SUBMIT, None);
            assert_eq!(<Probe<String>>::SUBMIT, None);
            assert_eq!(<Probe<Plain>>::SUBMIT, None);
        }

        #[test]
        fn an_undeclared_input_falls_back_to_no_level() {
            // The bound on `Valid<T>` reports the missing declaration.
            assert_eq!(<Probe<Valid<axum::Json<Plain>>>>::SUBMIT, None);
        }

        #[test]
        fn declared_resolves_for_inputs_and_other_types() {
            <Probe<AdminJson>>::declared();
            <Probe<String>>::declared();
            <Probe<axum::Json<Plain>>>::declared();
        }

        #[test]
        fn compact_keeps_the_inputs_in_order() {
            const ALL: &[Option<InputDoc>] = &[
                doc("A", <Probe<AdminJson>>::SUBMIT),
                doc("String", <Probe<String>>::SUBMIT),
                doc("B", Some(SubmitLevel::Public)),
            ];
            const N: usize = count(ALL);
            const OUT: [InputDoc; N] = compact::<N>(ALL);
            assert_eq!(N, 2);
            assert_eq!(OUT[0].type_name, "A");
            assert_eq!(OUT[1].submit, SubmitLevel::Public);
        }
    }
}
