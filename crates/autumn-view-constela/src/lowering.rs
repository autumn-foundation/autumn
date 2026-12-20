//! The lowering's settings: the allowlist, the app's hosts, the key prefix,
//! and whether the result must be portable.

use std::collections::BTreeMap;
use std::fmt;

use autumn_view::{Action, Key, KeyError, View};
use autumn_web::constela::EvaluatedUi;

use crate::allow::Allowlist;
use crate::error::{ConfigError, LowerError};
use crate::host::{Host, HostError, HostName};

/// The key prefix a [`Lowering`] starts with.
const DEFAULT_PREFIX: &str = "gen";

/// The longest key prefix, in bytes. A list key is the prefix, a `-` and the
/// document's key, and must fit autumn-view's 64-byte key.
pub const MAX_PREFIX: usize = 16;

/// An app host: a closure from the marked element to a view.
pub type Render<'a> = Box<dyn Fn(Host<'_>) -> Result<View, HostError> + 'a>;

/// How to lower a document: the actions it may offer, the hosts it may name,
/// and the rules for keys and portability.
///
/// Build one per request, so a host closure can borrow request data. The
/// allowlist it borrows is built once, at startup.
///
/// ```
/// # use autumn_view::{Action, ActionError, ActionRef, View, muted};
/// # use autumn_view_constela::{Allowlist, Lowering};
/// # enum Todo {}
/// # impl Action for Todo {
/// #     fn to_ref(&self) -> ActionRef { match *self {} }
/// #     fn from_ref(a: &ActionRef) -> Result<Self, ActionError> { Err(ActionError::unknown(a)) }
/// # }
/// let open = 3;
/// let actions = Allowlist::<Todo>::new();
/// let lowering = Lowering::new(&actions)
///     .host("open-count", |_| Ok(muted(format!("{open} open"))))?
///     .key_prefix("todo")?;
/// # Ok::<(), autumn_view_constela::ConfigError>(())
/// ```
pub struct Lowering<'a, A> {
    pub(crate) actions: &'a Allowlist<A>,
    pub(crate) hosts: BTreeMap<HostName, Render<'a>>,
    pub(crate) key_prefix: String,
    pub(crate) portable: bool,
}

impl<A> fmt::Debug for Lowering<'_, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lowering")
            .field("actions", &self.actions)
            .field(
                "hosts",
                &self.hosts.keys().map(HostName::as_str).collect::<Vec<_>>(),
            )
            .field("key_prefix", &self.key_prefix)
            .field("portable", &self.portable)
            .finish()
    }
}

impl<'a, A: Action> Lowering<'a, A> {
    /// A lowering with no app hosts, the key prefix `gen`, and generic
    /// markup allowed as web-only `Raw`.
    #[must_use]
    pub fn new(actions: &'a Allowlist<A>) -> Self {
        Self {
            actions,
            hosts: BTreeMap::new(),
            key_prefix: DEFAULT_PREFIX.to_owned(),
            portable: false,
        }
    }

    /// Register an app host: an element marked `data-view="<name>"` lowers to
    /// what `render` returns. The view `render` returns is the app's own and
    /// passes through as written.
    ///
    /// # Errors
    ///
    /// [`ConfigError::BadHostName`] when `name` is not 1 to 64 bytes of
    /// `a-z`, `0-9` and `-`; [`ConfigError::ReservedHost`] when it is built in
    /// or reserved; [`ConfigError::DuplicateHost`] when it is registered
    /// already.
    pub fn host(
        mut self,
        name: &str,
        render: impl Fn(Host<'_>) -> Result<View, HostError> + 'a,
    ) -> Result<Self, ConfigError> {
        let name = HostName::new(name)?;
        if self.hosts.contains_key(&name) {
            return Err(ConfigError::DuplicateHost(name.as_str().to_owned()));
        }
        self.hosts.insert(name, Box::new(render));
        Ok(self)
    }

    /// The prefix of every list key the document supplies: a list keyed
    /// `tasks` becomes `<prefix>-tasks`, so a generated list cannot take the
    /// key of one the app renders on the same page.
    ///
    /// # Errors
    ///
    /// [`ConfigError::BadPrefix`] when `prefix` is not a key of at most 16
    /// bytes.
    pub fn key_prefix(mut self, prefix: &str) -> Result<Self, ConfigError> {
        if prefix.len() > MAX_PREFIX {
            return Err(ConfigError::BadPrefix(KeyError::TooLong(prefix.len())));
        }
        self.key_prefix = Key::new(prefix).map_err(ConfigError::BadPrefix)?.into();
        Ok(self)
    }

    /// Refuse generic markup: any part of the document that would lower to
    /// `View::Raw` is a `view.web_only` fault, so the result draws on every
    /// renderer.
    #[must_use]
    pub const fn require_portable(mut self) -> Self {
        self.portable = true;
        self
    }

    /// Lower an evaluated document. See [`crate::lower`].
    ///
    /// # Errors
    ///
    /// As [`crate::lower`].
    pub fn lower(&self, ui: &EvaluatedUi) -> Result<View, LowerError> {
        crate::walk::lower(ui, self)
    }
}
