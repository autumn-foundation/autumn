use super::*;

#[test]
fn sqlite_placeholders_follow_bind_order() {
    assert_eq!(
        to_sqlite_placeholders("a = $1 AND b <= $2 AND c = $10 AND d = '$x'"),
        "a = ? AND b <= ? AND c = ? AND d = '$x'"
    );
}

#[test]
fn claim_sql_locks_rows_only_on_postgres() {
    let sql = claim_sql("'t'");
    let locks = sql.contains("FOR UPDATE SKIP LOCKED");
    assert_eq!(locks, cfg!(not(feature = "sqlite")), "{sql}");
    assert!(
        sql.contains("NOT EXISTS"),
        "the claim keeps aggregate order"
    );
}

#[test]
fn retry_delay_doubles_with_jitter_and_a_cap() {
    let config = OutboxConfig {
        initial_backoff_ms: 1_000,
        max_backoff_ms: 5_000,
        ..OutboxConfig::default()
    };
    let entropy = crate::entropy::SeededEntropy::new(3);
    for (attempt, full) in [(1, 1_000), (2, 2_000), (3, 4_000), (4, 5_000), (40, 5_000)] {
        for _ in 0..50 {
            let delay = retry_delay_ms(&config, attempt, &entropy);
            assert!(
                (full / 2..=full).contains(&delay),
                "attempt {attempt}: {delay} not in [{}, {full}]",
                full / 2
            );
        }
    }
}

#[test]
fn retry_delay_never_exceeds_a_small_max() {
    let config = OutboxConfig {
        initial_backoff_ms: 300_000,
        max_backoff_ms: 1_000,
        ..OutboxConfig::default()
    };
    let entropy = crate::entropy::SeededEntropy::new(5);
    for attempt in 1..5 {
        assert!(retry_delay_ms(&config, attempt, &entropy) <= 1_000);
    }
}

#[test]
#[should_panic(expected = "reserved")]
fn reserved_topic_prefix_is_refused() {
    OutboxHandlers::default().insert("autumn.mine", |_, _| async { Ok(()) });
}

#[test]
#[should_panic(expected = "must not be empty")]
fn empty_topic_is_refused() {
    OutboxHandlers::default().insert("", |_, _| async { Ok(()) });
}

#[test]
fn topic_characters_are_checked() {
    for good in ["order.placed", "billing:v2", "a_b-c"] {
        assert!(is_valid_topic(good), "{good}");
    }
    for bad in ["", "a b", "x'y", "price$1", "a\\b", "t\u{0}"] {
        assert!(!is_valid_topic(bad), "{bad:?}");
    }
}

#[test]
fn claim_sql_keeps_the_topic_list_as_written() {
    let sql = claim_sql("'a.b', 'c'");
    assert!(sql.contains("IN ('a.b', 'c')"), "{sql}");
    assert!(
        sql.contains("attempts = attempts + 1"),
        "a claim counts an attempt"
    );
}

#[test]
fn relay_lists_built_in_and_app_topics() {
    let mut handlers = OutboxHandlers::default();
    handlers.insert("order.placed", |_, _| async { Ok(()) });
    let relay = OutboxRelay::new(OutboxConfig::default(), handlers);
    assert!(relay.topics_in_list.contains("'order.placed'"));
    assert!(relay.topics_in_list.contains("'autumn.event'"));
    assert!(relay.topics_in_list.contains("'autumn.job'"));
}

/// Codex review on #3222: replay installs no relay, so it asks whether
/// `install` would have given `deliver_later` a queue, as production did
/// with `outbox.enabled` and a database.
#[cfg(all(feature = "mail", feature = "reporting"))]
#[test]
fn replay_knows_when_install_gives_mail_a_queue() {
    let pool = crate::db::create_pool(&crate::config::DatabaseConfig {
        primary_url: Some(crate::test_urls::primary("unused")),
        ..crate::config::DatabaseConfig::default()
    })
    .expect("pool builds")
    .expect("url present => Some(pool)");
    let enabled = OutboxConfig {
        enabled: true,
        ..OutboxConfig::default()
    };
    assert!(installs_mail_queue(
        &AppState::for_test().with_pool(pool.clone()),
        &enabled
    ));
    assert!(!installs_mail_queue(&AppState::for_test(), &enabled));
    assert!(!installs_mail_queue(
        &AppState::for_test().with_pool(pool),
        &OutboxConfig::default()
    ));
}

#[test]
fn install_without_enabled_installs_nothing() {
    let state = AppState::for_test();
    install(&state, &OutboxConfig::default(), OutboxHandlers::default()).expect("install");
    assert!(state.extension::<OutboxRelay>().is_none());
}

#[tokio::test]
async fn drain_without_relay_is_an_error() {
    let error = drain(&AppState::for_test(), 10).await.unwrap_err();
    assert!(error.to_string().contains("outbox.enabled"), "{error}");
}

/// Tests against a real database. They run on the `SQLite` lane
/// (`cargo test -p autumn-web --features sqlite --lib`); the Postgres
/// suite is `tests/integration/outbox_pg.rs`.
#[cfg(feature = "sqlite")]
#[allow(clippy::future_not_send, reason = "test helpers run on one task")]
mod sqlite {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use scoped_futures::ScopedFutureExt as _;

    use super::*;
    use crate::sim::substrate::SqliteSubstrate;
    use crate::time::TickingClock;

    struct Fixture {
        _substrate: SqliteSubstrate,
        state: AppState,
        clock: TickingClock,
    }

    async fn fixture(config: OutboxConfig, handlers: OutboxHandlers) -> Fixture {
        let substrate = SqliteSubstrate::new().expect("substrate");
        ensure_schema(&substrate.pool()).await.expect("schema");
        let clock =
            TickingClock::starting_at("2026-01-01T00:00:00Z".parse().expect("start instant"));
        let state = AppState::for_test()
            .with_pool(substrate.pool())
            .with_clock(Arc::new(clock.clone()))
            .with_entropy(Arc::new(crate::entropy::SeededEntropy::new(11)));
        install(
            &state,
            &OutboxConfig {
                enabled: true,
                ..config
            },
            handlers,
        )
        .expect("install");
        Fixture {
            _substrate: substrate,
            state,
            clock,
        }
    }

    async fn write(fx: &Fixture, aggregate: &str, topic: &str, payload: Value) -> String {
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        Outbox::new(&fx.state)
            .write(&mut conn, aggregate, topic, &payload)
            .await
            .unwrap()
            .into_string()
    }

    /// Insert a row with no topic check, as a replica with other handlers can.
    async fn write_raw(fx: &Fixture, aggregate: &str, topic: &str) {
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        insert_message(
            &mut conn,
            fx.state.entropy(),
            fx.state.clock(),
            Some(aggregate),
            topic,
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    }

    async fn count(fx: &Fixture, where_clause: &str) -> i64 {
        #[derive(diesel::QueryableByName)]
        struct Count {
            #[diesel(sql_type = BigInt)]
            n: i64,
        }
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        diesel::sql_query(format!(
            "SELECT COUNT(*) AS n FROM autumn_outbox WHERE {where_clause}"
        ))
        .get_result::<Count>(&mut conn)
        .await
        .unwrap()
        .n
    }

    type Log = Arc<Mutex<Vec<String>>>;

    /// A handler that logs `payload.n`, and fails while `fail_left` > 0.
    fn logging_handler(
        log: Log,
        fail_left: Arc<AtomicU32>,
    ) -> impl Fn(AppState, OutboxMessage) -> HandlerFuture + Send + Sync + 'static {
        move |_, message| {
            let log = log.clone();
            let fail_left = fail_left.clone();
            Box::pin(async move {
                let n = message.payload["n"].as_str().unwrap_or_default().to_owned();
                if fail_left
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                        left.checked_sub(1)
                    })
                    .is_ok()
                {
                    return Err(AutumnError::internal_server_error_msg(format!("fail {n}")));
                }
                log.lock().unwrap().push(n);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn committed_message_is_sent_once() {
        let log = Log::default();
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", logging_handler(log.clone(), Arc::default()));
        let fx = fixture(OutboxConfig::default(), handlers).await;

        write(&fx, "a", "t", serde_json::json!({ "n": "1" })).await;
        assert_eq!(drain(&fx.state, 100).await.unwrap(), 1);
        assert_eq!(drain(&fx.state, 100).await.unwrap(), 0);
        assert_eq!(*log.lock().unwrap(), ["1"]);
        assert_eq!(count(&fx, "dispatched_at IS NOT NULL").await, 1);
    }

    #[tokio::test]
    async fn rolled_back_message_is_never_sent() {
        let log = Log::default();
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", logging_handler(log.clone(), Arc::default()));
        let fx = fixture(OutboxConfig::default(), handlers).await;

        let outbox = Outbox::new(&fx.state);
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        let result: Result<(), AutumnError> = crate::db::scoped_transaction(&mut *conn, |conn| {
            async move {
                outbox
                    .write(conn, "a", "t", &serde_json::json!({ "n": "1" }))
                    .await?;
                Err(AutumnError::bad_request_msg("business rule failed"))
            }
            .scope_boxed()
        })
        .await;
        assert!(result.is_err());
        drop(conn);

        assert_eq!(drain(&fx.state, 100).await.unwrap(), 0);
        assert_eq!(count(&fx, "1 = 1").await, 0);
    }

    #[tokio::test]
    async fn one_aggregate_is_sent_in_order_and_others_are_not_blocked() {
        let log = Log::default();
        let mut handlers = OutboxHandlers::default();
        handlers.insert(
            "t",
            logging_handler(log.clone(), Arc::new(AtomicU32::new(1))),
        );
        let fx = fixture(OutboxConfig::default(), handlers).await;

        write(&fx, "a", "t", serde_json::json!({ "n": "a1" })).await;
        write(&fx, "a", "t", serde_json::json!({ "n": "a2" })).await;
        write(&fx, "b", "t", serde_json::json!({ "n": "b1" })).await;

        // a1 fails once. a2 waits for a1; b1 does not.
        drain(&fx.state, 100).await.unwrap();
        assert_eq!(*log.lock().unwrap(), ["b1"]);

        fx.clock.advance(Duration::from_secs(5));
        drain(&fx.state, 100).await.unwrap();
        drain(&fx.state, 100).await.unwrap();
        assert_eq!(*log.lock().unwrap(), ["b1", "a1", "a2"]);
    }

    #[tokio::test]
    async fn failed_message_waits_for_its_backoff() {
        let log = Log::default();
        let mut handlers = OutboxHandlers::default();
        handlers.insert(
            "t",
            logging_handler(log.clone(), Arc::new(AtomicU32::new(1))),
        );
        let config = OutboxConfig {
            initial_backoff_ms: 10_000,
            ..OutboxConfig::default()
        };
        let fx = fixture(config, handlers).await;

        write(&fx, "a", "t", serde_json::json!({ "n": "1" })).await;
        assert_eq!(drain(&fx.state, 100).await.unwrap(), 1);
        assert_eq!(
            count(&fx, "attempts = 1 AND last_error = 'fail 1'").await,
            1
        );

        fx.clock.advance(Duration::from_millis(4_999));
        assert_eq!(
            drain(&fx.state, 100).await.unwrap(),
            0,
            "jitter floor is 5s"
        );
        fx.clock.advance(Duration::from_millis(5_001));
        assert_eq!(drain(&fx.state, 100).await.unwrap(), 1);
        assert_eq!(*log.lock().unwrap(), ["1"]);
    }

    #[tokio::test]
    async fn last_failure_dead_letters_and_requeue_sends_again() {
        let log = Log::default();
        let fail_left = Arc::new(AtomicU32::new(2));
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", logging_handler(log.clone(), fail_left.clone()));
        let config = OutboxConfig {
            max_attempts: 2,
            initial_backoff_ms: 1,
            ..OutboxConfig::default()
        };
        let fx = fixture(config, handlers).await;

        let dead_id = write(&fx, "a", "t", serde_json::json!({ "n": "a1" })).await;
        write(&fx, "a", "t", serde_json::json!({ "n": "a2" })).await;
        for _ in 0..4 {
            drain(&fx.state, 100).await.unwrap();
            fx.clock.advance(Duration::from_secs(1));
        }
        // a1 is dead after 2 attempts; a2 is no longer blocked.
        assert_eq!(*log.lock().unwrap(), ["a2"]);

        let outbox = Outbox::new(&fx.state);
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        let dead = outbox.dead_letters(&mut conn, 10).await.unwrap();
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].message.id, dead_id);
        assert_eq!(dead[0].message.attempt, 2, "attempts made");
        assert_eq!(dead[0].last_error.as_deref(), Some("fail a1"));

        assert!(outbox.requeue(&mut conn, &dead_id).await.unwrap());
        assert!(!outbox.requeue(&mut conn, &dead_id).await.unwrap());
        drop(conn);
        drain(&fx.state, 100).await.unwrap();
        assert_eq!(*log.lock().unwrap(), ["a2", "a1"]);
    }

    #[tokio::test]
    async fn claim_held_by_a_crashed_relay_expires_after_the_lease() {
        let log = Log::default();
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", logging_handler(log.clone(), Arc::default()));
        let config = OutboxConfig {
            lease_ms: 30_000,
            ..OutboxConfig::default()
        };
        let fx = fixture(config, handlers).await;
        write(&fx, "a", "t", serde_json::json!({ "n": "1" })).await;

        // A relay claims the row, then its process dies.
        let relay = fx.state.extension::<OutboxRelay>().unwrap();
        let pool = fx.state.pool().unwrap().clone();
        let claimed = claim(&relay, &pool, &fx.state, "dead-relay", 10)
            .await
            .unwrap();
        assert_eq!(claimed.len(), 1);

        assert_eq!(drain(&fx.state, 100).await.unwrap(), 0, "the lease holds");
        fx.clock.advance(Duration::from_secs(30));
        assert_eq!(drain(&fx.state, 100).await.unwrap(), 1);
        assert_eq!(*log.lock().unwrap(), ["1"]);

        // The dead relay's late mark does not touch the row again.
        mark_sent(&pool, &fx.state, "dead-relay", claimed[0].seq)
            .await
            .unwrap();
        assert_eq!(count(&fx, "dispatched_at IS NOT NULL").await, 1);
    }

    #[tokio::test]
    async fn relay_stops_a_batch_when_its_lease_ends() {
        let clock = Arc::new(Mutex::new(None::<TickingClock>));
        let mut handlers = OutboxHandlers::default();
        handlers.insert("slow", {
            let clock = clock.clone();
            move |_, _| {
                let clock = clock.lock().unwrap().clone();
                async move {
                    if let Some(clock) = clock {
                        clock.advance(Duration::from_secs(2));
                    }
                    Ok(())
                }
            }
        });
        let config = OutboxConfig {
            lease_ms: 1_000,
            ..OutboxConfig::default()
        };
        let fx = fixture(config, handlers).await;
        *clock.lock().unwrap() = Some(fx.clock.clone());
        write(&fx, "a", "slow", serde_json::json!({})).await;
        write(&fx, "b", "slow", serde_json::json!({})).await;

        assert_eq!(
            drain(&fx.state, 100).await.unwrap(),
            1,
            "the lease ended after one"
        );
        assert_eq!(
            drain(&fx.state, 100).await.unwrap(),
            1,
            "the rest is claimed again"
        );
        assert_eq!(count(&fx, "dispatched_at IS NOT NULL").await, 2);
    }

    #[tokio::test]
    async fn message_without_a_handler_here_is_not_claimed() {
        let fx = fixture(OutboxConfig::default(), OutboxHandlers::default()).await;
        write_raw(&fx, "a", "deployed.later").await;
        assert_eq!(drain(&fx.state, 100).await.unwrap(), 0);
        assert_eq!(count(&fx, "attempts = 0 AND claim_token IS NULL").await, 1);
    }

    #[tokio::test]
    async fn handler_sees_its_message_id_and_a_panic_is_a_failure() {
        let seen = Arc::new(Mutex::new(None::<OutboxMessageId>));
        let mut handlers = OutboxHandlers::default();
        handlers.insert("id", {
            let seen = seen.clone();
            move |_, _| {
                let seen = seen.clone();
                async move {
                    *seen.lock().unwrap() = current_message_id();
                    Ok(())
                }
            }
        });
        handlers.insert("boom", |_, _| async { panic!("handler bug") });
        let fx = fixture(OutboxConfig::default(), handlers).await;

        let id = write(&fx, "a", "id", serde_json::json!({})).await;
        write(&fx, "b", "boom", serde_json::json!({})).await;
        assert_eq!(drain(&fx.state, 100).await.unwrap(), 2);

        assert_eq!(
            seen.lock().unwrap().as_ref().map(OutboxMessageId::as_str),
            Some(id.as_str())
        );
        assert_eq!(current_message_id(), None);
        assert_eq!(
            count(&fx, "topic = 'boom' AND last_error LIKE '%panicked%'").await,
            1
        );
    }

    #[tokio::test]
    async fn inbox_reports_a_copy_per_consumer() {
        let fx = fixture(OutboxConfig::default(), OutboxHandlers::default()).await;
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        let ledger = Inbox::new("ledger");
        assert!(!ledger.seen(&mut conn, &"m1".into()).await.unwrap());
        assert!(ledger.seen(&mut conn, &"m1".into()).await.unwrap());
        assert!(
            !Inbox::new("audit")
                .seen(&mut conn, &"m1".into())
                .await
                .unwrap()
        );
        assert!(!ledger.seen(&mut conn, &"m2".into()).await.unwrap());
    }

    #[tokio::test]
    async fn purge_deletes_old_sent_messages_only() {
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", |_, _| async { Ok(()) });
        let config = OutboxConfig {
            retention_ms: 60_000,
            ..OutboxConfig::default()
        };
        let fx = fixture(config, handlers).await;
        write(&fx, "a", "t", serde_json::json!({})).await;
        drain(&fx.state, 100).await.unwrap();
        write_raw(&fx, "b", "unhandled").await;

        assert_eq!(purge(&fx.state).await.unwrap(), (0, 0));
        fx.clock.advance(Duration::from_secs(61));
        assert_eq!(purge(&fx.state).await.unwrap(), (1, 0));
        assert_eq!(count(&fx, "1 = 1").await, 1, "the pending message stays");
    }

    #[tokio::test]
    async fn write_needs_the_relay_and_a_known_topic() {
        let mut handlers = OutboxHandlers::default();
        handlers.insert("known", |_, _| async { Ok(()) });
        let fx = fixture(OutboxConfig::default(), handlers).await;
        let outbox = Outbox::new(&fx.state);
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        for topic in ["typo", "autumn.job", "autumn.mail"] {
            let error = outbox
                .write(&mut conn, "a", topic, &serde_json::json!({}))
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("has no handler"),
                "{topic}: {error}"
            );
        }
        outbox
            .write(&mut conn, "a", "known", &serde_json::json!({}))
            .await
            .unwrap();

        let off = AppState::for_test().with_pool(fx.state.pool().unwrap().clone());
        let error = Outbox::new(&off)
            .enqueue_job(&mut conn, "job", &serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("outbox is off"), "{error}");
    }

    /// Codex review on #3473: an outbox job keeps the schema version of its
    /// job and the tenant that enqueued it, as an after-commit enqueue does.
    #[tokio::test]
    async fn enqueue_job_stores_the_version_envelope_and_the_tenant() {
        #[derive(diesel::QueryableByName)]
        struct Payload {
            #[diesel(sql_type = Text)]
            payload: String,
        }
        let fx = fixture(OutboxConfig::default(), OutboxHandlers::default()).await;
        fx.state
            .insert_extension(crate::job::JobClient::versioned_for_test("welcome", 2));
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        let outbox = Outbox::new(&fx.state);
        crate::tenancy::CURRENT_TENANT
            .scope(
                Some(crate::tenancy::TenantId::new("acme")),
                outbox.enqueue_job(&mut conn, "welcome", &serde_json::json!({ "user": 7 })),
            )
            .await
            .unwrap();

        let stored = diesel::sql_query("SELECT payload FROM autumn_outbox")
            .get_result::<Payload>(&mut conn)
            .await
            .unwrap();
        let body: Value = serde_json::from_str(&stored.payload).unwrap();
        assert_eq!(body["name"], "welcome");
        assert_eq!(
            body["args"],
            crate::payload_version::wrap(2, serde_json::json!({ "user": 7 }))
        );
        assert_eq!(body["tenant"], "acme");
    }

    #[tokio::test]
    async fn a_message_that_crashes_every_relay_goes_to_dead_letters() {
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", |_, _| async { Ok(()) });
        let config = OutboxConfig {
            max_attempts: 2,
            lease_ms: 1_000,
            ..OutboxConfig::default()
        };
        let fx = fixture(config, handlers).await;
        write(&fx, "a", "t", serde_json::json!({})).await;
        let relay = fx.state.extension::<OutboxRelay>().unwrap();
        let pool = fx.state.pool().unwrap().clone();

        // Two relays claim it and die before the handler ends.
        for token in ["crash-1", "crash-2"] {
            assert_eq!(
                claim(&relay, &pool, &fx.state, token, 10)
                    .await
                    .unwrap()
                    .len(),
                1
            );
            fx.clock.advance(Duration::from_secs(1));
        }
        assert_eq!(drain(&fx.state, 10).await.unwrap(), 1);
        assert_eq!(
            count(
                &fx,
                "dead_at IS NOT NULL AND dispatched_at IS NULL AND attempts = 2"
            )
            .await,
            1,
            "the count stays at max_attempts"
        );
    }

    #[tokio::test]
    async fn handler_past_the_lease_fails_and_frees_the_relay() {
        let mut handlers = OutboxHandlers::default();
        handlers.insert("hang", |_, _| std::future::pending::<AutumnResult<()>>());
        let config = OutboxConfig {
            lease_ms: 20,
            ..OutboxConfig::default()
        };
        let fx = fixture(config, handlers).await;
        write(&fx, "a", "hang", serde_json::json!({})).await;
        assert_eq!(drain(&fx.state, 10).await.unwrap(), 1);
        assert_eq!(count(&fx, "last_error LIKE '%past the lease%'").await, 1);
    }

    #[tokio::test]
    async fn unhandled_rows_of_a_claim_are_given_back() {
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", |_, _| async { Ok(()) });
        let fx = fixture(OutboxConfig::default(), handlers).await;
        write(&fx, "a", "t", serde_json::json!({})).await;
        let relay = fx.state.extension::<OutboxRelay>().unwrap();
        let pool = fx.state.pool().unwrap().clone();
        let claimed = claim(&relay, &pool, &fx.state, "stopping", 10)
            .await
            .unwrap();
        let seqs: Vec<i64> = claimed.iter().map(|row| row.seq).collect();
        release(&pool, "stopping", &seqs).await;
        assert_eq!(count(&fx, "attempts = 0 AND claim_token IS NULL").await, 1);
        assert_eq!(
            drain(&fx.state, 10).await.unwrap(),
            1,
            "no wait for the lease"
        );
    }

    /// Release takes back the attempt of the listed rows only. A handled row
    /// that still has the token (its outcome did not save) keeps it.
    #[tokio::test]
    async fn release_skips_rows_that_are_not_listed() {
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", |_, _| async { Ok(()) });
        let fx = fixture(OutboxConfig::default(), handlers).await;
        write(&fx, "a", "t", serde_json::json!({})).await;
        write(&fx, "b", "t", serde_json::json!({})).await;
        let relay = fx.state.extension::<OutboxRelay>().unwrap();
        let pool = fx.state.pool().unwrap().clone();
        let mut claimed = claim(&relay, &pool, &fx.state, "tok", 10).await.unwrap();
        claimed.sort_by_key(|row| row.seq);
        release(&pool, "tok", &[claimed[1].seq]).await;
        assert_eq!(count(&fx, "attempts = 1 AND claim_token = 'tok'").await, 1);
        assert_eq!(count(&fx, "attempts = 0 AND claim_token IS NULL").await, 1);
    }

    /// A handler that panics when it makes its future (before the first
    /// poll) is a failed attempt. The relay goes on.
    #[tokio::test]
    async fn handler_that_panics_before_its_future_is_a_failure() {
        let mut handlers = OutboxHandlers::default();
        handlers.insert(
            "sync-boom",
            |_, _| -> std::future::Ready<AutumnResult<()>> {
                panic!("handler bug before the future")
            },
        );
        handlers.insert("ok", |_, _| async { Ok(()) });
        let fx = fixture(OutboxConfig::default(), handlers).await;
        write(&fx, "a", "sync-boom", serde_json::json!({})).await;
        write(&fx, "b", "ok", serde_json::json!({})).await;
        assert_eq!(drain(&fx.state, 10).await.unwrap(), 2);
        assert_eq!(
            count(&fx, "topic = 'sync-boom' AND last_error LIKE '%panicked%'").await,
            1
        );
        assert_eq!(
            count(&fx, "topic = 'ok' AND dispatched_at IS NOT NULL").await,
            1
        );
    }

    #[tokio::test]
    async fn purge_deletes_old_inbox_entries() {
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", |_, _| async { Ok(()) });
        let config = OutboxConfig {
            retention_ms: 1,
            ..OutboxConfig::default()
        };
        let fx = fixture(config, handlers).await;
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        assert!(!Inbox::new("c").seen(&mut conn, &"m".into()).await.unwrap());
        drop(conn);
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(purge(&fx.state).await.unwrap().1, 1);
    }

    #[tokio::test]
    async fn relay_worker_sends_and_stops_on_shutdown() {
        let log = Log::default();
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", logging_handler(log.clone(), Arc::default()));
        let config = OutboxConfig {
            poll_interval_ms: 5,
            ..OutboxConfig::default()
        };
        let fx = fixture(config, handlers).await;
        let shutdown = CancellationToken::new();
        let worker =
            start_relay_worker(fx.state.clone(), shutdown.clone()).expect("relay installed");

        write(&fx, "a", "t", serde_json::json!({ "n": "1" })).await;
        for _ in 0..400 {
            if !log.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(*log.lock().unwrap(), ["1"]);

        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .expect("the worker stops")
            .unwrap();
    }

    /// A write on a shard connection puts its row in the shard. The relay
    /// drains the shard pools too.
    #[tokio::test]
    async fn relay_drains_shard_pools() {
        let shard = SqliteSubstrate::new().expect("shard substrate");
        let config = crate::config::DatabaseConfig {
            shards: vec![crate::config::ShardConfig {
                name: "s1".to_owned(),
                primary_url: shard.url().to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let shards = crate::sharding::build_shard_set(
            &config,
            vec![crate::db::DatabaseTopology::primary_only(shard.pool())],
            Arc::new(crate::sharding::HashShardRouter),
        )
        .expect("shard set");
        let main = SqliteSubstrate::new().expect("substrate");
        let log = Log::default();
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", logging_handler(log.clone(), Arc::default()));
        let state = AppState::for_test()
            .with_pool(main.pool())
            .with_shards(shards);
        install(
            &state,
            &OutboxConfig {
                enabled: true,
                ..OutboxConfig::default()
            },
            handlers,
        )
        .expect("install");
        ensure_relay_schema(&state)
            .await
            .expect("schema on every pool");

        let mut conn = shard.pool().get().await.unwrap();
        Outbox::new(&state)
            .write(&mut conn, "a", "t", &serde_json::json!({ "n": "shard" }))
            .await
            .unwrap();
        drop(conn);

        assert_eq!(drain(&state, 10).await.unwrap(), 1);
        assert_eq!(*log.lock().unwrap(), ["shard"]);

        // A full app pool does not starve the shard: each pool has its own
        // budget.
        let mut conn = main.pool().get().await.unwrap();
        for _ in 0..3 {
            Outbox::new(&state)
                .write(&mut conn, "m", "t", &serde_json::json!({ "n": "main" }))
                .await
                .unwrap();
        }
        drop(conn);
        let mut conn = shard.pool().get().await.unwrap();
        Outbox::new(&state)
            .write(&mut conn, "s", "t", &serde_json::json!({ "n": "shard" }))
            .await
            .unwrap();
        drop(conn);

        assert_eq!(drain(&state, 1).await.unwrap(), 2, "one from each pool");
        let sent = log.lock().unwrap().clone();
        assert_eq!(
            sent.iter().filter(|n| *n == "shard").count(),
            2,
            "the earlier shard message and this one: {sent:?}"
        );
        assert_eq!(
            drain(&state, 10).await.unwrap(),
            2,
            "the rest of the app pool"
        );
        assert_eq!(log.lock().unwrap().len(), 5);
    }

    /// A shard that fails (here: no outbox tables) does not stop the drain or
    /// the purge of the other pools. Only a drain where every pool fails is an error.
    #[tokio::test]
    async fn a_failed_shard_does_not_block_the_other_pools() {
        let broken = SqliteSubstrate::new().expect("shard substrate");
        let config = crate::config::DatabaseConfig {
            shards: vec![crate::config::ShardConfig {
                name: "broken".to_owned(),
                primary_url: broken.url().to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let shards = crate::sharding::build_shard_set(
            &config,
            vec![crate::db::DatabaseTopology::primary_only(broken.pool())],
            Arc::new(crate::sharding::HashShardRouter),
        )
        .expect("shard set");
        let main = SqliteSubstrate::new().expect("substrate");
        ensure_schema(&main.pool())
            .await
            .expect("schema on the app pool");
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", |_, _| async { Ok(()) });
        let state = AppState::for_test()
            .with_pool(main.pool())
            .with_shards(shards);
        install(
            &state,
            &OutboxConfig {
                enabled: true,
                ..OutboxConfig::default()
            },
            handlers,
        )
        .expect("install");
        let mut conn = main.pool().get().await.unwrap();
        Outbox::new(&state)
            .write(&mut conn, "a", "t", &serde_json::json!({}))
            .await
            .unwrap();
        drop(conn);

        assert_eq!(
            drain(&state, 10).await.unwrap(),
            1,
            "the app pool still drains"
        );
        assert!(purge(&state).await.is_ok(), "the app pool still purges");
    }

    /// With shards and no app pool, the relay still installs and drains the
    /// shards.
    #[tokio::test]
    async fn relay_runs_on_shards_without_an_app_pool() {
        let shard = SqliteSubstrate::new().expect("shard substrate");
        let config = crate::config::DatabaseConfig {
            shards: vec![crate::config::ShardConfig {
                name: "only".to_owned(),
                primary_url: shard.url().to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let shards = crate::sharding::build_shard_set(
            &config,
            vec![crate::db::DatabaseTopology::primary_only(shard.pool())],
            Arc::new(crate::sharding::HashShardRouter),
        )
        .expect("shard set");
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", |_, _| async { Ok(()) });
        let state = AppState::for_test().with_shards(shards);
        assert!(state.pool().is_none());
        install(
            &state,
            &OutboxConfig {
                enabled: true,
                ..OutboxConfig::default()
            },
            handlers,
        )
        .expect("install");
        ensure_relay_schema(&state)
            .await
            .expect("schema on the shard");
        #[cfg(feature = "mail")]
        assert!(
            OutboxMailQueue::from_state(&state).is_ok(),
            "the mail queue uses the first shard"
        );
        let mut conn = shard.pool().get().await.unwrap();
        Outbox::new(&state)
            .write(&mut conn, "a", "t", &serde_json::json!({}))
            .await
            .expect("the outbox is on");
        drop(conn);

        assert_eq!(drain(&state, 10).await.unwrap(), 1);
        assert!(purge(&state).await.is_ok());
    }

    /// A shard that is down at boot does not stop the boot. The relay creates
    /// its tables when it comes back, and then drains it.
    #[tokio::test]
    async fn a_shard_down_at_boot_gets_its_tables_later() {
        let dir = tempfile::tempdir().expect("temp dir");
        let shard_dir = dir.path().join("later");
        // A file where the directory goes: the pool cannot open the database.
        std::fs::write(&shard_dir, b"").expect("block the shard");
        let shard_url = format!("sqlite:{}", shard_dir.join("shard.db").display());
        let shard_pool = crate::db::create_pool(&crate::config::DatabaseConfig {
            url: Some(shard_url.clone()),
            connect_timeout_secs: 1,
            ..Default::default()
        })
        .expect("pool")
        .expect("a url");
        let config = crate::config::DatabaseConfig {
            shards: vec![crate::config::ShardConfig {
                name: "later".to_owned(),
                primary_url: shard_url,
                ..Default::default()
            }],
            ..Default::default()
        };
        let shards = crate::sharding::build_shard_set(
            &config,
            vec![crate::db::DatabaseTopology::primary_only(
                shard_pool.clone(),
            )],
            Arc::new(crate::sharding::HashShardRouter),
        )
        .expect("shard set");
        let main = SqliteSubstrate::new().expect("substrate");
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", |_, _| async { Ok(()) });
        let state = AppState::for_test()
            .with_pool(main.pool())
            .with_shards(shards);
        install(
            &state,
            &OutboxConfig {
                enabled: true,
                ..OutboxConfig::default()
            },
            handlers,
        )
        .expect("install");

        ensure_relay_schema(&state)
            .await
            .expect("one shard down does not stop the boot");

        std::fs::remove_file(&shard_dir).expect("the shard comes back");
        assert_eq!(drain(&state, 10).await.unwrap(), 0);
        let mut conn = shard_pool.get().await.unwrap();
        Outbox::new(&state)
            .write(&mut conn, "a", "t", &serde_json::json!({}))
            .await
            .expect("the relay created the shard tables");
        drop(conn);
        assert_eq!(drain(&state, 10).await.unwrap(), 1);
    }

    /// With the outbox off, no relay sends a queued mail, so the queue does
    /// not build.
    #[cfg(feature = "mail")]
    #[tokio::test]
    async fn mail_queue_needs_the_relay() {
        let substrate = SqliteSubstrate::new().expect("substrate");
        let state = AppState::for_test().with_pool(substrate.pool());
        let Err(error) = OutboxMailQueue::from_state(&state) else {
            panic!("the queue built with no relay");
        };
        assert!(error.to_string().contains("outbox.enabled"), "{error}");
    }

    #[tokio::test]
    async fn schema_is_idempotent() {
        let fx = fixture(OutboxConfig::default(), OutboxHandlers::default()).await;
        ensure_schema(fx.state.pool().unwrap()).await.unwrap();
    }

    /// The claim reads pending rows through `idx_autumn_outbox_claim`. Without
    /// it, the claim can read each sent row that the purge has not deleted yet
    /// (#3203).
    #[tokio::test]
    async fn claim_reads_pending_rows_through_the_claim_index() {
        #[derive(diesel::QueryableByName)]
        struct Step {
            #[diesel(sql_type = Text)]
            detail: String,
        }
        let fx = fixture(OutboxConfig::default(), OutboxHandlers::default()).await;
        let mut conn = fx.state.pool().unwrap().get().await.unwrap();
        let plan: Vec<String> =
            diesel::sql_query(format!("EXPLAIN QUERY PLAN {}", claim_sql("'t'")))
                .bind::<Text, _>("token")
                .bind::<BigInt, _>(0)
                .bind::<BigInt, _>(0)
                .bind::<BigInt, _>(0)
                .bind::<BigInt, _>(1)
                .load::<Step>(&mut conn)
                .await
                .unwrap()
                .into_iter()
                .map(|step| step.detail)
                .collect();
        assert!(
            plan.iter()
                .any(|step| step.contains("USING INDEX idx_autumn_outbox_claim")),
            "{plan:#?}"
        );
    }

    /// Tables made before `idx_autumn_outbox_claim` existed get the index from
    /// `ensure_schema`.
    #[tokio::test]
    async fn ensure_schema_adds_the_claim_index_to_existing_tables() {
        #[derive(diesel::QueryableByName)]
        struct Count {
            #[diesel(sql_type = BigInt)]
            n: i64,
        }
        let fx = fixture(OutboxConfig::default(), OutboxHandlers::default()).await;
        let pool = fx.state.pool().unwrap();
        let mut conn = pool.get().await.unwrap();
        conn.batch_execute("DROP INDEX IF EXISTS idx_autumn_outbox_claim")
            .await
            .unwrap();
        drop(conn);

        ensure_schema(pool).await.unwrap();

        let mut conn = pool.get().await.unwrap();
        let index = diesel::sql_query(
            "SELECT COUNT(*) AS n FROM sqlite_master \
             WHERE type = 'index' AND name = 'idx_autumn_outbox_claim'",
        )
        .get_result::<Count>(&mut conn)
        .await
        .unwrap();
        assert_eq!(index.n, 1);
    }

    /// Edge rows for the claim. The `payload` of each row holds its expected
    /// result.
    const CLAIM_EDGES_SQL: &str = include_str!("../../tests/fixtures/outbox/claim_edges.sql");

    /// The ids that one claim takes from [`CLAIM_EDGES_SQL`], and the ids it
    /// must take. Both lists are in `seq` order.
    async fn claim_edges(with_claim_index: bool) -> (Vec<String>, Vec<String>) {
        #[derive(diesel::QueryableByName)]
        struct Id {
            #[diesel(sql_type = Text)]
            id: String,
        }
        let mut handlers = OutboxHandlers::default();
        handlers.insert("t", |_, _| async { Ok(()) });
        let fx = fixture(OutboxConfig::default(), handlers).await;
        let pool = fx.state.pool().unwrap().clone();
        let now = to_millis(fx.clock.now()).to_string();
        let mut conn = pool.get().await.unwrap();
        if !with_claim_index {
            conn.batch_execute("DROP INDEX IF EXISTS idx_autumn_outbox_claim")
                .await
                .unwrap();
        }
        conn.batch_execute(&CLAIM_EDGES_SQL.replace("__NOW__", &now))
            .await
            .unwrap();
        let expected = diesel::sql_query(
            "SELECT id FROM autumn_outbox WHERE payload = '{\"claim\":true}' ORDER BY seq",
        )
        .load::<Id>(&mut conn)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
        drop(conn);

        let relay = fx.state.extension::<OutboxRelay>().unwrap();
        let mut rows = claim(&relay, &pool, &fx.state, "relay", 100).await.unwrap();
        rows.sort_by_key(|row| row.seq);
        (rows.into_iter().map(|row| row.id).collect(), expected)
    }

    /// With and without the claim index, the claim takes only the rows that the
    /// fixture marks (#3203).
    #[tokio::test]
    async fn claim_takes_the_same_edge_rows_with_and_without_the_claim_index() {
        for with_claim_index in [true, false] {
            let (claimed, expected) = claim_edges(with_claim_index).await;
            assert_eq!(expected.len(), 5, "the fixture marks 5 rows");
            assert_eq!(claimed, expected, "with_claim_index = {with_claim_index}");
        }
    }
}

// ── Remote destinations and the inbox endpoint ──────────────────────────────

#[cfg(feature = "http-client")]
mod remote_delivery {
    use super::*;
    use crate::config::{OutboxDestinationConfig, OutboxInboxConfig};

    /// A named event: it is in the event catalogue.
    #[crate::event(name = "unit.remote.deal")]
    struct UnitDeal {
        id: i64,
    }

    fn lazy_pool() -> Pool<RuntimeConnection> {
        crate::db::create_pool(&crate::config::DatabaseConfig {
            primary_url: Some(crate::test_urls::primary("unused")),
            ..crate::config::DatabaseConfig::default()
        })
        .expect("pool builds")
        .expect("url present => Some(pool)")
    }

    fn remote(topics: &[&str]) -> OutboxConfig {
        let mut config = OutboxConfig {
            enabled: true,
            ..OutboxConfig::default()
        };
        config.destinations.insert(
            "marketing".to_owned(),
            OutboxDestinationConfig {
                url: "http://marketing/_autumn/inbox".to_owned(),
                signing_secret: Some("unit-secret-0123456789abcdef0123".to_owned()),
                topics: topics.iter().map(|topic| (*topic).to_owned()).collect(),
            },
        );
        config
    }

    #[test]
    fn inbox_signature_uses_the_autumn_signature_scheme() {
        let header = inbox_signature("k", 1_700_000_000, "{\"a\":1}");
        let expected = crate::security::config::hmac_sha256_hex(b"k", b"1700000000.{\"a\":1}");
        assert_eq!(header, format!("t=1700000000,v1={expected}"));
    }

    #[test]
    fn named_event_is_in_the_catalogue() {
        let _ = UnitDeal { id: 1 }.id;
        assert!(crate::events::event_contract("unit.remote.deal").is_some());
        assert!(crate::events::event_contract("unit.remote.nothing").is_none());
    }

    #[test]
    fn relay_routes_destination_topics_to_the_remote_handler() {
        let state = AppState::for_test().with_pool(lazy_pool());
        install(
            &state,
            &remote(&["unit.remote.deal"]),
            OutboxHandlers::default(),
        )
        .expect("install");
        let relay = state.extension::<OutboxRelay>().expect("relay");
        assert!(relay.handles("unit.remote.deal"));
        assert!(relay.topics_in_list.contains("'unit.remote.deal'"));
    }

    #[test]
    fn destination_topic_must_be_a_named_event() {
        let state = AppState::for_test().with_pool(lazy_pool());
        let error = install(
            &state,
            &remote(&["unit.remote.typo"]),
            OutboxHandlers::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("unit.remote.typo"), "{error}");
        assert!(error.contains("#[event(name"), "{error}");
        assert!(state.extension::<OutboxRelay>().is_none());
    }

    #[test]
    fn topic_cannot_be_local_and_remote() {
        let state = AppState::for_test().with_pool(lazy_pool());
        let mut handlers = OutboxHandlers::default();
        handlers.insert("unit.remote.deal", |_, _| async { Ok(()) });
        let error = install(&state, &remote(&["unit.remote.deal"]), handlers)
            .unwrap_err()
            .to_string();
        assert!(error.contains("outbox_handler"), "{error}");
    }

    #[test]
    fn inbox_installs_its_verifier() {
        let state = AppState::for_test().with_pool(lazy_pool());
        let config = OutboxConfig {
            enabled: true,
            inbox: OutboxInboxConfig {
                enabled: true,
                signing_secret: Some("unit-secret-0123456789abcdef0123".to_owned()),
                ..OutboxInboxConfig::default()
            },
            ..OutboxConfig::default()
        };
        install(&state, &config, OutboxHandlers::default()).expect("install");
        assert!(state.extension::<remote::InboxVerifier>().is_some());
        assert!(
            state
                .extension::<OutboxRelay>()
                .expect("relay")
                .handles(TOPIC_INBOX),
            "the receiver relay runs the listeners"
        );
    }
}
