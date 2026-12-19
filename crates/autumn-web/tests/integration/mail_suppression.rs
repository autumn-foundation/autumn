//! End-to-end coverage for the mail suppression list (issue #1247): a hard
//! bounce or complaint records an address in a `SuppressionStore`, and a later
//! `Mailer::send()` to that address is skipped (zero transport attempts) while
//! other recipients still deliver. Also covers the `Manual` reason, the
//! `unsuppress` escape hatch, the `Mail::ignore_suppression()` bypass for
//! critical mail, and the `AllRecipientsSuppressed` outcome.
#![cfg(feature = "mail")]

use std::sync::{Arc, Mutex};

use autumn_web::config::AutumnConfig;
use autumn_web::mail::suppression::{
    InMemorySuppressionStore, SuppressionReason, SuppressionStore, SuppressionStoreHandle,
    suppressed_skips,
};
use autumn_web::mail::{Mail, MailError, MailTransport, Mailer};
use autumn_web::prelude::*;
use autumn_web::test::TestApp;

/// Transport double that records every recipient it is asked to deliver to, so
/// tests can assert on the exact set of addresses that reached the wire.
#[derive(Clone, Default)]
struct RecordingTransport {
    sent_to: Arc<Mutex<Vec<String>>>,
}

impl RecordingTransport {
    fn recipients(&self) -> Vec<String> {
        self.sent_to.lock().expect("lock").clone()
    }

    fn count(&self) -> usize {
        self.sent_to.lock().expect("lock").len()
    }
}

impl MailTransport for RecordingTransport {
    fn send<'a>(
        &'a self,
        mail: Mail,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), MailError>> + Send + 'a>>
    {
        Box::pin(async move {
            {
                let mut guard = self.sent_to.lock().expect("lock");
                guard.extend(mail.to.iter().cloned());
            }
            Ok(())
        })
    }
}

fn mail_to(addr: &str) -> Mail {
    Mail::builder()
        .from("app@example.com")
        .to(addr)
        .subject("Hello")
        .text("Body")
        .build()
        .expect("valid mail")
}

#[tokio::test]
async fn suppressed_recipient_is_skipped_and_others_deliver() {
    // Success metric (issue #1247): bounce a@x.com, then a later send() to
    // a@x.com is skipped (0 transport calls) while b@x.com still delivers.
    let store = InMemorySuppressionStore::new();
    store
        .suppress("a@x.com", SuppressionReason::HardBounce)
        .await
        .expect("suppress");

    let transport = RecordingTransport::default();
    let mailer = Mailer::with_transport(transport.clone())
        .with_suppression(SuppressionStoreHandle::new(store));

    // Suppressed recipient: skipped, not an error, zero transport attempts.
    let before = suppressed_skips();
    let outcome = mailer.send(mail_to("a@x.com")).await;
    assert!(
        matches!(outcome, Err(MailError::AllRecipientsSuppressed)),
        "sole suppressed recipient yields AllRecipientsSuppressed, got {outcome:?}"
    );
    assert_eq!(transport.count(), 0, "no transport attempt for a@x.com");
    assert!(
        suppressed_skips() > before,
        "skip is observable via the counter"
    );

    // Non-suppressed recipient still delivers.
    mailer.send(mail_to("b@x.com")).await.expect("b delivers");
    assert_eq!(transport.recipients(), vec!["b@x.com".to_owned()]);
}

#[tokio::test]
async fn partial_suppression_delivers_survivors_only() {
    let store = InMemorySuppressionStore::new();
    store
        .suppress("bounced@x.com", SuppressionReason::Complaint)
        .await
        .expect("suppress");

    let transport = RecordingTransport::default();
    let mailer = Mailer::with_transport(transport.clone())
        .with_suppression(SuppressionStoreHandle::new(store));

    let mail = Mail::builder()
        .from("app@example.com")
        .to("bounced@x.com")
        .to("ok@x.com")
        .subject("Hi")
        .text("Body")
        .build()
        .expect("valid mail");
    mailer.send(mail).await.expect("survivors deliver");

    assert_eq!(transport.recipients(), vec!["ok@x.com".to_owned()]);
}

#[tokio::test]
async fn unsuppress_reopens_delivery() {
    let store = InMemorySuppressionStore::new();
    store
        .suppress("gone@x.com", SuppressionReason::Manual)
        .await
        .expect("suppress");
    assert!(store.is_suppressed("gone@x.com").await.expect("query"));

    store.unsuppress("gone@x.com").await.expect("unsuppress");
    assert!(!store.is_suppressed("gone@x.com").await.expect("query"));

    let transport = RecordingTransport::default();
    let mailer = Mailer::with_transport(transport.clone())
        .with_suppression(SuppressionStoreHandle::new(store));
    mailer.send(mail_to("gone@x.com")).await.expect("delivers");
    assert_eq!(transport.recipients(), vec!["gone@x.com".to_owned()]);
}

#[tokio::test]
async fn ignore_suppression_bypasses_the_list() {
    // Critical mail (password reset, MFA) must be deliverable even to a
    // suppressed address when the sender opts out deliberately.
    let store = InMemorySuppressionStore::new();
    store
        .suppress("locked@x.com", SuppressionReason::HardBounce)
        .await
        .expect("suppress");

    let transport = RecordingTransport::default();
    let mailer = Mailer::with_transport(transport.clone())
        .with_suppression(SuppressionStoreHandle::new(store));

    let mail = Mail::builder()
        .from("app@example.com")
        .to("locked@x.com")
        .subject("Reset your password")
        .text("Click here")
        .ignore_suppression()
        .build()
        .expect("valid mail");
    mailer.send(mail).await.expect("critical mail bypasses");
    assert_eq!(transport.recipients(), vec!["locked@x.com".to_owned()]);
}

#[tokio::test]
async fn address_matching_is_case_and_display_name_insensitive() {
    let store = InMemorySuppressionStore::new();
    store
        .suppress("Bounced@X.com", SuppressionReason::HardBounce)
        .await
        .expect("suppress");

    let transport = RecordingTransport::default();
    let mailer = Mailer::with_transport(transport.clone())
        .with_suppression(SuppressionStoreHandle::new(store));

    // Formatted "Name <addr>" with different case must still match.
    let outcome = mailer.send(mail_to("Ada <bounced@x.com>")).await;
    assert!(matches!(outcome, Err(MailError::AllRecipientsSuppressed)));
    assert_eq!(transport.count(), 0);
}

#[tokio::test]
async fn mailer_without_store_delivers_everything() {
    let transport = RecordingTransport::default();
    let mailer = Mailer::with_transport(transport.clone());
    mailer
        .send(mail_to("anyone@x.com"))
        .await
        .expect("delivers");
    assert_eq!(transport.recipients(), vec!["anyone@x.com".to_owned()]);
}

/// Detect -> suppress -> skip loop, driven by the provided inbound handler that
/// turns a parsed provider bounce webhook into a suppression entry.
#[cfg(feature = "inbound-mail")]
#[tokio::test]
async fn inbound_bounce_closes_the_loop() {
    use autumn_web::inbound_mail::InboundEmail;
    use autumn_web::mail::suppression::record_inbound;

    let handle = SuppressionStoreHandle::new(InMemorySuppressionStore::new());

    // Simulate a parsed Mailgun bounce webhook for a@x.com.
    let mut email = InboundEmail {
        from: "mailer-daemon@x.com".to_owned(),
        to: vec!["inbound@app.example".to_owned()],
        cc: vec![],
        subject: "Delivery failure".to_owned(),
        text_body: None,
        html_body: None,
        headers: std::collections::HashMap::default(),
        attachments: vec![],
        spam_report: None,
        raw: bytes::Bytes::default(),
        plus_token: None,
        is_bounce: true,
        bounced_address: Some("a@x.com".to_owned()),
        complained_address: None,
    };

    // One-call wiring: hand the parsed bounce to the provided handler.
    record_inbound(handle.inner().as_ref(), &email)
        .await
        .expect("record bounce");
    assert!(
        handle
            .inner()
            .is_suppressed("a@x.com")
            .await
            .expect("query"),
        "bounce recorded a@x.com"
    );

    // A later send() to a@x.com is skipped; b@x.com still delivers.
    let transport = RecordingTransport::default();
    let mailer = Mailer::with_transport(transport.clone()).with_suppression(handle.clone());
    let outcome = mailer.send(mail_to("a@x.com")).await;
    assert!(matches!(outcome, Err(MailError::AllRecipientsSuppressed)));
    mailer.send(mail_to("b@x.com")).await.expect("b delivers");
    assert_eq!(transport.recipients(), vec!["b@x.com".to_owned()]);

    // Security: an inbound *spam verdict* (X-Mailgun-Sflag) is NOT an outbound
    // complaint and carries no complainant address — record_inbound must
    // suppress NOTHING here, and in particular must never suppress `email.to`
    // (the app's own inbound address). Otherwise anyone able to POST the inbound
    // endpoint could knock arbitrary recipients off future sends.
    email.is_bounce = false;
    email.bounced_address = None;
    email.spam_report = Some(autumn_web::inbound_mail::SpamReport {
        score: Some(9.9),
        verdict: Some("yes".to_owned()),
    });
    email.to = vec!["inbound@app.example".to_owned()];
    record_inbound(handle.inner().as_ref(), &email)
        .await
        .expect("spam verdict is a safe no-op");
    assert!(
        !handle
            .inner()
            .is_suppressed("inbound@app.example")
            .await
            .expect("query"),
        "inbound spam verdict must NOT suppress the app's own inbound address"
    );

    // A genuine FBL complaint carries the outbound complainant in
    // `complained_address`; that — and only that — is suppressed.
    email.spam_report = None;
    email.to = vec!["inbound@app.example".to_owned()];
    email.complained_address = Some("c@x.com".to_owned());
    record_inbound(handle.inner().as_ref(), &email)
        .await
        .expect("record complaint");
    assert!(
        handle
            .inner()
            .is_suppressed("c@x.com")
            .await
            .expect("query"),
        "genuine complaint suppresses the complainant address"
    );
    assert!(
        !handle
            .inner()
            .is_suppressed("inbound@app.example")
            .await
            .expect("query"),
        "complaint must never suppress email.to"
    );
}

// ── TestApp harness carries the custom suppression store (issue #1247) ─────────
// Regression guard: a bounce/complaint store registered on the builder must be
// consulted by the mailer that TestApp builds — otherwise apps/plugins wiring a
// PgSuppressionStore would silently test against the in-memory default and hide
// production failures.

fn count_emls(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |rd| {
        rd.filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("eml"))
            .count()
    })
}

#[get("/send-blocked")]
async fn send_to_suppressed(mailer: Mailer) -> &'static str {
    let mail = Mail::builder()
        .to("blocked@example.com")
        .subject("Hi")
        .text("Body")
        .build()
        .expect("valid mail");
    match mailer.send(mail).await {
        Err(MailError::AllRecipientsSuppressed) => "suppressed",
        Ok(()) => "delivered",
        Err(_) => "error",
    }
}

#[get("/send-ok")]
async fn send_to_deliverable(mailer: Mailer) -> &'static str {
    let mail = Mail::builder()
        .to("ok@example.com")
        .subject("Hi")
        .text("Body")
        .build()
        .expect("valid mail");
    match mailer.send(mail).await {
        Ok(()) => "delivered",
        Err(MailError::AllRecipientsSuppressed) => "suppressed",
        Err(_) => "error",
    }
}

#[tokio::test]
async fn custom_mail_suppression_store_is_consulted_under_testapp() {
    let dir = tempfile::tempdir().expect("tempdir");

    // A store with a pre-suppressed address, registered on the builder.
    let store = InMemorySuppressionStore::new();
    store
        .suppress("blocked@example.com", SuppressionReason::HardBounce)
        .await
        .expect("suppress");

    let mut config = AutumnConfig {
        profile: Some("dev".to_owned()),
        ..AutumnConfig::default()
    };
    config.mail.transport = autumn_web::mail::Transport::File;
    config.mail.file_dir = dir.path().to_path_buf();
    config.mail.from = Some("Autumn <noreply@example.com>".to_owned());

    let client = TestApp::new()
        .config(config)
        .with_mail_suppression_store(store)
        .routes(routes![send_to_suppressed, send_to_deliverable])
        .build();

    // Suppressed recipient: the TestApp-built mailer must skip it (no .eml).
    client
        .get("/send-blocked")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("suppressed");
    assert_eq!(
        count_emls(dir.path()),
        0,
        "custom suppression store on the builder must be consulted under TestApp"
    );

    // A non-suppressed recipient still delivers through the same mailer.
    client
        .get("/send-ok")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("delivered");
    assert_eq!(
        count_emls(dir.path()),
        1,
        "deliverable recipient is written"
    );
}

// ── PgSuppressionStore against a real Postgres ────────────────────────────────

/// `PgSuppressionStore` answers a whole recipient list at once: canonical
/// matching (case, display name), duplicates, survivors in order, and an empty
/// list, against the table its docs tell apps to create.
#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn pg_store_filters_a_multi_recipient_send_in_one_lookup() {
    use autumn_web::mail::suppression::PgSuppressionStore;
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;
    use diesel_async::{AsyncPgConnection, RunQueryDsl};
    use testcontainers::runners::AsyncRunner;
    use testcontainers_modules::postgres::Postgres;

    let container = Postgres::default().start().await.expect("start postgres");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(2).build().expect("pool");
    {
        let mut conn = pool.get().await.expect("conn");
        diesel::sql_query(
            "CREATE TABLE mail_suppressions (\
                address TEXT PRIMARY KEY, reason TEXT NOT NULL, \
                suppressed_at TIMESTAMPTZ NOT NULL DEFAULT now())",
        )
        .execute(&mut conn)
        .await
        .expect("create table");
    }

    let store = PgSuppressionStore::new(pool);
    store
        .suppress("Bounced@X.com", SuppressionReason::HardBounce)
        .await
        .expect("suppress");
    store
        .suppress("complained@x.com", SuppressionReason::Complaint)
        .await
        .expect("suppress");

    let hits = store
        .is_suppressed_many(&[
            "ok@x.com",
            "Ada <bounced@x.com>",
            "COMPLAINED@x.com",
            "bounced@x.com",
            "other@x.com",
        ])
        .await
        .expect("batch lookup");
    assert_eq!(
        hits,
        std::collections::HashSet::from([
            "bounced@x.com".to_owned(),
            "complained@x.com".to_owned()
        ])
    );
    assert!(
        store
            .is_suppressed_many(&[])
            .await
            .expect("empty")
            .is_empty()
    );
    assert!(store.is_suppressed("BOUNCED@x.com").await.expect("single"));

    let transport = RecordingTransport::default();
    let mailer = Mailer::with_transport(transport.clone())
        .with_suppression(SuppressionStoreHandle::new(store.clone()));
    let mail = Mail::builder()
        .from("app@example.com")
        .to("first@x.com")
        .to("Ada <Bounced@x.com>")
        .to("second@x.com")
        .to("complained@x.com")
        .to("first@x.com")
        .subject("Team update")
        .text("Body")
        .build()
        .expect("valid mail");
    mailer.send(mail).await.expect("survivors deliver");
    assert_eq!(
        transport.recipients(),
        ["first@x.com", "second@x.com", "first@x.com"]
    );

    let outcome = mailer
        .send(
            Mail::builder()
                .from("app@example.com")
                .to("bounced@x.com")
                .to("complained@x.com")
                .subject("Hi")
                .text("Body")
                .build()
                .expect("valid mail"),
        )
        .await;
    assert!(
        matches!(outcome, Err(MailError::AllRecipientsSuppressed)),
        "{outcome:?}"
    );
}
