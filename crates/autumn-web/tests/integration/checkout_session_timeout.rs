//! A Postgres checkout sends `SET statement_timeout` ahead of the borrower's
//! first statement, and a transaction sends its `SET LOCAL` pair ahead of its
//! first statement. Neither waits for the reply.
//!
//! Each test drives a one-connection pool, so every checkout gets the same
//! connection. A TCP proxy in front of Postgres holds back replies or closes a
//! connection, so no test measures time.
//!
//! Requires Docker, or set `AUTUMN_TEST_PG_URL` to use an existing Postgres
//! without TLS.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use autumn_web::config::{AutumnConfig, DatabaseConfig};
use autumn_web::db::{Db, Pool, TxOptions, create_pool};
use autumn_web::test::TestApp;
use diesel_async::{
    AsyncConnection as _, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection as _,
};
use scoped_futures::ScopedFutureExt as _;
use testcontainers::ContainerAsync;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// Fails a test that would otherwise hang.
const HANG: Duration = Duration::from_secs(20);

async fn upstream() -> (Option<ContainerAsync<Postgres>>, String) {
    if let Ok(url) = std::env::var("AUTUMN_TEST_PG_URL") {
        return (None, url);
    }
    let container = Postgres::default()
        .start()
        .await
        .expect("start Postgres container");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    (Some(container), url)
}

/// A TCP proxy in front of Postgres.
struct Proxy {
    /// `true` lets replies through.
    replies: watch::Sender<bool>,
    /// Close the connection at the client's next message, as a firewall that
    /// dropped an idle connection does.
    reset_on_send: Arc<AtomicBool>,
    /// Keep the connection open but lose the client's next message and all
    /// after it, as a peer that vanished does.
    mute_on_send: Arc<AtomicBool>,
    /// Hold back replies from the `SET LOCAL` pair until the client sends
    /// another message.
    hold_set_local: Arc<AtomicBool>,
    /// Connections accepted.
    accepted: Arc<AtomicUsize>,
    url: String,
}

impl Proxy {
    async fn start(upstream_url: &str) -> Self {
        let mut url = url::Url::parse(upstream_url).expect("upstream URL");
        let target = format!(
            "{}:{}",
            url.host_str().expect("host"),
            url.port().unwrap_or(5432)
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        url.set_host(Some("127.0.0.1")).expect("host");
        url.set_port(Some(port)).expect("port");

        let (replies, gate) = watch::channel(true);
        let reset_on_send = Arc::new(AtomicBool::new(false));
        let mute_on_send = Arc::new(AtomicBool::new(false));
        let hold_set_local = Arc::new(AtomicBool::new(false));
        let accepted = Arc::new(AtomicUsize::new(0));
        let (reset, hold) = (Arc::clone(&reset_on_send), Arc::clone(&hold_set_local));
        let mute = Arc::clone(&mute_on_send);
        let (gate_control, count) = (replies.clone(), Arc::clone(&accepted));
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let server = TcpStream::connect(&target).await.expect("upstream");
                tokio::spawn(relay(
                    client,
                    server,
                    gate.clone(),
                    Arc::clone(&reset),
                    Arc::clone(&mute),
                    Arc::clone(&hold),
                    gate_control.clone(),
                ));
            }
        });
        Self {
            replies,
            reset_on_send,
            mute_on_send,
            hold_set_local,
            accepted,
            url: url.to_string(),
        }
    }

    fn one_connection_pool(&self) -> Pool<AsyncPgConnection> {
        create_pool(&DatabaseConfig {
            url: Some(self.url.clone()),
            pool_size: 1,
            // Bounds the idle check of a peer that does not answer.
            connect_timeout_secs: 2,
            ..Default::default()
        })
        .expect("pool")
        .expect("url configured")
    }
}

async fn relay(
    client: TcpStream,
    server: TcpStream,
    mut gate: watch::Receiver<bool>,
    reset_on_send: Arc<AtomicBool>,
    mute_on_send: Arc<AtomicBool>,
    hold_set_local: Arc<AtomicBool>,
    replies: watch::Sender<bool>,
) {
    let (mut client_read, mut client_write) = client.into_split();
    let (mut server_read, mut server_write) = server.into_split();
    let to_server = async move {
        let mut buf = vec![0; 16 * 1024];
        while let Ok(n @ 1..) = client_read.read(&mut buf).await {
            if hold_set_local.load(Ordering::SeqCst) {
                let message = String::from_utf8_lossy(&buf[..n]);
                // The pair alone in the read: its reply waits for the next message.
                let pair_is_last = message
                    .rfind("SET LOCAL")
                    .is_some_and(|at| !message[at..].contains("current_setting"));
                replies.send_replace(!pair_is_last);
            }
            if mute_on_send.swap(false, Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            if reset_on_send.swap(false, Ordering::SeqCst)
                || server_write.write_all(&buf[..n]).await.is_err()
            {
                break;
            }
        }
    };
    let to_client = async move {
        let mut buf = vec![0; 16 * 1024];
        while let Ok(n @ 1..) = server_read.read(&mut buf).await {
            if gate.wait_for(|open| *open).await.is_err()
                || client_write.write_all(&buf[..n]).await.is_err()
            {
                break;
            }
        }
    };
    // Either side ending drops both sockets.
    tokio::select! {
        () = to_server => {}
        () = to_client => {}
    }
}

#[derive(diesel::QueryableByName)]
struct Setting {
    #[diesel(sql_type = diesel::sql_types::Text)]
    value: String,
}

async fn statement_timeout(conn: &mut AsyncPgConnection) -> String {
    diesel::sql_query("SELECT current_setting('statement_timeout') AS value")
        .get_result::<Setting>(conn)
        .await
        .expect("current_setting")
        .value
}

async fn checkout(pool: &Pool<AsyncPgConnection>) -> Db {
    tokio::time::timeout(HANG, Db::connect_for_test(pool))
        .await
        .expect("the checkout waited for a reply")
        .expect("checkout")
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_checkout_replaces_the_last_borrowers_statement_timeout() {
    let (_container, url) = upstream().await;
    let pool = Proxy::start(&url).await.one_connection_pool();

    for _ in 0..50 {
        let mut db = checkout(&pool).await;
        assert_eq!(statement_timeout(&mut db).await, "0");
        db.batch_execute("SET statement_timeout = 1234")
            .await
            .expect("set");
        assert_eq!(statement_timeout(&mut db).await, "1234ms");
    }

    // The path of a generated repository.
    let mut conn = pool.get().await.expect("conn");
    autumn_web::__private::set_session_timeout(&mut conn, Some(4321))
        .await
        .expect("set");
    assert_eq!(statement_timeout(&mut conn).await, "4321ms");

    // Postgres refuses a value over `i32::MAX`, and nothing reads its reply, so
    // the helper caps it. Uncapped, the last value would stay in force.
    autumn_web::__private::set_session_timeout(&mut conn, Some(u64::MAX))
        .await
        .expect("set");
    assert_eq!(statement_timeout(&mut conn).await, "2147483647ms");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_warm_checkout_does_not_wait_for_postgres() {
    let (_container, url) = upstream().await;
    let proxy = Proxy::start(&url).await;
    let pool = proxy.one_connection_pool();
    drop(checkout(&pool).await);

    // No reply can arrive, and the checkout still finishes.
    proxy.replies.send_replace(false);
    let mut db = checkout(&pool).await;
    // A checkout that is dropped with its reply still on the way leaves the
    // connection usable, and the next replies go to the right statement.
    drop(db);
    db = checkout(&pool).await;
    proxy.replies.send_replace(true);

    assert_eq!(statement_timeout(&mut db).await, "0");
    assert_eq!(proxy.accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_idle_live_connection_is_kept_at_checkout() {
    let (_container, url) = upstream().await;
    let proxy = Proxy::start(&url).await;
    let pool = proxy.one_connection_pool();
    drop(checkout(&pool).await);

    // Longer than the pool's idle limit (1 s).
    tokio::time::sleep(Duration::from_millis(1200)).await;

    let mut db = checkout(&pool).await;
    assert_eq!(statement_timeout(&mut db).await, "0");
    assert_eq!(proxy.accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_idle_dead_connection_is_replaced_at_checkout() {
    let (_container, url) = upstream().await;
    let proxy = Proxy::start(&url).await;
    let pool = proxy.one_connection_pool();
    drop(checkout(&pool).await);

    // Longer than the pool's idle limit (1 s).
    tokio::time::sleep(Duration::from_millis(1200)).await;
    proxy.reset_on_send.store(true, Ordering::SeqCst);

    let mut db = checkout(&pool).await;
    assert_eq!(statement_timeout(&mut db).await, "0");
    assert_eq!(
        proxy.accepted.load(Ordering::SeqCst),
        2,
        "the pool opened a new connection in place of the dead one"
    );
}

/// A peer that vanished never answers the idle check. The checkout stops
/// waiting for it and gets a new connection.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_idle_connection_that_does_not_answer_is_replaced_at_checkout() {
    let (_container, url) = upstream().await;
    let proxy = Proxy::start(&url).await;
    let pool = proxy.one_connection_pool();
    drop(checkout(&pool).await);

    // Longer than the pool's idle limit (1 s).
    tokio::time::sleep(Duration::from_millis(1200)).await;
    proxy.mute_on_send.store(true, Ordering::SeqCst);

    let mut db = checkout(&pool).await;
    assert_eq!(statement_timeout(&mut db).await, "0");
    assert_eq!(proxy.accepted.load(Ordering::SeqCst), 2);
}

/// A transaction sends its first statement while the reply of the `SET LOCAL`
/// pair is still outstanding, and the values are in force for that statement.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_transaction_does_not_wait_for_its_set_local_pair() {
    async fn both(conn: &mut AsyncPgConnection) -> Result<String, diesel::result::Error> {
        Ok(diesel::sql_query(
            "SELECT current_setting('statement_timeout') || ' ' || \
             current_setting('idle_in_transaction_session_timeout') AS value",
        )
        .get_result::<Setting>(conn)
        .await?
        .value)
    }

    #[autumn_web::get("/tx")]
    async fn tx(mut db: Db) -> autumn_web::AutumnResult<String> {
        db.tx(|conn| async move { both(conn).await }.scope_boxed())
            .await
    }

    #[autumn_web::get("/tx-with")]
    async fn tx_with(mut db: Db) -> autumn_web::AutumnResult<String> {
        db.tx_with(TxOptions::serializable(), |conn| {
            async move { both(conn).await }.scope_boxed()
        })
        .await
    }

    let (_container, url) = upstream().await;
    let proxy = Proxy::start(&url).await;
    let mut config = AutumnConfig::default();
    config.database.statement_timeout = Some(Duration::from_secs(7));
    config.database.idle_in_transaction_timeout = Some(Duration::from_secs(9));
    let client = TestApp::new()
        .routes(autumn_web::routes![tx, tx_with])
        .with_db(proxy.one_connection_pool())
        .config(config)
        .build();
    proxy.hold_set_local.store(true, Ordering::SeqCst);

    for path in ["/tx", "/tx-with"] {
        let response = tokio::time::timeout(HANG, client.get(path).send())
            .await
            .unwrap_or_else(|_| panic!("{path} waited for the SET LOCAL reply"));
        response.assert_ok();
        assert_eq!(response.text(), "7s 9s", "{path}");
    }
}

/// An app's instrumentation gets one finish for each start.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn instrumentation_sees_the_set_start_and_finish() {
    use diesel::connection::InstrumentationEvent;

    let (_container, url) = upstream().await;
    let pool = Proxy::start(&url).await.one_connection_pool();
    let mut conn = pool.get().await.expect("conn");
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    conn.set_instrumentation(move |event: InstrumentationEvent<'_>| {
        let line = match event {
            InstrumentationEvent::StartQuery { query, .. } => format!("start {query}"),
            InstrumentationEvent::FinishQuery { query, error, .. } => {
                format!("finish {query} {}", error.is_none())
            }
            _ => return,
        };
        seen.lock().expect("events").push(line);
    });

    autumn_web::__private::set_session_timeout(&mut conn, Some(5))
        .await
        .expect("set");
    assert_eq!(
        *events.lock().expect("events"),
        [
            "start SET statement_timeout = 5",
            "finish SET statement_timeout = 5 true"
        ]
    );
}
