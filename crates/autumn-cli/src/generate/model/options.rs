//! Model options and the metadata parsed from them.

use super::super::dsl::IdType;
use std::collections::{BTreeMap, BTreeSet};

/// Optional metadata applied to generated model fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelOptions {
    /// Field names that should receive `#[indexed]` and SQL indexes.
    pub indexes: Vec<String>,
    /// Field names that should receive a `CREATE UNIQUE INDEX` (issue
    /// #1032), mirroring `--index`'s ergonomics. Equivalent to marking the
    /// field with the DSL's inline `:unique` modifier — both converge on
    /// [`Field::unique`].
    ///
    /// [`Field::unique`]: super::super::dsl::Field::unique
    pub uniques: Vec<String>,
    /// Validation specs in `field=rule` form.
    pub validations: Vec<String>,
    /// Default specs in `field=value` form.
    pub defaults: Vec<String>,
    /// Emit a `deleted_at: Option<civil::DateTime>` field and a nullable
    /// `deleted_at TIMESTAMP NULL` column for soft-delete support.
    pub soft_delete: bool,
    /// Generate shard-aware handlers (`ShardedDb` instead of `Db`).
    pub sharded: bool,
    /// The field used as the sharding key (validated against model fields).
    /// Defaults to `tenant_id` if present, otherwise `id`.
    pub shard_key: Option<String>,
    /// Primary-key type emitted for the `id` column. Defaults to `BigSerial`
    /// (`BIGSERIAL`/`i64`); set to `Uuid` for non-enumerable identifiers.
    pub id_type: IdType,
    /// Text field names (`String`/`Text`) to make full-text searchable
    /// (issue #1319). Emits a struct-level `#[searchable(language = "english")]`
    /// plus per-field `#[searchable(weight = "…")]`, and a `search_vector`
    /// generated column + GIN index in the migration. Empty by default (the
    /// flag is purely additive; when unset, output is byte-for-byte identical).
    pub searchable: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelMetadata {
    pub(super) indexes: BTreeSet<String>,
    pub(super) validations: BTreeMap<String, Vec<String>>,
    pub(super) defaults: BTreeMap<String, String>,
    /// Full-text search config (issue #1319): the FTS dictionary language and
    /// the ordered `(field, weight)` list. `search_language` is `Some` iff any
    /// field is searchable.
    pub(super) search_language: Option<String>,
    pub(super) searchable: Vec<(String, char)>,
    /// The author model `#[commentable(by = ...)]` should name (issue #1367),
    /// detected from the project by
    /// [`super::super::commentable::detect_author_model`]. `None` emits a bare
    /// `#[commentable]`, which compiles — naming a model that does not exist
    /// would not.
    pub(super) commentable_author: Option<String>,
}

impl ModelMetadata {
    /// Record the author model `#[commentable(by = ...)]` will name.
    pub fn set_commentable_author(&mut self, author: Option<&str>) {
        self.commentable_author = author.map(str::to_owned);
    }

    #[must_use]
    pub fn has_validator_rules(&self) -> bool {
        !self.validations.is_empty()
    }

    /// The FTS dictionary language when the model has searchable fields.
    #[must_use]
    pub fn search_language(&self) -> Option<&str> {
        self.search_language.as_deref()
    }

    /// The ordered `(field, weight)` pairs the `search_vector` column is built
    /// from (issue #1319). Empty when the model is not searchable.
    #[must_use]
    pub fn searchable(&self) -> &[(String, char)] {
        &self.searchable
    }

    #[must_use]
    pub const fn indexes(&self) -> &BTreeSet<String> {
        &self.indexes
    }

    #[must_use]
    pub const fn defaults(&self) -> &BTreeMap<String, String> {
        &self.defaults
    }

    #[must_use]
    pub const fn validations(&self) -> &BTreeMap<String, Vec<String>> {
        &self.validations
    }
}
