//! The Postgres backend in pgvector mode, against a Postgres that has the
//! `vector` extension (the `pgvector/pgvector` image).
//!
//! `postgres_backend.rs` runs on the stock `postgres` image, which has no
//! pgvector, so every query there takes the portable `double precision[]`
//! path. These cases cover the `vector(N)` column and its `<=>` statements.
//!
//! **Requires Docker.** `#[ignore]`d; CI's Docker sweep runs it.

use std::sync::Arc;

use autumn_search::{
    IndexedDocument, PostgresSearchStore, SearchBackend as _, SearchFilter, VectorQuery,
};
use autumn_web::search::{IndexDefinition, SearchIndexed as _};
use diesel::QueryableByName;
use diesel::sql_types::BigInt;
use diesel_async::RunQueryDsl;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::deadpool::Pool;
use testcontainers::ImageExt as _;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

use super::support::{Article, article};

struct Fixture {
    store: Arc<PostgresSearchStore>,
    pool: Pool<autumn_web::RuntimeConnection>,
    _container: testcontainers::ContainerAsync<Postgres>,
}

impl Fixture {
    async fn start(dimensions: usize) -> Self {
        let (container, pool) = pgvector_postgres().await;
        let store = store_on(&pool, Some(dimensions)).await;
        assert_eq!(
            store.vector_mode(),
            Some(autumn_search::VectorMode::PgVector { dimensions }),
            "the pgvector image must resolve pgvector mode"
        );
        Self {
            store,
            pool,
            _container: container,
        }
    }

    fn definition() -> IndexDefinition {
        Article::index_definition()
    }

    async fn index(&self, documents: &[IndexedDocument]) {
        self.store
            .index(&Self::definition(), documents)
            .await
            .expect("index");
    }

    async fn knn(&self, query: VectorQuery) -> Vec<(i64, f32)> {
        self.store
            .vector_search(&Self::definition(), &query)
            .await
            .expect("vector search")
            .into_iter()
            .map(|hit| (hit.id, hit.score))
            .collect()
    }
}

async fn pgvector_postgres() -> (
    testcontainers::ContainerAsync<Postgres>,
    Pool<autumn_web::RuntimeConnection>,
) {
    let container = Postgres::default()
        .with_name("pgvector/pgvector")
        .with_tag("pg16")
        .with_cmd([
            "-c",
            "shared_preload_libraries=pg_stat_statements",
            "-c",
            "pg_stat_statements.track=all",
        ])
        .start()
        .await
        .expect("failed to start pgvector container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    let manager = AsyncDieselConnectionManager::<autumn_web::RuntimeConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(2).build().expect("pool");
    (container, pool)
}

/// A store booted on `pool` as an app boots it: `ensure_index` resolves the
/// vector mode from `dimensions` and what the database has.
async fn store_on(
    pool: &Pool<autumn_web::RuntimeConnection>,
    dimensions: Option<usize>,
) -> Arc<PostgresSearchStore> {
    let store = Arc::new(PostgresSearchStore::new(dimensions));
    store.install_pool(pool.clone());
    store
        .ensure_index(&Fixture::definition())
        .await
        .expect("ensure_index");
    store
}

fn embedded(id: i64, embedding: Vec<f32>) -> IndexedDocument {
    IndexedDocument::new(article(id, "t", "b").search_document()).with_embedding(embedding)
}

fn ids(hits: &[(i64, f32)]) -> Vec<i64> {
    hits.iter().map(|(id, _)| *id).collect()
}

/// Three real neighbours of `[1, 0, 0]` in order (ids 1, 2, 3) and five
/// documents whose embed text was empty, so the embedder returned zeros.
async fn with_zero_norm_documents(fixture: &Fixture) {
    let mut documents = vec![
        embedded(1, vec![1.0, 0.0, 0.0]),
        embedded(2, vec![0.9, 0.1, 0.0]),
        embedded(3, vec![0.5, 0.5, 0.0]),
    ];
    documents.extend((10..15).map(|id| embedded(id, vec![0.0; 3])));
    fixture.index(&documents).await;
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn zero_norm_documents_do_not_take_a_filtered_querys_slots() {
    let fixture = Fixture::start(3).await;
    with_zero_norm_documents(&fixture).await;

    // pgvector's `<=>` is NaN for a zero-norm vector, and Postgres sorts NaN
    // above every number, so under the filtered form's `DESC` those rows came
    // first. Postgres also holds NaN equal to itself, so a self-equality guard
    // kept them, and the Rust-side finite filter then dropped every hit.
    let excluding_one = fixture
        .knn(
            VectorQuery::new(vec![1.0, 0.0, 0.0], 2)
                .filter(SearchFilter::default().exclude_ids([1_i64])),
        )
        .await;
    assert_eq!(ids(&excluding_one), vec![2, 3], "{excluding_one:?}");

    let allowlisted = fixture
        .knn(
            VectorQuery::new(vec![1.0, 0.0, 0.0], 3)
                .filter(SearchFilter::default().allow_ids([1_i64, 3, 10, 11, 12, 13, 14])),
        )
        .await;
    assert_eq!(ids(&allowlisted), vec![1, 3], "{allowlisted:?}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn zero_norm_documents_do_not_take_an_unfiltered_querys_slots() {
    let fixture = Fixture::start(3).await;
    with_zero_norm_documents(&fixture).await;

    let hits = fixture.knn(VectorQuery::new(vec![1.0, 0.0, 0.0], 3)).await;
    assert_eq!(ids(&hits), vec![1, 2, 3], "{hits:?}");
    assert!((hits[0].1 - 1.0).abs() < 1e-4, "{hits:?}");
    assert!(hits[0].1 > hits[1].1 && hits[1].1 > hits[2].1, "{hits:?}");

    // More slots than real neighbours: the zero-norm rows sort after them and
    // never come back as hits.
    let wide = fixture.knn(VectorQuery::new(vec![1.0, 0.0, 0.0], 10)).await;
    assert_eq!(ids(&wide), vec![1, 2, 3], "{wide:?}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_threshold_applies_with_and_without_a_filter() {
    let fixture = Fixture::start(3).await;
    with_zero_norm_documents(&fixture).await;

    // cos([1,0,0], [0.5,0.5,0]) = 0.707; the other two are above 0.99.
    let open = fixture
        .knn(VectorQuery::new(vec![1.0, 0.0, 0.0], 10).min_score(0.9))
        .await;
    assert_eq!(ids(&open), vec![1, 2], "{open:?}");

    let filtered = fixture
        .knn(
            VectorQuery::new(vec![1.0, 0.0, 0.0], 10)
                .min_score(0.9)
                .filter(SearchFilter::default().exclude_ids([1_i64])),
        )
        .await;
    assert_eq!(ids(&filtered), vec![2], "{filtered:?}");
}

#[derive(QueryableByName)]
struct ToastBytes {
    #[diesel(sql_type = BigInt)]
    bytes: i64,
}

#[derive(QueryableByName)]
struct Buffers {
    #[diesel(sql_type = BigInt)]
    buffers: i64,
    #[diesel(sql_type = BigInt)]
    rows: i64,
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_filtered_query_reads_each_stored_vector_once() {
    // At 768 dimensions `embedding_vec` is 3 KB, so it lives in the TOAST
    // table and every evaluation of `<=>` fetches it again through the TOAST
    // index. A statement that names the distance in its WHERE clause as well
    // as its select list reads each row's vector twice.
    const DIMS: usize = 768;
    const DOCS: i64 = 200;
    let fixture = Fixture::start(DIMS).await;
    let documents: Vec<IndexedDocument> = (1..=DOCS)
        .map(|id| {
            let seed = u16::try_from(id).expect("small id");
            let v = (0..u16::try_from(DIMS).expect("small width"))
                .map(|k| f32::from((seed * 31 + k * 17) % 97) / 97.0 - 0.5)
                .collect();
            embedded(id, v)
        })
        .collect();
    fixture.index(&documents).await;

    let mut conn = fixture.pool.get().await.expect("conn");
    diesel::sql_query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .execute(&mut conn)
        .await
        .expect("pg_stat_statements");
    diesel::sql_query("VACUUM ANALYZE autumn_search_documents")
        .execute(&mut conn)
        .await
        .expect("vacuum");
    diesel::sql_query("SELECT pg_stat_statements_reset()")
        .execute(&mut conn)
        .await
        .expect("reset");

    let hits = fixture
        .knn(
            VectorQuery::new(vec![0.25; DIMS], 5)
                .filter(SearchFilter::default().exclude_ids([1_i64])),
        )
        .await;
    assert_eq!(hits.len(), 5, "{hits:?}");

    let toast = diesel::sql_query(
        "SELECT pg_relation_size(reltoastrelid)::bigint AS bytes FROM pg_class \
         WHERE relname = 'autumn_search_documents'",
    )
    .get_result::<ToastBytes>(&mut conn)
    .await
    .expect("toast probe");
    assert!(
        toast.bytes > 0,
        "the 768-dim vectors must be TOASTed for this case to mean anything"
    );

    let knn = diesel::sql_query(
        "SELECT (shared_blks_hit + shared_blks_read)::bigint AS buffers, rows::bigint AS rows \
         FROM pg_stat_statements WHERE query LIKE '%<=>%' AND query NOT LIKE '%pg_stat_statements%'",
    )
    .get_result::<Buffers>(&mut conn)
    .await
    .expect("the k-NN statement's counters");
    assert_eq!(knn.rows, 5);
    // One TOAST fetch of a 3 KB vector touches the TOAST index and the
    // vector's chunks: a little over 2 buffers per row on this table, and a
    // little over 4 when the vector is read twice (measured 457 and 855).
    let rows = DOCS - 1;
    assert!(
        knn.buffers <= 3 * rows,
        "{} buffers for {rows} rows: each row's vector must be read once",
        knn.buffers
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn embeddings_written_in_array_mode_are_adopted_when_pgvector_turns_on() {
    // An app that ran without `embedding_dimensions` stored its embeddings in
    // the portable `double precision[]` column only. Setting the dimensions
    // later turns pgvector mode on, and boot copies those embeddings into
    // `embedding_vec` so they stay visible to k-NN without a backfill.
    let (_container, pool) = pgvector_postgres().await;
    let array_store = store_on(&pool, None).await;
    assert_eq!(
        array_store.vector_mode(),
        Some(autumn_search::VectorMode::Array)
    );
    array_store
        .index(
            &Fixture::definition(),
            &[
                embedded(1, vec![1.0, 0.0, 0.0]),
                embedded(2, vec![0.0, 1.0, 0.0]),
            ],
        )
        .await
        .expect("index in array mode");

    let store = store_on(&pool, Some(3)).await;
    assert_eq!(
        store.vector_mode(),
        Some(autumn_search::VectorMode::PgVector { dimensions: 3 })
    );
    let hits = store
        .vector_search(
            &Fixture::definition(),
            &VectorQuery::new(vec![1.0, 0.0, 0.0], 2),
        )
        .await
        .expect("vector search");
    assert_eq!(
        hits.iter().map(|hit| hit.id).collect::<Vec<_>>(),
        vec![1, 2],
        "both array-mode embeddings must be adopted into embedding_vec"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_array_mode_query_reads_each_stored_embedding_once() {
    // Array mode on this image: no `embedding_dimensions`, so the store keeps
    // `embedding double precision[]` and ranks with autumn_search_cosine().
    // The case lives here because this container preloads
    // pg_stat_statements. A 768-wide array of f32 values is about 3.9 KB
    // after pglz, so it is TOASTed, and every function that takes the column
    // fetches it again. The width check and the score each took the column,
    // so every row's embedding was read twice.
    const DIMS: usize = 768;
    const DOCS: i64 = 200;
    const BOUND_PER_ROW: i64 = 4;
    let (_container, pool) = pgvector_postgres().await;
    let store = store_on(&pool, None).await;
    assert_eq!(store.vector_mode(), Some(autumn_search::VectorMode::Array));
    let documents: Vec<IndexedDocument> = (1..=DOCS)
        .map(|id| {
            // An LCG gives every element a full 24-bit mantissa, as an
            // embedder's output has; a short cycle of values would compress
            // under the TOAST threshold.
            let mut state = u32::try_from(id)
                .expect("small id")
                .wrapping_mul(2_654_435_761);
            let v = (0..DIMS)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    f32::from(u16::try_from(state >> 16).expect("16 bits")) / 65_536.0 - 0.5
                })
                .collect();
            embedded(id, v)
        })
        .collect();
    store
        .index(&Fixture::definition(), &documents)
        .await
        .expect("index in array mode");

    let mut conn = pool.get().await.expect("conn");
    diesel::sql_query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .execute(&mut conn)
        .await
        .expect("pg_stat_statements");
    diesel::sql_query("VACUUM ANALYZE autumn_search_documents")
        .execute(&mut conn)
        .await
        .expect("vacuum");
    let toast = diesel::sql_query(
        "SELECT pg_relation_size(reltoastrelid)::bigint AS bytes FROM pg_class \
         WHERE relname = 'autumn_search_documents'",
    )
    .get_result::<ToastBytes>(&mut conn)
    .await
    .expect("toast probe");
    assert!(
        toast.bytes > 0,
        "the 768-wide arrays must be TOASTed for this case to mean anything"
    );

    for (case, query) in [
        ("unfiltered", VectorQuery::new(vec![0.25; DIMS], 5)),
        (
            "threshold",
            VectorQuery::new(vec![0.25; DIMS], 5).min_score(-1.0),
        ),
        (
            "filtered",
            VectorQuery::new(vec![0.25; DIMS], 5)
                .filter(SearchFilter::default().exclude_ids([1_i64])),
        ),
    ] {
        diesel::sql_query("SELECT pg_stat_statements_reset()")
            .execute(&mut conn)
            .await
            .expect("reset");
        let hits = store
            .vector_search(&Fixture::definition(), &query)
            .await
            .expect("vector search");
        assert_eq!(hits.len(), 5, "{case}: {hits:?}");

        let knn = diesel::sql_query(
            "SELECT (shared_blks_hit + shared_blks_read)::bigint AS buffers, rows::bigint AS rows \
             FROM pg_stat_statements WHERE query LIKE '%autumn_search_cosine%' \
             AND query NOT LIKE '%pg_stat_statements%'",
        )
        .get_result::<Buffers>(&mut conn)
        .await
        .expect("the k-NN statement's counters");
        assert_eq!(knn.rows, 5, "{case}");
        // One TOAST fetch of a compressed 768-wide array touches the TOAST
        // index and the array's chunks: about 3 buffers per row here. Read
        // twice it is about 6, and 9 with a threshold every row passes
        // (measured 641/604/601 once, 1,241/1,804/1,198 before).
        assert!(
            knn.buffers <= BOUND_PER_ROW * DOCS,
            "{case}: {} buffers for {DOCS} rows: each row's embedding must be read once",
            knn.buffers
        );
    }
}
