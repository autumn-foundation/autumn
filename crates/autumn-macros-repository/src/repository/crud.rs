//! Choose the hooked or plain CRUD emitters.

use proc_macro2::TokenStream;
use quote::quote;
use syn::Ident;

use super::config::RepoConfig;
use super::dependent::DependentCascade;
use super::hooked::emit_crud_bodies_hooked;
use super::plain::emit_crud_bodies_plain;

pub(super) struct CrudBodies {
    pub(super) struct_fields: TokenStream,
    pub(super) clone_impl: TokenStream,
    pub(super) extractor_init: TokenStream,
    pub(super) save_body: TokenStream,
    pub(super) update_body: TokenStream,
    pub(super) delete_body: TokenStream,
    pub(super) hook_support_methods: TokenStream,
    pub(super) hook_inventory_registration: TokenStream,
    pub(super) save_many_body: TokenStream,
    pub(super) save_many_skip_invalid_body: TokenStream,
    pub(super) update_many_body: TokenStream,
    pub(super) delete_many_body: TokenStream,
    pub(super) upsert_many_body: TokenStream,
}

/// What `emit_crud_bodies` needs beyond [`RepoConfig`].
///
/// The list is long because the CRUD bodies are where every other fragment
/// lands: the counter-cache tokens, the generated struct's optional fields and
/// the dependent cascade all splice into one of the seven write paths.
#[allow(clippy::struct_field_names)]
pub(super) struct CrudBodiesInputs<'a> {
    /// The generated `Pg{Trait}` struct these bodies hang off.
    pub(super) pg_name: &'a Ident,
    /// The soft-delete `WHERE deleted_at IS NULL` fragment, or nothing.
    pub(super) sd_filter: &'a TokenStream,
    /// Snapshots the replica-vs-primary read decision once per extraction.
    pub(super) read_route_init: &'a TokenStream,
    /// Validation spliced ahead of one loaded insert row.
    pub(super) validate_row_result: &'a TokenStream,
    /// Validation spliced ahead of one item of a bulk insert.
    pub(super) validate_item_result: &'a TokenStream,
    /// The `dependent(...)` cascade arms these bodies splice in.
    pub(super) cascade: &'a DependentCascade,
    /// Counter-cache token: `has`.
    pub(super) cc_has: &'a TokenStream,
    /// Counter-cache token: `serialize`.
    pub(super) cc_serialize: &'a TokenStream,
    /// Counter-cache token: `capture`.
    pub(super) cc_capture: &'a TokenStream,
    /// Counter-cache token: `capture many`.
    pub(super) cc_capture_many: &'a TokenStream,
    /// Counter-cache token: `after insert`.
    pub(super) cc_after_insert: &'a TokenStream,
    /// Counter-cache token: `after insert chunk`.
    pub(super) cc_after_insert_chunk: &'a TokenStream,
    /// Counter-cache token: `after update`.
    pub(super) cc_after_update: &'a TokenStream,
    /// Counter-cache token: `after update chunk`.
    pub(super) cc_after_update_chunk: &'a TokenStream,
    /// Counter-cache token: `after upsert chunk`.
    pub(super) cc_after_upsert_chunk: &'a TokenStream,
    /// Counter-cache token: `before delete`.
    pub(super) cc_before_delete: &'a TokenStream,
    /// Counter-cache token: `before delete chunk`.
    pub(super) cc_before_delete_chunk: &'a TokenStream,
    /// Generated-struct fragment: `tenant struct field`.
    pub(super) tenant_struct_field: &'a TokenStream,
    /// Generated-struct fragment: `tenant clone field`.
    pub(super) tenant_clone_field: &'a TokenStream,
    /// Generated-struct fragment: `tenant init field`.
    pub(super) tenant_init_field: &'a TokenStream,
    /// Generated-struct fragment: `shards struct field`.
    pub(super) shards_struct_field: &'a TokenStream,
    /// Generated-struct fragment: `shards clone field`.
    pub(super) shards_clone_field: &'a TokenStream,
    /// Generated-struct fragment: `shards none field`.
    pub(super) shards_none_field: &'a TokenStream,
    /// Generated-struct fragment: `bcast struct field`.
    pub(super) bcast_struct_field: &'a TokenStream,
    /// Generated-struct fragment: `bcast clone field`.
    pub(super) bcast_clone_field: &'a TokenStream,
    /// Generated-struct fragment: `bcast field some state`.
    pub(super) bcast_field_some_state: &'a TokenStream,
}

/// Emit the generated struct, its extractor and the CRUD method bodies.
///
/// `Err` carries the `compile_error!` a bad `broadcast_topic` produces, which
/// `repository_macro` returns as its whole expansion, exactly as it did when
/// this code was inline.
///
/// This is the database surface itself, and it forks whole on whether the
/// repository declares `hooks = ...`: the two arms emit the same thirteen
/// fragments from different scaffolding.
// The same grandfathered allows `repository_macro` carries: this body was
// lifted out of it verbatim, so the lint surface moved with the code.
#[allow(
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::large_stack_frames,
    clippy::cognitive_complexity
)]
pub(super) fn emit_crud_bodies(
    config: &RepoConfig,
    inputs: &CrudBodiesInputs<'_>,
) -> Result<CrudBodies, TokenStream> {
    if let Some(ref hooks_ident) = config.hooks_type {
        emit_crud_bodies_hooked(config, inputs, hooks_ident)
    } else {
        Ok(emit_crud_bodies_plain(config, inputs))
    }
}

/// Wrap a counter-cache mutation in `maybe_immediate_transaction`.
///
/// `cc_has` is the const that says whether this repository maintains any
/// counter cache; when it is false the wrapper degrades to a plain call.
pub(super) fn cc_transaction_wrap(
    cc_has: &TokenStream,
    ret_ty: &TokenStream,
    body: &TokenStream,
) -> TokenStream {
    quote! {
        {
            #[allow(unused_imports)]
            use ::autumn_web::reexports::diesel_async::AsyncConnection;
            #[allow(unused_imports)]
            use ::autumn_web::reexports::scoped_futures::ScopedFutureExt as _;
            ::autumn_web::__private::maybe_immediate_transaction::<
                #ret_ty, ::autumn_web::AutumnError, _,
            >(&mut *conn, #cc_has, |conn| async move { #body }.scope_boxed())
            .await
        }
    }
}
