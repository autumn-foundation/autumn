//! Emit the scoped query builder of the generated repository: `query()`
//! and the `ScopedQuerySource` impl behind it.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

use super::config::RepoConfig;

/// The scoped query builder items of one repository.
pub(super) struct ScopedQueryItems {
    /// The inherent `query()` method on the generated struct.
    pub(super) query_method: TokenStream,
    /// The `ScopedQuerySource` impl, and `SoftDeleteScoped` when the
    /// repository is `soft_delete`.
    pub(super) source_impls: TokenStream,
}

/// Emit `query()` and the `ScopedQuerySource` impl.
///
/// The base query applies the same scope as `find_all`: the tenant
/// predicate unless `across_tenants()`, and the soft-delete filter unless
/// the builder asks for deleted rows. The load uses the read route.
pub(super) fn emit_scoped_query(config: &RepoConfig, pg_name: &Ident) -> ScopedQueryItems {
    let model_name = &config.model_name;
    let table_ident = format_ident!("{}", config.table_name);

    let query_method = quote! {
        /// Start a [`ScopedQuery`](::autumn_web::repository::ScopedQuery)
        /// that keeps this repository's scope.
        pub fn query(&self) -> ::autumn_web::repository::ScopedQuery<'_, Self> {
            ::autumn_web::repository::ScopedQuery::new(self)
        }
    };

    // A sharded, tenant-scoped repository under `across_tenants()` holds rows
    // on more than one shard. The builder runs on one connection, so it
    // refuses the query, like the grouped aggregates do.
    let cross_shard_guard = if config.sharded && config.tenant_scoped {
        quote! {
            if self.across_tenants {
                return ::core::result::Result::Err(
                    ::autumn_web::AutumnError::bad_request_msg(
                        "cross-shard scoped queries are not supported: \
                         across_tenants() on a sharded repository holds rows on \
                         more than one shard; scope the query to a tenant, or \
                         use raw Diesel on each shard"
                    )
                );
            }
        }
    } else {
        quote! {}
    };

    let tenant_filter = if config.tenant_scoped {
        quote! {
            if !self.across_tenants {
                let __tenant = ::autumn_web::__private::current_tenant_string()
                    .ok_or_else(|| ::autumn_web::AutumnError::internal_server_error_msg(
                        "Query scoped to tenant, but no tenant context was established"
                    ))?;
                __query = __query.filter(#table_ident::tenant_id.eq(__tenant));
            }
        }
    } else {
        quote! {}
    };

    let soft_delete_filter = if config.soft_delete {
        quote! {
            if !include_deleted {
                __query = __query.filter(#table_ident::deleted_at.is_null());
            }
        }
    } else {
        quote! {
            let _ = include_deleted;
        }
    };

    let soft_delete_marker = if config.soft_delete {
        quote! {
            impl ::autumn_web::repository::SoftDeleteScoped for #pg_name {}
        }
    } else {
        quote! {}
    };

    let source_impls = quote! {
        impl ::autumn_web::repository::ScopedQuerySource for #pg_name {
            type Model = #model_name;

            type Query<'q> = ::autumn_web::repository::ScopedBoxedQuery<'q, #table_ident::table, #model_name>
            where
                Self: 'q;

            fn __autumn_scoped_base(
                &self,
                include_deleted: bool,
            ) -> ::autumn_web::AutumnResult<Self::Query<'_>> {
                use ::autumn_web::reexports::diesel::prelude::*;
                #cross_shard_guard
                let mut __query = #table_ident::table
                    .select(#model_name::as_select())
                    .into_boxed::<::autumn_web::RuntimeBackend>();
                #tenant_filter
                #soft_delete_filter
                ::core::result::Result::Ok(__query)
            }

            fn __autumn_scoped_load<'q>(
                &'q self,
                query: Self::Query<'q>,
            ) -> ::autumn_web::repository::ScopedLoad<'q, #model_name> {
                ::std::boxed::Box::pin(async move {
                    use ::autumn_web::reexports::diesel_async::RunQueryDsl;
                    let mut conn = self.__autumn_acquire_read_conn().await?;
                    query
                        .load::<#model_name>(&mut conn)
                        .await
                        .map_err(::autumn_web::AutumnError::from)
                })
            }
        }

        #soft_delete_marker
    };

    ScopedQueryItems {
        query_method,
        source_impls,
    }
}
