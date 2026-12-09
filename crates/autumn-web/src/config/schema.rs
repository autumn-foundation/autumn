//! The schema deserializer that walks every config key.

use serde::de::{self, Visitor};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use super::value_de;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AnyProbe {
    Str,
    Map,
    Seq,
}

#[derive(Clone)]
pub struct SchemaDeserializer {
    /// The dotted path of the value being walked (`"server.port"`), the
    /// form every lookup and record uses. Empty at the root.
    pub(super) path: String,
    pub(super) schema: Arc<Mutex<HashMap<String, HashSet<String>>>>,
    /// Per-path override for what `deserialize_any` feeds. Absent = `Str`.
    /// A path is escalated (Str→Map→Seq) across walk passes when its visitor
    /// rejects the current probe (e.g. `jobs.queues`'s seq/map-only visitor
    /// rejects the scalar `"0"`). See `get_schema_keys`.
    pub(super) any_probe: Arc<Mutex<HashMap<String, AnyProbe>>>,
    /// Paths whose `deserialize_any` probe was rejected during the current pass.
    pub(super) rejected: Arc<Mutex<Vec<String>>>,
}

impl Default for SchemaDeserializer {
    fn default() -> Self {
        Self::new()
    }
}

impl SchemaDeserializer {
    #[must_use]
    pub fn new() -> Self {
        Self {
            path: String::new(),
            schema: Arc::new(Mutex::new(HashMap::new())),
            any_probe: Arc::new(Mutex::new(HashMap::new())),
            rejected: Arc::new(Mutex::new(Vec::new())),
        }
    }

    #[must_use]
    pub fn into_schema(self) -> HashMap<String, HashSet<String>> {
        // The last handle takes the map; a walk still sharing it gets a copy.
        match Arc::try_unwrap(self.schema) {
            Ok(schema) => schema
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Err(shared) => shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        }
    }
}

/// Each method runs the schema walk of [`value_de::ConfigDe`]. The walk
/// lives there, so the config types compile one walk, not two.
macro_rules! schema_walk {
    ($($method:ident($($arg:ident: $ty:ty),*);)*) => {$(
        fn $method<V: Visitor<'de>>(
            self,
            $($arg: $ty,)*
            visitor: V,
        ) -> Result<V::Value, Self::Error> {
            de::Deserializer::$method(value_de::ConfigDe::Schema(self), $($arg,)* visitor)
                .map_err(value_de::Error::into_value_error)
        }
    )*};
}

impl<'de> de::Deserializer<'de> for SchemaDeserializer {
    type Error = serde::de::value::Error;

    schema_walk! {
        deserialize_any();
        deserialize_bool();
        deserialize_i8();
        deserialize_i16();
        deserialize_i32();
        deserialize_i64();
        deserialize_i128();
        deserialize_u8();
        deserialize_u16();
        deserialize_u32();
        deserialize_u64();
        deserialize_u128();
        deserialize_f32();
        deserialize_f64();
        deserialize_char();
        deserialize_str();
        deserialize_string();
        deserialize_bytes();
        deserialize_byte_buf();
        deserialize_option();
        deserialize_unit();
        deserialize_unit_struct(name: &'static str);
        deserialize_newtype_struct(name: &'static str);
        deserialize_seq();
        deserialize_tuple(len: usize);
        deserialize_tuple_struct(name: &'static str, len: usize);
        deserialize_map();
        deserialize_struct(name: &'static str, fields: &'static [&'static str]);
        deserialize_enum(name: &'static str, variants: &'static [&'static str]);
        deserialize_identifier();
        deserialize_ignored_any();
    }
}
