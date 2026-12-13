//! The custom-domain orchestrator: verify, issue, renew, offboard (#1635).
//!
//! Drives [`CustomDomainTask`] one tick at a time against fake
//! [`DomainVerifier`] / [`DomainIssuer`] seams, so the *policy* — what gets
//! ordered, when, and what happens after a failure — is asserted without a CA
//! and without wall-clock waits. The ACME wire protocol is covered by
//! `acme_end_to_end.rs`; what a real order does is not re-tested here.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use autumn_web::acme::store::{AcmeStore as _, CertId, FsAcmeStore};

use autumn_web::acme::tenant_domains::CustomDomainTask;
use autumn_web::custom_domain::CustomDomainStore as _;
use autumn_web::custom_domain::{
    CustomDomainCertCache, CustomDomainRegistry, DomainIssuer, DomainStatus, DomainVerifier,
    ExpectedIngress, IssuanceLimiter, IssuedCertificate, MemoryCustomDomainStore, ObservedTarget,
    ObservedTxt,
};
use futures::future::BoxFuture;

use super::tls_support::{CERT_PEM, KEY_PEM, RENEWED_CERT_PEM, RENEWED_KEY_PEM};

const NOW: i64 = 1_800_000_000;

// ── Seams ────────────────────────────────────────────────────────────────

/// A verifier answering from a fixed table; anything absent does not resolve.
///
/// TXT answers come from [`publish`](Self::publish), and a name nothing was
/// published at answers empty.
#[derive(Debug)]
struct TableVerifier {
    targets: HashMap<String, ObservedTarget>,
    txt: Mutex<HashMap<String, Vec<String>>>,
}

impl TableVerifier {
    fn new(entries: &[(&str, ObservedTarget)]) -> Arc<Self> {
        Arc::new(Self {
            targets: entries
                .iter()
                .map(|(host, target)| ((*host).to_owned(), target.clone()))
                .collect(),
            txt: Mutex::new(HashMap::new()),
        })
    }

    /// Publish `value` as the only TXT value at `hostname`'s ownership record.
    fn publish(&self, hostname: &str, value: &str) {
        self.txt.lock().unwrap().insert(
            format!("_autumn-challenge.{hostname}"),
            vec![value.to_owned()],
        );
    }
}

impl DomainVerifier for TableVerifier {
    fn observe<'a>(&'a self, hostname: &'a str) -> BoxFuture<'a, ObservedTarget> {
        Box::pin(async move {
            self.targets
                .get(hostname)
                .cloned()
                .unwrap_or(ObservedTarget::None)
        })
    }

    fn observe_txt<'a>(&'a self, name: &'a str) -> BoxFuture<'a, ObservedTxt> {
        Box::pin(async move {
            ObservedTxt::Values(
                self.txt
                    .lock()
                    .unwrap()
                    .get(name)
                    .cloned()
                    .unwrap_or_default(),
            )
        })
    }
}

/// Wraps a verifier so every registration's owner has published its current
/// token. The tests that predate #2642 assert other policy, so this keeps the
/// ownership gate open for them; the #2642 tests use a bare verifier.
struct OwnerPublishes {
    inner: Arc<dyn DomainVerifier>,
    registry: Arc<CustomDomainRegistry>,
}

impl DomainVerifier for OwnerPublishes {
    fn observe<'a>(&'a self, hostname: &'a str) -> BoxFuture<'a, ObservedTarget> {
        self.inner.observe(hostname)
    }

    fn observe_txt<'a>(&'a self, name: &'a str) -> BoxFuture<'a, ObservedTxt> {
        Box::pin(async move {
            let token = name
                .strip_prefix("_autumn-challenge.")
                .and_then(|host| self.registry.get(host))
                .and_then(|d| d.verification_token);
            ObservedTxt::Values(token.into_iter().collect())
        })
    }
}

fn owner_publishes(
    inner: Arc<dyn DomainVerifier>,
    registry: &Arc<CustomDomainRegistry>,
) -> Arc<dyn DomainVerifier> {
    Arc::new(OwnerPublishes {
        inner,
        registry: Arc::clone(registry),
    })
}

/// An issuer that records every hostname it was asked about and fails for the
/// hostnames named in `failing`.
///
/// With `heal_after` set, a named hostname fails only its first `heal_after`
/// attempts and succeeds afterwards — enough to drive a failure-then-recovery
/// sequence without a second issuer.
#[derive(Debug)]
struct ScriptedIssuer {
    calls: Mutex<Vec<String>>,
    failing: Vec<String>,
    heal_after: usize,
    count: AtomicUsize,
}

impl ScriptedIssuer {
    fn new(failing: &[&str]) -> Arc<Self> {
        Self::healing(failing, usize::MAX)
    }

    fn healing(failing: &[&str], heal_after: usize) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            failing: failing.iter().map(|h| (*h).to_owned()).collect(),
            heal_after,
            count: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

impl DomainIssuer for ScriptedIssuer {
    fn issue<'a>(&'a self, hostname: &'a str) -> BoxFuture<'a, Result<IssuedCertificate, String>> {
        Box::pin(async move {
            let attempts = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(hostname.to_owned());
                calls.iter().filter(|h| *h == hostname).count()
            };
            self.count.fetch_add(1, Ordering::SeqCst);
            if self.failing.iter().any(|h| h == hostname) && attempts <= self.heal_after {
                return Err("the CA rejected the order".to_owned());
            }
            Ok(IssuedCertificate {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            })
        })
    }
}

// ── Harness ──────────────────────────────────────────────────────────────

struct Harness {
    task: CustomDomainTask,
    store: Arc<FsAcmeStore>,
    registry: Arc<CustomDomainRegistry>,
    cache: Arc<CustomDomainCertCache>,
    alerts: Arc<Mutex<Vec<String>>>,
    recovered: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

fn harness(verifier: Arc<dyn DomainVerifier>, issuer: Arc<dyn DomainIssuer>) -> Harness {
    harness_with_limiter(verifier, issuer, IssuanceLimiter::new(5, 50, 300, 86_400))
}

fn harness_with_limiter(
    verifier: Arc<dyn DomainVerifier>,
    issuer: Arc<dyn DomainIssuer>,
    limiter: IssuanceLimiter,
) -> Harness {
    build_harness(verifier, issuer, limiter, true)
}

/// A harness whose verifier answers TXT exactly as given, for the #2642 tests.
fn strict_harness(verifier: Arc<dyn DomainVerifier>, issuer: Arc<dyn DomainIssuer>) -> Harness {
    build_harness(
        verifier,
        issuer,
        IssuanceLimiter::new(5, 50, 300, 86_400),
        false,
    )
}

fn build_harness(
    verifier: Arc<dyn DomainVerifier>,
    issuer: Arc<dyn DomainIssuer>,
    limiter: IssuanceLimiter,
    owners_publish: bool,
) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let store_out = Arc::clone(&store);
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(MemoryCustomDomainStore::new()),
        100,
    ));
    // `load()` marks the registry hydrated, which the retention prune requires
    // before it will delete anything.
    futures::executor::block_on(registry.load()).unwrap();
    let verifier = if owners_publish {
        owner_publishes(verifier, &registry)
    } else {
        verifier
    };
    let cache = Arc::new(CustomDomainCertCache::new(8));
    let alerts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&alerts);
    let recovered: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recovered_out = Arc::clone(&recovered);
    let task = CustomDomainTask {
        registry: Arc::clone(&registry),
        cache: Arc::clone(&cache),
        certs: Arc::clone(&store) as Arc<dyn autumn_web::acme::store::AcmeStore>,
        provider: autumn_web::tls::crypto_provider(),
        verifier,
        issuer,
        limiter: Arc::new(limiter),
        ingress: ExpectedIngress {
            hostname: Some("ingress.myapp.com".to_owned()),
            ipv4: vec!["203.0.113.10".parse().unwrap()],
            ipv6: vec![],
        },
        renew_before_days: 30,
        reporter: Arc::new(move |message: String| sink.lock().unwrap().push(message)),
        recovery: Some(Arc::new({
            let sink = Arc::clone(&recovered);
            move || sink.lock().unwrap().push("recovered".to_owned())
        })),
        coordinator: Arc::new(autumn_web::scheduler::InProcessSchedulerCoordinator::new(
            "test-replica",
        )),
        leadership_degraded: false,
        cert_store_paths: Some(store),
        retained_cert_ids: HashSet::new(),
    };
    Harness {
        task,
        store: store_out,
        registry,
        cache,
        alerts,
        recovered: recovered_out,
        _dir: dir,
    }
}

/// A task over caller-supplied stores, for the restart and scale tests.
fn task_over(
    registry: Arc<CustomDomainRegistry>,
    cache: Arc<CustomDomainCertCache>,
    certs: Arc<FsAcmeStore>,
    verifier: Arc<dyn DomainVerifier>,
    issuer: Arc<dyn DomainIssuer>,
) -> CustomDomainTask {
    CustomDomainTask {
        verifier: owner_publishes(verifier, &registry),
        registry,
        cache,
        certs: Arc::clone(&certs) as Arc<dyn autumn_web::acme::store::AcmeStore>,
        provider: autumn_web::tls::crypto_provider(),
        issuer,
        limiter: Arc::new(IssuanceLimiter::new(5, 5000, 300, 86_400)),
        ingress: ExpectedIngress {
            hostname: Some("ingress.myapp.com".to_owned()),
            ipv4: vec!["203.0.113.10".parse().unwrap()],
            ipv6: vec![],
        },
        renew_before_days: 30,
        reporter: Arc::new(|_| {}),
        recovery: None,
        coordinator: Arc::new(autumn_web::scheduler::InProcessSchedulerCoordinator::new(
            "test-replica",
        )),
        leadership_degraded: false,
        cert_store_paths: Some(certs),
        retained_cert_ids: HashSet::new(),
    }
}

fn points_here() -> ObservedTarget {
    ObservedTarget::Addresses(vec!["203.0.113.10".parse().unwrap()])
}

fn points_elsewhere() -> ObservedTarget {
    ObservedTarget::Addresses(vec!["198.51.100.7".parse().unwrap()])
}

// ── AC1/AC2: verification gates issuance ─────────────────────────────────

#[tokio::test]
async fn a_verified_domain_is_issued_activated_and_served() {
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    // A domain that verifies is ordered in the SAME tick: DNS has just been
    // proven, so waiting a poll interval would only delay time-to-active.
    h.task.tick(NOW).await;
    let active = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(active.status, DomainStatus::Active);
    assert!(active.cert_not_after_unix.is_some());
    assert_eq!(issuer.calls(), vec!["app.clientco.com".to_owned()]);

    // The certificate is both served and persisted, so a restart re-serves it.
    assert!(h.cache.get("app.clientco.com").is_some());
    let stored = h
        .task
        .certs
        .load_cert(&CertId::from_domains(&["app.clientco.com".to_owned()]))
        .await
        .unwrap();
    assert!(stored.is_some(), "the issued certificate must be persisted");
}

#[tokio::test]
async fn a_domain_pointing_elsewhere_is_never_ordered() {
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_elsewhere())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    for tick in 0..5 {
        h.task.tick(NOW + tick * 100_000).await;
    }

    let record = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(record.status, DomainStatus::PendingDns);
    assert!(
        record
            .failure_reason
            .as_deref()
            .unwrap()
            .contains("198.51.100.7"),
        "the status must explain why: {record:?}"
    );
    assert_eq!(
        issuer.count(),
        0,
        "zero ACME orders for an unverified domain"
    );
}

#[tokio::test]
async fn an_unresolved_domain_says_so_without_ordering() {
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;

    let record = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(record.status, DomainStatus::PendingDns);
    assert!(
        record
            .failure_reason
            .as_deref()
            .unwrap()
            .contains("resolve")
    );
    assert_eq!(issuer.count(), 0);
}

// ── AC4/AC5: budgets, backoff, isolation ─────────────────────────────────

#[tokio::test]
async fn a_failing_domain_backs_off_and_leaves_its_neighbours_alone() {
    let issuer = ScriptedIssuer::new(&["bad.clientco.com"]);
    let h = harness(
        TableVerifier::new(&[
            ("bad.clientco.com", points_here()),
            ("good.clientco.com", points_here()),
        ]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("bad.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.registry
        .register("good.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await; // verify and order both

    let bad = h.registry.get("bad.clientco.com").unwrap();
    assert_eq!(bad.status, DomainStatus::Verified);
    assert_eq!(bad.consecutive_failures, 1);
    assert_eq!(bad.next_attempt_unix, Some(NOW + 300));

    let good = h.registry.get("good.clientco.com").unwrap();
    assert_eq!(
        good.status,
        DomainStatus::Active,
        "one tenant's failure must not stop another's issuance"
    );
    assert!(h.cache.get("good.clientco.com").is_some());

    // The alert names the domain AND the tenant.
    let alerts = h.alerts.lock().unwrap().clone();
    assert!(
        alerts
            .iter()
            .any(|a| a.contains("bad.clientco.com") && a.contains("tenant-a")),
        "{alerts:?}"
    );

    // Inside its backoff the failed domain is not retried.
    let before = issuer.count();
    h.task.tick(NOW + 2).await;
    assert_eq!(
        issuer.count(),
        before,
        "a backed-off domain must not re-order"
    );

    // Past the backoff it is.
    h.task.tick(NOW + 301).await;
    assert_eq!(issuer.count(), before + 1);
}

#[tokio::test]
async fn a_spent_issuance_budget_defers_the_order_without_contacting_the_ca() {
    let issuer = ScriptedIssuer::new(&[]);
    // Zero global headroom: the budget refuses before any order is placed.
    let limiter = IssuanceLimiter::new(5, 1, 300, 86_400);
    limiter.record_attempt("someone.else.com", NOW);
    let h = harness_with_limiter(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
        limiter,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;

    assert_eq!(issuer.count(), 0, "a spent budget must not reach the CA");
    let record = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(record.status, DomainStatus::Verified);
    assert!(
        record.failure_reason.as_deref().unwrap().contains("budget"),
        "{record:?}"
    );
}

#[tokio::test]
async fn a_budget_deferral_is_not_counted_as_an_issuance_failure() {
    let issuer = ScriptedIssuer::new(&[]);
    let limiter = IssuanceLimiter::new(5, 1, 300, 86_400);
    limiter.record_attempt("someone.else.com", NOW);
    let h = harness_with_limiter(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
        limiter,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;

    // No order went out, so there is no failure to back off from: the retry is
    // scheduled for when the budget window rolls, not by the failure schedule.
    let record = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(issuer.count(), 0);
    assert_eq!(record.consecutive_failures, 0, "{record:?}");
    assert_eq!(record.next_attempt_unix, Some(NOW + 3600), "{record:?}");

    // Once the window has rolled the domain orders on the next pass.
    h.task.tick(NOW + 3600).await;
    assert_eq!(issuer.count(), 1);
    assert_eq!(
        h.registry.get("app.clientco.com").unwrap().status,
        DomainStatus::Active
    );
}

/// An issuer whose every order takes `secs` and then fails.
struct SlowFailingIssuer {
    secs: u64,
}

impl DomainIssuer for SlowFailingIssuer {
    fn issue<'a>(&'a self, _hostname: &'a str) -> BoxFuture<'a, Result<IssuedCertificate, String>> {
        Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_secs(self.secs)).await;
            Err("the CA rejected the order".to_owned())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_pass_stamps_each_order_and_backoff_with_the_time_it_actually_ran() {
    let h = harness(
        TableVerifier::new(&[
            ("a.clientco.com", points_here()),
            ("b.clientco.com", points_here()),
        ]),
        Arc::new(SlowFailingIssuer { secs: 1000 }),
    );
    for host in ["a.clientco.com", "b.clientco.com"] {
        h.registry.register(host, "tenant-a", NOW).await.unwrap();
    }

    h.task.tick(NOW).await;

    // Orders run one after another, each taking 1000s. The first starts at NOW
    // and fails at NOW+1000; the second starts at NOW+1000 and fails at
    // NOW+2000. Stamping both with the pass's start time would age the second
    // order's budget entry early and put its retry (300s backoff) at NOW+300,
    // already in the past, so the next pass would go straight back to the CA.
    let mut attempts: Vec<i64> = ["a.clientco.com", "b.clientco.com"]
        .iter()
        .flat_map(|h2| h.registry.get(h2).unwrap().issuance_attempts_unix)
        .collect();
    attempts.sort_unstable();
    assert_eq!(attempts, vec![NOW, NOW + 1000]);
    let mut retries: Vec<i64> = ["a.clientco.com", "b.clientco.com"]
        .iter()
        .map(|h2| h.registry.get(h2).unwrap().next_attempt_unix.unwrap())
        .collect();
    retries.sort_unstable();
    assert_eq!(retries, vec![NOW + 1000 + 300, NOW + 2000 + 300]);
}

#[tokio::test]
async fn the_issuance_budget_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let backing = Arc::new(MemoryCustomDomainStore::new());
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::clone(&backing) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    ));
    registry.load().await.unwrap();
    let cache = Arc::new(CustomDomainCertCache::new(8));
    let issuer = ScriptedIssuer::new(&[]);
    let verifier = TableVerifier::new(&[
        ("first.clientco.com", points_here()),
        ("second.clientco.com", points_here()),
    ]);

    // First process: one order uses the deployment's whole hourly budget.
    let mut before = task_over(
        Arc::clone(&registry),
        Arc::clone(&cache),
        Arc::clone(&certs),
        Arc::clone(&verifier) as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    before.limiter = Arc::new(IssuanceLimiter::new(5, 1, 300, 86_400));
    registry
        .register("first.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    before.tick(NOW).await;
    assert_eq!(issuer.count(), 1);
    assert_eq!(
        registry
            .get("first.clientco.com")
            .unwrap()
            .issuance_attempts_unix,
        vec![NOW],
        "the attempt must be on the stored record"
    );

    // Restart: a new process over the same durable records and an EMPTY limiter.
    let restarted = Arc::new(CustomDomainRegistry::new(
        backing as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    ));
    restarted.load().await.unwrap();
    let mut after = task_over(
        Arc::clone(&restarted),
        cache,
        certs,
        verifier as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    after.limiter = Arc::new(IssuanceLimiter::new(5, 1, 300, 86_400));
    after.hydrate_limiter(NOW + 10).await;
    restarted
        .register("second.clientco.com", "tenant-b", NOW + 10)
        .await
        .unwrap();

    after.tick(NOW + 10).await;

    assert_eq!(
        issuer.count(),
        1,
        "a restart must not hand the ACME account a fresh quota"
    );
    let second = restarted.get("second.clientco.com").unwrap();
    assert_eq!(second.consecutive_failures, 0, "{second:?}");
    assert!(
        second.failure_reason.as_deref().unwrap().contains("budget"),
        "{second:?}"
    );
}

#[tokio::test]
async fn an_offboarded_domains_order_still_counts_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let backing = Arc::new(MemoryCustomDomainStore::new());
    let store = || Arc::clone(&backing) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>;
    let registry = Arc::new(CustomDomainRegistry::new(store(), 100));
    registry.load().await.unwrap();
    let cache = Arc::new(CustomDomainCertCache::new(8));
    let issuer = ScriptedIssuer::new(&[]);
    let verifier = TableVerifier::new(&[
        ("first.clientco.com", points_here()),
        ("second.clientco.com", points_here()),
    ]);

    // First process: one order, then the domain is offboarded.
    let mut before = task_over(
        Arc::clone(&registry),
        Arc::clone(&cache),
        Arc::clone(&certs),
        Arc::clone(&verifier) as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    before.limiter = Arc::new(IssuanceLimiter::new(5, 1, 300, 86_400));
    registry
        .register("first.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    before.tick(NOW).await;
    assert_eq!(issuer.count(), 1);
    before.offboard("first.clientco.com").await.unwrap();
    assert!(registry.get("first.clientco.com").is_none());

    // Restart: no record names that order any more.
    let restarted = Arc::new(CustomDomainRegistry::new(store(), 100));
    restarted.load().await.unwrap();
    let mut after = task_over(
        Arc::clone(&restarted),
        cache,
        certs,
        verifier as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    after.limiter = Arc::new(IssuanceLimiter::new(5, 1, 300, 86_400));
    after.hydrate_limiter(NOW + 10).await;
    restarted
        .register("second.clientco.com", "tenant-b", NOW + 10)
        .await
        .unwrap();

    after.tick(NOW + 10).await;

    assert_eq!(
        issuer.count(),
        1,
        "an offboarded domain's order must still count after a restart"
    );
}

#[tokio::test]
async fn an_order_from_before_the_ledger_survives_offboarding_and_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let backing = Arc::new(MemoryCustomDomainStore::new());
    let store = || Arc::clone(&backing) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>;
    let registry = Arc::new(CustomDomainRegistry::new(store(), 100));
    registry.load().await.unwrap();
    let cache = Arc::new(CustomDomainCertCache::new(8));
    let issuer = ScriptedIssuer::new(&[]);
    let verifier = TableVerifier::new(&[("second.clientco.com", points_here())]);

    // An old version left an order on the record and no ledger.
    let record = registry
        .register("first.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    registry
        .record_attempt_for_registration(
            "first.clientco.com",
            "tenant-a",
            record.verification_token.as_deref(),
            NOW,
        )
        .await
        .unwrap();
    assert!(backing.load_attempts().await.unwrap().is_empty());

    // First boot after the upgrade, then the domain goes.
    let first = task_over(
        Arc::clone(&registry),
        Arc::clone(&cache),
        Arc::clone(&certs),
        Arc::clone(&verifier) as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    first.hydrate_limiter(NOW + 5).await;
    first.offboard("first.clientco.com").await.unwrap();

    // Second restart: no record names the order.
    let restarted = Arc::new(CustomDomainRegistry::new(store(), 100));
    restarted.load().await.unwrap();
    let mut after = task_over(
        Arc::clone(&restarted),
        cache,
        certs,
        verifier as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    after.limiter = Arc::new(IssuanceLimiter::new(5, 1, 300, 86_400));
    after.hydrate_limiter(NOW + 10).await;
    restarted
        .register("second.clientco.com", "tenant-b", NOW + 10)
        .await
        .unwrap();
    after.tick(NOW + 10).await;

    assert_eq!(issuer.count(), 0, "the old order must still count");
    let second = restarted.get("second.clientco.com").unwrap();
    assert!(
        second.failure_reason.as_deref().unwrap().contains("budget"),
        "{second:?}"
    );
}

// ── AC5: renewal ─────────────────────────────────────────────────────────

#[tokio::test]
async fn only_domains_inside_the_renew_window_are_reissued() {
    /// A second issuer handing back the *renewed* fixture, so a re-issue is
    /// observable as a different served certificate.
    #[derive(Debug, Default)]
    struct RenewingIssuer(AtomicUsize);
    impl DomainIssuer for RenewingIssuer {
        fn issue<'a>(
            &'a self,
            _hostname: &'a str,
        ) -> BoxFuture<'a, Result<IssuedCertificate, String>> {
            Box::pin(async move {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(IssuedCertificate {
                    chain_pem: RENEWED_CERT_PEM.to_owned(),
                    key_pem: RENEWED_KEY_PEM.to_owned(),
                })
            })
        }
    }

    let issuer = Arc::new(RenewingIssuer::default());
    let h = harness(
        TableVerifier::new(&[]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    // Both already hold a certificate, so only the renew window decides.
    for host in ["soon.clientco.com", "later.clientco.com"] {
        h.task
            .certs
            .save_cert(
                &CertId::from_domains(&[host.to_owned()]),
                &autumn_web::acme::store::StoredCert {
                    chain_pem: CERT_PEM.to_owned(),
                    key_pem: KEY_PEM.to_owned(),
                },
            )
            .await
            .unwrap();
    }
    // Expires in 10 days: inside the 30-day window.
    h.registry
        .register("soon.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.registry
        .record_active("soon.clientco.com", NOW, NOW + 10 * 86_400)
        .await
        .unwrap();
    // Expires in 80 days: outside it.
    h.registry
        .register("later.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();
    h.registry
        .record_active("later.clientco.com", NOW, NOW + 80 * 86_400)
        .await
        .unwrap();

    h.task.tick(NOW).await;

    assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
    assert!(h.cache.get("soon.clientco.com").is_some());
    assert!(
        h.cache.get("later.clientco.com").is_none(),
        "a certificate outside its renew window must not be re-ordered"
    );
}

// ── AC7: offboarding ─────────────────────────────────────────────────────

#[tokio::test]
async fn an_offboarded_domain_stops_being_served_and_renewed() {
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;
    assert!(h.cache.get("app.clientco.com").is_some());

    h.task.offboard("app.clientco.com").await.unwrap();

    assert!(h.registry.get("app.clientco.com").is_none());
    assert!(h.cache.get("app.clientco.com").is_none());
    let stored = h
        .task
        .certs
        .load_cert(&CertId::from_domains(&["app.clientco.com".to_owned()]))
        .await
        .unwrap();
    assert!(
        stored.is_none(),
        "the stored certificate must be deleted, not orphaned"
    );

    let before = issuer.count();
    h.task.tick(NOW + 100_000).await;
    assert_eq!(
        issuer.count(),
        before,
        "an offboarded domain must not renew"
    );
}

// ── AC6: incremental certificate loading ─────────────────────────────────

#[tokio::test]
async fn a_cold_domain_is_reloaded_from_the_store_rather_than_reordered() {
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;

    // Simulate an eviction (or a restart with a cold cache).
    h.cache.remove("app.clientco.com");
    assert!(h.cache.get("app.clientco.com").is_none());

    assert!(
        h.task.warm("app.clientco.com").await,
        "the certificate must load back from the store"
    );
    assert!(h.cache.get("app.clientco.com").is_some());
    assert_eq!(issuer.count(), 1, "warming must not place a new order");
}

// ── AC5: the alert clears only when nothing is failing ───────────────────

#[tokio::test]
async fn recovery_fires_only_once_every_domain_is_healthy() {
    // Both domains fail their first order, then heal. Two successes land in
    // one tick, and only the second — after which nothing is failing — may
    // clear the operator alert.
    let issuer = ScriptedIssuer::healing(&["a.clientco.com", "b.clientco.com"], 1);
    let h = harness(
        TableVerifier::new(&[
            ("a.clientco.com", points_here()),
            ("b.clientco.com", points_here()),
        ]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("a.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.registry
        .register("b.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;
    assert!(
        h.recovered.lock().unwrap().is_empty(),
        "nothing has recovered while both domains are failing"
    );

    h.task.tick(NOW + 301).await;
    assert_eq!(
        h.registry.get("a.clientco.com").unwrap().status,
        DomainStatus::Active
    );
    assert_eq!(
        h.registry.get("b.clientco.com").unwrap().status,
        DomainStatus::Active
    );
    assert_eq!(
        h.recovered.lock().unwrap().len(),
        1,
        "the alert clears exactly once, when the LAST failing domain recovers"
    );
}

// ── AC7: retention prunes abandoned records and orphaned certificates ────

#[tokio::test]
async fn retention_prunes_abandoned_registrations_and_orphaned_certificates() {
    use autumn_web::custom_domain::CustomDomainPruner as _;

    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("live.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("live.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;
    // Never published DNS.
    h.registry
        .register("abandoned.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();
    // A certificate whose registry record is already gone.
    h.task
        .certs
        .save_cert(
            &CertId::from_domains(&["orphan.clientco.com".to_owned()]),
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();

    let cutoff = NOW + 86_400;
    // A dry run reports without deleting.
    assert_eq!(h.task.prune(cutoff, true).await.unwrap(), 2);
    assert!(h.registry.get("abandoned.clientco.com").is_some());

    assert_eq!(h.task.prune(cutoff, false).await.unwrap(), 2);
    assert!(h.registry.get("abandoned.clientco.com").is_none());
    assert!(
        h.task
            .certs
            .load_cert(&CertId::from_domains(&["orphan.clientco.com".to_owned()]))
            .await
            .unwrap()
            .is_none()
    );
    // The live domain and its certificate are untouched.
    assert!(h.registry.get("live.clientco.com").is_some());
    assert!(
        h.task
            .certs
            .load_cert(&CertId::from_domains(&["live.clientco.com".to_owned()]))
            .await
            .unwrap()
            .is_some()
    );
}

// ── AC7 on the extracted prune-only type (#2652) ─────────────────────────

#[tokio::test]
async fn the_prune_only_pruner_the_cli_installs_prunes_like_the_task() {
    use autumn_web::acme::tenant_domains::PruneOnlyCustomDomainPruner;
    use autumn_web::custom_domain::CustomDomainPruner as _;

    // The harness task needs a verifier and an issuer, but the prune-only
    // type the one-shot `autumn db retention` path installs is built from the
    // same parts WITHOUT them: no order is placed and no CA is contacted on
    // the CLI path.
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    let pruner = PruneOnlyCustomDomainPruner {
        registry: Arc::clone(&h.registry),
        cache: Arc::clone(&h.cache),
        certs: Arc::clone(&h.store) as Arc<dyn autumn_web::acme::store::AcmeStore>,
        limiter: Arc::new(IssuanceLimiter::new(5, 50, 300, 86_400)),
        cert_store_paths: Some(Arc::clone(&h.store)),
        retained_cert_ids: HashSet::from([CertId::from_domains(&["app.example.com".to_owned()])
            .as_str()
            .to_owned()]),
        reporter: Arc::new({
            let sink = Arc::clone(&h.alerts);
            move |message: String| sink.lock().unwrap().push(message)
        }),
        recovery: None,
    };

    // Never published DNS.
    h.registry
        .register("abandoned.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();
    // A certificate whose registry record is already gone.
    h.store
        .save_cert(
            &CertId::from_domains(&["orphan.clientco.com".to_owned()]),
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();
    // The deployment's own certificate: same store, no registry record, but
    // named in `retained_cert_ids` — the prune must not delete it.
    h.store
        .save_cert(
            &CertId::from_domains(&["app.example.com".to_owned()]),
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();

    let cutoff = NOW + 86_400;
    // A dry run reports without deleting.
    assert_eq!(pruner.prune(cutoff, true).await.unwrap(), 2);
    assert!(h.registry.get("abandoned.clientco.com").is_some());

    assert_eq!(pruner.prune(cutoff, false).await.unwrap(), 2);
    assert!(h.registry.get("abandoned.clientco.com").is_none());
    assert!(
        h.store
            .load_cert(&CertId::from_domains(&["orphan.clientco.com".to_owned()]))
            .await
            .unwrap()
            .is_none()
    );
    // The retained deployment certificate survives the prune.
    assert!(
        h.store
            .load_cert(&CertId::from_domains(&["app.example.com".to_owned()]))
            .await
            .unwrap()
            .is_some(),
        "the prune must not delete the deployment's own certificate"
    );
    // And nothing ever asked the issuer for anything.
    assert_eq!(issuer.count(), 0, "the prune path must not contact a CA");
}

/// A one-shot `autumn db retention` loads its registry once, at startup, while
/// the serving process keeps writing to the same store. Its prune must judge
/// against what the store holds NOW (Codex review on the #2652 sweep PR): a
/// hostname registered and issued since, or an abandoned one verified since,
/// must survive.
#[tokio::test]
async fn a_one_shot_prune_spares_what_the_serving_process_wrote_after_it_loaded() {
    use autumn_web::acme::tenant_domains::PruneOnlyCustomDomainPruner;
    use autumn_web::custom_domain::CustomDomainPruner as _;
    use autumn_web::custom_domain::CustomDomainStore as _;

    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let shared = Arc::new(MemoryCustomDomainStore::new());
    let server = CustomDomainRegistry::new(
        Arc::clone(&shared) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    );
    server.load().await.unwrap();
    server
        .register("stalled.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    // The one-shot process loads its own view of the same store...
    let one_shot = Arc::new(CustomDomainRegistry::new(
        Arc::clone(&shared) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    ));
    one_shot.load_without_migration().await.unwrap();

    // ...and only then does the server finish the stalled domain's DNS and
    // connect, verify and issue a brand-new one.
    server
        .record_verified("stalled.clientco.com", NOW + 10)
        .await
        .unwrap();
    server
        .register("fresh.clientco.com", "tenant-b", NOW + 10)
        .await
        .unwrap();
    server
        .record_verified("fresh.clientco.com", NOW + 10)
        .await
        .unwrap();
    certs
        .save_cert(
            &CertId::from_domains(&["fresh.clientco.com".to_owned()]),
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();

    let pruner = PruneOnlyCustomDomainPruner {
        registry: Arc::clone(&one_shot),
        cache: Arc::new(CustomDomainCertCache::new(4)),
        certs: Arc::clone(&certs) as Arc<dyn autumn_web::acme::store::AcmeStore>,
        limiter: Arc::new(IssuanceLimiter::new(5, 50, 300, 86_400)),
        cert_store_paths: Some(Arc::clone(&certs)),
        retained_cert_ids: HashSet::new(),
        reporter: Arc::new(|_: String| {}),
        recovery: None,
    };
    let cutoff = NOW + 86_400;
    assert_eq!(
        pruner.prune(cutoff, true).await.unwrap(),
        0,
        "the report must not count what the server wrote since the load"
    );
    assert_eq!(pruner.prune(cutoff, false).await.unwrap(), 0);
    assert!(
        certs
            .load_cert(&CertId::from_domains(&["fresh.clientco.com".to_owned()]))
            .await
            .unwrap()
            .is_some(),
        "a certificate issued after the one-shot loaded must not be deleted"
    );
    assert!(
        shared
            .load_all()
            .await
            .unwrap()
            .iter()
            .any(|d| d.hostname == "stalled.clientco.com"),
        "a domain verified after the one-shot loaded must not be offboarded"
    );
}

/// A retention report must write nothing (Codex review on the #2652 sweep
/// PR): the boot migration that gives a pre-token record its ownership token
/// also resets its status and registration time.
#[tokio::test]
async fn loading_without_migration_leaves_a_pre_token_record_untouched() {
    use autumn_web::custom_domain::CustomDomainStore as _;

    let shared = Arc::new(MemoryCustomDomainStore::new());
    let seed = CustomDomainRegistry::new(
        Arc::clone(&shared) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    );
    seed.load().await.unwrap();
    let mut legacy = seed
        .register("legacy.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    legacy.verification_token = None;
    legacy.status = DomainStatus::Verified;
    shared.save(&legacy).await.unwrap();

    let report = CustomDomainRegistry::new(
        Arc::clone(&shared) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    );
    assert_eq!(report.load_without_migration().await.unwrap(), 1);
    assert!(report.is_hydrated());
    let stored = shared.load_all().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].status, DomainStatus::Verified);
    assert_eq!(stored[0].registered_at_unix, NOW);
    assert!(
        stored[0].verification_token.is_none(),
        "a report-time load must not migrate the record"
    );

    // The serving boot path still migrates it.
    let boot = CustomDomainRegistry::new(
        Arc::clone(&shared) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    );
    boot.load().await.unwrap();
    assert!(
        shared.load_all().await.unwrap()[0]
            .verification_token
            .is_some()
    );
}

// ── AC5: health names the domain and the tenant ──────────────────────────

#[tokio::test]
async fn health_is_up_while_a_failing_domain_still_serves_and_down_once_it_expires() {
    use autumn_web::actuator::HealthStatus;
    use autumn_web::custom_domain::CustomDomainHealthIndicator;

    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.registry
        .record_active("app.clientco.com", NOW, NOW + 86_400)
        .await
        .unwrap();
    h.registry
        .record_failure("app.clientco.com", NOW, "the CA rejected the order", 300)
        .await
        .unwrap();

    let indicator = CustomDomainHealthIndicator::new(Arc::clone(&h.registry));
    let graded = indicator.grade(NOW);
    assert_eq!(
        graded.status,
        HealthStatus::Up,
        "a failed renewal on a still-valid certificate is not an outage"
    );
    let failing = serde_json::to_string(&graded.details["failing"]).unwrap();
    assert!(failing.contains("app.clientco.com"), "{failing}");
    assert!(failing.contains("tenant-a"), "{failing}");

    // Once the certificate is actually dead the deployment is Down.
    assert_eq!(indicator.grade(NOW + 86_401).status, HealthStatus::Down);
}

#[tokio::test]
async fn health_reports_the_spent_issuance_budget_without_going_down() {
    use autumn_web::actuator::HealthStatus;
    use autumn_web::custom_domain::{CustomDomainHealthIndicator, IssuanceLimiter};

    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    let limiter = Arc::new(IssuanceLimiter::new(1, 2, 300, 3600));
    limiter.record_attempt("a.clientco.com", NOW);
    limiter.record_attempt("b.clientco.com", NOW);

    let indicator = CustomDomainHealthIndicator::new(Arc::clone(&h.registry)).with_limiter(limiter);
    let graded = indicator.grade(NOW + 10);
    assert_eq!(
        graded.status,
        HealthStatus::Up,
        "a spent budget is throttling, not an outage"
    );
    let budget = &graded.details["issuance_budget"];
    assert_eq!(budget["global_used"], 2);
    assert_eq!(budget["global_limit"], 2);
    assert_eq!(budget["per_domain_limit"], 1);
    assert_eq!(budget["global_retry_after_secs"], 3590);
    let at_limit = serde_json::to_string(&budget["domains_at_limit"]).unwrap();
    assert!(at_limit.contains("a.clientco.com"), "{at_limit}");
}

#[tokio::test]
async fn health_has_no_budget_detail_without_a_limiter() {
    use autumn_web::custom_domain::CustomDomainHealthIndicator;

    let h = harness(
        TableVerifier::new(&[]),
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    );
    let graded = CustomDomainHealthIndicator::new(Arc::clone(&h.registry)).grade(NOW);
    assert!(!graded.details.contains_key("issuance_budget"));
}

// ── Regressions found by review ──────────────────────────────────────────

#[tokio::test]
async fn an_ingress_configured_only_as_a_hostname_still_verifies() {
    // `getaddrinfo` follows CNAMEs and reports addresses, never the CNAME, so
    // an operator who configures only `ingress_hostname` would see every
    // tenant domain sit at pending_dns forever unless the ingress hostname is
    // resolved to addresses and compared against those.
    let issuer = ScriptedIssuer::new(&[]);
    let mut h = harness(
        TableVerifier::new(&[
            ("app.clientco.com", points_here()),
            ("ingress.myapp.com", points_here()),
        ]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.task.ingress = ExpectedIngress {
        hostname: Some("ingress.myapp.com".to_owned()),
        ipv4: vec![],
        ipv6: vec![],
    };
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;
    assert_eq!(
        h.registry.get("app.clientco.com").unwrap().status,
        DomainStatus::Active,
        "a hostname-only ingress must still verify"
    );
}

#[tokio::test]
async fn a_domain_pointing_elsewhere_still_fails_against_a_hostname_only_ingress() {
    let issuer = ScriptedIssuer::new(&[]);
    let mut h = harness(
        TableVerifier::new(&[
            ("app.clientco.com", points_elsewhere()),
            ("ingress.myapp.com", points_here()),
        ]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.task.ingress = ExpectedIngress {
        hostname: Some("ingress.myapp.com".to_owned()),
        ipv4: vec![],
        ipv6: vec![],
    };
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;
    assert_eq!(
        h.registry.get("app.clientco.com").unwrap().status,
        DomainStatus::PendingDns
    );
    assert_eq!(issuer.count(), 0);
}

#[tokio::test]
async fn an_ingress_that_cannot_be_resolved_does_not_pass_everything() {
    // If the ingress hostname itself does not resolve, the expected set is
    // empty — which must NOT be read as "every address matches".
    let issuer = ScriptedIssuer::new(&[]);
    let mut h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.task.ingress = ExpectedIngress {
        hostname: Some("unresolvable.myapp.com".to_owned()),
        ipv4: vec![],
        ipv6: vec![],
    };
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;
    assert_eq!(
        h.registry.get("app.clientco.com").unwrap().status,
        DomainStatus::PendingDns
    );
    assert_eq!(issuer.count(), 0);
}

#[tokio::test]
async fn a_handshake_for_a_domain_past_the_cache_loads_its_certificate_from_disk() {
    use autumn_web::acme::tenant_domains::FsSniCertSource;
    use autumn_web::custom_domain::{CustomDomainCertCache, SniCertResolver};

    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;

    // A cache far smaller than the registry: the certificate is evicted, and
    // the handshake must still be served — otherwise a 1,000-domain
    // deployment with a 256-entry cache silently stops serving 744 tenants
    // after a restart.
    let cache = Arc::new(CustomDomainCertCache::new(1));
    let base = Arc::new(autumn_web::tls::ReloadableCertResolver::new(
        autumn_web::tls::certified_key_from_pem(
            CERT_PEM.as_bytes(),
            KEY_PEM.as_bytes(),
            &autumn_web::tls::crypto_provider(),
        )
        .unwrap(),
    ));
    let resolver = SniCertResolver::new(
        base,
        vec!["myapp.com".to_owned()],
        Arc::clone(&h.registry),
        Arc::clone(&cache),
    )
    .with_source(Arc::new(FsSniCertSource::new(
        Arc::clone(&h.store),
        autumn_web::tls::crypto_provider(),
    )));

    assert!(cache.get("app.clientco.com").is_none());
    assert!(
        resolver.certificate_for("app.clientco.com").is_some(),
        "a cold domain must load its certificate on the handshake path"
    );
    assert!(
        cache.get("app.clientco.com").is_some(),
        "and be cached after"
    );
    // An unregistered hostname is still refused without ever touching disk.
    assert!(resolver.certificate_for("attacker.example.net").is_none());
}

#[tokio::test]
async fn an_active_domain_whose_certificate_vanished_is_reordered() {
    // A torn write, a partial restore or a manual delete leaves the record
    // `Active` with a far-future `notAfter`. The domain is refused at the
    // handshake but is NOT due for renewal, so without a recovery pass it stays
    // hard down for as long as that window is away.
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;
    assert_eq!(issuer.count(), 1);

    // Lose the certificate behind the task's back.
    h.task
        .certs
        .delete_cert(&CertId::from_domains(&["app.clientco.com".to_owned()]))
        .await
        .unwrap();
    h.cache.remove("app.clientco.com");
    assert_eq!(
        h.registry.get("app.clientco.com").unwrap().status,
        DomainStatus::Active,
        "the record still claims a certificate that is gone"
    );

    h.task.tick(NOW + 1).await;
    assert_eq!(
        issuer.count(),
        2,
        "the missing certificate must be re-ordered"
    );
    assert!(h.cache.get("app.clientco.com").is_some());
}

#[tokio::test]
async fn a_renewal_is_skipped_when_the_domain_no_longer_points_here() {
    // Verification gates the FIRST order. Without re-checking, a tenant who
    // repointed their domain is renewed forever — each cycle spending an order
    // plus a failed validation against the shared ACME account.
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_elsewhere())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.task
        .certs
        .save_cert(
            &CertId::from_domains(&["app.clientco.com".to_owned()]),
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.registry
        .record_active("app.clientco.com", NOW, NOW + 10 * 86_400)
        .await
        .unwrap();

    h.task.tick(NOW).await;
    assert_eq!(
        issuer.count(),
        0,
        "a domain that moved away must not be renewed"
    );

    // ...and it is RECORDED, not merely logged. The certificate is inside its
    // renewal window and will expire, so an operator has to act: the tenant
    // repointed the record or gave the hostname up. Skipping silently left
    // health `Up` and raised no alert until the expiry took the domain down.
    let record = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(
        record.status,
        DomainStatus::Active,
        "the certificate is still valid and still served"
    );
    let reason = record
        .failure_reason
        .clone()
        .expect("the skip must be recorded");
    assert!(reason.contains("renewal skipped"), "{reason}");
    assert!(
        !record.is_due(NOW),
        "and must back off rather than re-checking every tick"
    );
    let report = h.registry.health_report(NOW);
    assert!(report.contains("app.clientco.com"), "{report}");
    assert!(report.contains("tenant-a"), "{report}");
    let alerts = h.alerts.lock().unwrap().clone();
    assert_eq!(alerts.len(), 1, "the operator is alerted once: {alerts:?}");
    assert!(alerts[0].contains("app.clientco.com"), "{alerts:?}");
}

// ── Codex round 5 ────────────────────────────────────────────────────────

#[tokio::test]
async fn offboarding_the_last_failing_domain_clears_the_operator_alert() {
    // The alert is raised per failing domain and retracted only when nothing
    // is failing. Offboarding removes the failure from the registry without
    // being a success, so without clearing here the `scheduled_task_failure`
    // alert stood forever — for a domain that no longer exists.
    let issuer = ScriptedIssuer::new(&["doomed.clientco.com"]);
    let h = harness(
        TableVerifier::new(&[("doomed.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("doomed.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;
    assert_eq!(
        h.alerts.lock().unwrap().len(),
        1,
        "the failure must alert the operator"
    );
    assert!(
        h.recovered.lock().unwrap().is_empty(),
        "nothing has recovered yet"
    );

    assert!(h.task.offboard("doomed.clientco.com").await.unwrap());
    assert!(
        h.registry.health_report(NOW).is_empty(),
        "no domain is failing any more"
    );
    assert_eq!(
        h.recovered.lock().unwrap().len(),
        1,
        "the standing alert must be retracted"
    );
}

#[tokio::test]
async fn a_tenant_teardown_leaves_a_hostname_another_tenant_took_over() {
    // `offboard_tenant` walks a snapshot and each offboard awaits, so a
    // hostname freed early can be re-registered by SOMEONE ELSE before a later
    // one runs. Removing it unconditionally disconnects that tenant — a domain
    // and a certificate belonging to someone who was never being torn down.
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let (store, reached) = PausingDeleteStore::new();
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::clone(&store) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    ));
    registry.load().await.unwrap();
    let task = Arc::new(task_over(
        Arc::clone(&registry),
        Arc::new(CustomDomainCertCache::new(8)),
        Arc::clone(&certs),
        TableVerifier::new(&[]) as Arc<dyn DomainVerifier>,
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    ));

    // `list_for_tenant` sorts by hostname, so `a-` is torn down first and holds
    // the sweep inside its store delete.
    for host in ["a-first.clientco.com", "b-second.clientco.com"] {
        registry.register(host, "tenant-a", NOW).await.unwrap();
    }

    let teardown = tokio::spawn({
        let task = Arc::clone(&task);
        async move {
            task.offboard_tenant(&autumn_web::tenancy::TenantId::new("tenant-a"))
                .await
                .unwrap()
        }
    });
    reached
        .await
        .expect("the fixture must report reaching its pause");
    // The second hostname changes hands while the teardown is suspended.
    assert!(registry.remove("b-second.clientco.com").await.unwrap());
    registry
        .register("b-second.clientco.com", "tenant-b", NOW + 1)
        .await
        .unwrap();
    let successor_cert = CertId::from_domains(&["b-second.clientco.com".to_owned()]);
    certs
        .save_cert(
            &successor_cert,
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();
    store.release();

    assert_eq!(
        teardown.await.unwrap(),
        1,
        "only the hostname still belonging to tenant-a is torn down"
    );
    assert!(registry.get("a-first.clientco.com").is_none());
    let survivor = registry
        .get("b-second.clientco.com")
        .expect("the new tenant's domain must survive the old tenant's teardown");
    assert_eq!(survivor.tenant, "tenant-b");
    assert!(
        certs.load_cert(&successor_cert).await.unwrap().is_some(),
        "and must keep its certificate"
    );
}

/// A certificate store that completes the first `save_cert` and then blocks
/// until released, so a test can act in the window between an order writing
/// its certificate and activating it.
#[derive(Debug)]
struct PauseAfterSaveStore {
    inner: Arc<FsAcmeStore>,
    gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    release: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
    entered: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
}

impl PauseAfterSaveStore {
    /// The store, and a receiver that fires once the first certificate is
    /// written and the order is suspended before activating it.
    fn new(inner: Arc<FsAcmeStore>) -> (Arc<Self>, futures::channel::oneshot::Receiver<()>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        let (entered_tx, entered_rx) = futures::channel::oneshot::channel();
        (
            Arc::new(Self {
                inner,
                gate: Mutex::new(Some(rx)),
                release: Mutex::new(Some(tx)),
                entered: Mutex::new(Some(entered_tx)),
            }),
            entered_rx,
        )
    }

    fn release(&self) {
        let sender = self.release.lock().unwrap().take();
        if let Some(tx) = sender {
            let _ = tx.send(());
        }
    }
}

impl autumn_web::acme::store::AcmeStore for PauseAfterSaveStore {
    fn load_account(
        &self,
    ) -> autumn_web::acme::store::StoreFuture<'_, std::io::Result<Option<Vec<u8>>>> {
        self.inner.load_account()
    }

    fn save_account<'a>(
        &'a self,
        data: &'a [u8],
    ) -> autumn_web::acme::store::StoreFuture<'a, std::io::Result<()>> {
        self.inner.save_account(data)
    }

    fn load_cert<'a>(
        &'a self,
        id: &'a CertId,
    ) -> autumn_web::acme::store::StoreFuture<
        'a,
        std::io::Result<Option<autumn_web::acme::store::StoredCert>>,
    > {
        self.inner.load_cert(id)
    }

    fn save_cert<'a>(
        &'a self,
        id: &'a CertId,
        cert: &'a autumn_web::acme::store::StoredCert,
    ) -> autumn_web::acme::store::StoreFuture<'a, std::io::Result<()>> {
        let held = self.gate.lock().unwrap().take();
        Box::pin(async move {
            self.inner.save_cert(id, cert).await?;
            if let Some(rx) = held {
                let signal = self.entered.lock().unwrap().take();
                if let Some(tx) = signal {
                    let _ = tx.send(());
                }
                let _ = rx.await;
            }
            Ok(())
        })
    }

    fn delete_cert<'a>(
        &'a self,
        id: &'a CertId,
    ) -> autumn_web::acme::store::StoreFuture<'a, std::io::Result<()>> {
        self.inner.delete_cert(id)
    }
}

#[tokio::test]
async fn an_offboard_waits_for_an_install_that_is_saving() {
    // An install saves its certificate and then activates the record. An
    // offboard of the same hostname that landed between the two would leave a
    // certificate on disk for a hostname nobody owns, or delete the one the
    // install is about to record as active. Both writes sit inside the
    // hostname's gate, so the offboard waits for the whole install.
    let dir = tempfile::tempdir().unwrap();
    let fs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let (certs, reached) = PauseAfterSaveStore::new(Arc::clone(&fs));
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(MemoryCustomDomainStore::new()),
        100,
    ));
    registry.load().await.unwrap();
    let cache = Arc::new(CustomDomainCertCache::new(8));
    let mut task = task_over(
        Arc::clone(&registry),
        Arc::clone(&cache),
        Arc::clone(&fs),
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    );
    task.certs = Arc::clone(&certs) as Arc<dyn autumn_web::acme::store::AcmeStore>;
    let task = Arc::new(task);
    registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    let tick = tokio::spawn({
        let task = Arc::clone(&task);
        async move { task.tick(NOW).await }
    });
    within(reached)
        .await
        .expect("the fixture must report reaching its pause");

    let offboard = tokio::spawn({
        let task = Arc::clone(&task);
        async move { task.offboard("app.clientco.com").await }
    });
    settle().await;
    assert!(
        !offboard.is_finished(),
        "the offboard must wait for the install that holds the hostname"
    );
    // The gate is per hostname: another tenant's domain is not held up.
    within(registry.register("other.clientco.com", "tenant-b", NOW))
        .await
        .unwrap();

    certs.release();
    within(tick).await.unwrap();
    assert!(within(offboard).await.unwrap().unwrap());

    let cert_id = CertId::from_domains(&["app.clientco.com".to_owned()]);
    assert!(registry.get("app.clientco.com").is_none());
    assert!(
        fs.load_cert(&cert_id).await.unwrap().is_none(),
        "the offboard must delete the certificate the install just wrote"
    );
    assert!(cache.get("app.clientco.com").is_none());
}

#[tokio::test]
async fn an_offboard_whose_cleanup_failed_keeps_its_alert() {
    // Two fixes met and cancelled each other: offboarding raises an alert when
    // the certificate cannot be deleted, and offboarding clears the alert once
    // nothing is failing. Removing the last unhealthy domain did both — so the
    // alert naming a private key still on disk was retracted a moment after it
    // was raised, and nothing else retries the deletion by default.
    let issuer = ScriptedIssuer::new(&["doomed.clientco.com"]);
    let mut h = harness(
        TableVerifier::new(&[("doomed.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.task.certs = Arc::new(UndeletableCertStore(Arc::clone(&h.store)))
        as Arc<dyn autumn_web::acme::store::AcmeStore>;
    h.registry
        .register("doomed.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;
    assert_eq!(
        h.alerts.lock().unwrap().len(),
        1,
        "the failing order alerts first"
    );

    assert!(h.task.offboard("doomed.clientco.com").await.unwrap());

    let alerts = h.alerts.lock().unwrap().clone();
    assert_eq!(alerts.len(), 2, "the failed cleanup alerts too: {alerts:?}");
    assert!(alerts[1].contains("private key"), "{alerts:?}");
    assert!(
        h.recovered.lock().unwrap().is_empty(),
        "and that alert must NOT be retracted while the key is still on disk"
    );
}

#[tokio::test]
async fn a_cached_certificate_does_not_hide_a_missing_one() {
    // The cache keeps serving a certificate whose files have gone, so the
    // repair pass — the only thing that re-orders it — must not take cache
    // residency as evidence that the durable pair is still there. Otherwise
    // the domain looks healthy until the first eviction or restart, and then
    // fails every handshake.
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;
    assert_eq!(issuer.count(), 1);
    assert!(h.cache.get("app.clientco.com").is_some());

    // The stored pair goes, the cache does not.
    h.store
        .delete_cert(&CertId::from_domains(&["app.clientco.com".to_owned()]))
        .await
        .unwrap();
    assert!(
        h.cache.get("app.clientco.com").is_some(),
        "the cached copy is still resident"
    );

    h.task.tick(NOW + 1).await;
    assert_eq!(
        issuer.count(),
        2,
        "the repair pass must re-order a domain whose durable certificate is gone"
    );
    assert!(
        h.task
            .certs
            .load_cert(&CertId::from_domains(&["app.clientco.com".to_owned()]))
            .await
            .unwrap()
            .is_some(),
        "and the certificate is back on disk"
    );
}

#[tokio::test]
async fn a_domain_left_issuing_by_a_crash_recovers_on_the_next_tick() {
    // A process that dies between persisting `issuing` and finishing the order
    // leaves the record in that state, and `due_for_issuance` re-selects it on
    // purpose. Nothing else moves it out of `issuing`, so an order that
    // refuses to touch that state strands the domain forever: every tick picks
    // it, every tick abandons it, and the tenant can only escape by being
    // offboarded and re-registered.
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.registry
        .record_verified("app.clientco.com", NOW)
        .await
        .unwrap();
    // What the crashed process left behind.
    h.registry.record_issuing("app.clientco.com").await.unwrap();
    assert_eq!(
        h.registry.get("app.clientco.com").unwrap().status,
        DomainStatus::Issuing
    );

    h.task.tick(NOW).await;

    assert_eq!(issuer.count(), 1, "the interrupted order must be re-placed");
    assert!(
        h.registry.is_servable("app.clientco.com"),
        "and the domain must come up"
    );
}

/// A registry store whose saves fail once armed, leaving reads intact.
#[derive(Debug, Default)]
struct FailingSaveStore {
    inner: MemoryCustomDomainStore,
    failing: std::sync::atomic::AtomicBool,
}

impl FailingSaveStore {
    fn fail_saves(&self) {
        self.failing.store(true, Ordering::SeqCst);
    }
}

impl autumn_web::custom_domain::CustomDomainStore for FailingSaveStore {
    fn load_all(
        &self,
    ) -> autumn_web::custom_domain::StoreFuture<
        '_,
        std::io::Result<Vec<autumn_web::custom_domain::CustomDomain>>,
    > {
        self.inner.load_all()
    }

    fn save<'a>(
        &'a self,
        domain: &'a autumn_web::custom_domain::CustomDomain,
    ) -> autumn_web::custom_domain::StoreFuture<'a, std::io::Result<()>> {
        if self.failing.load(Ordering::SeqCst) {
            return Box::pin(async move {
                Err(std::io::Error::other(
                    "the custom-domain directory is read-only",
                ))
            });
        }
        self.inner.save(domain)
    }

    fn delete<'a>(
        &'a self,
        hostname: &'a str,
    ) -> autumn_web::custom_domain::StoreFuture<'a, std::io::Result<()>> {
        self.inner.delete(hostname)
    }
}

#[tokio::test]
async fn an_order_is_not_placed_when_the_issuing_state_cannot_be_persisted() {
    // Without durable in-flight state the certificate could not be activated
    // either — the activation write fails the same way — so the order would
    // spend a slot of the deployment's budget and the CA's rate limit on a
    // certificate that can never be recorded, and the next tick would spend
    // another.
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let store = Arc::new(FailingSaveStore::default());
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::clone(&store) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    ));
    registry.load().await.unwrap();
    let issuer = ScriptedIssuer::new(&[]);
    let alerts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&alerts);
    let task = CustomDomainTask {
        registry: Arc::clone(&registry),
        cache: Arc::new(CustomDomainCertCache::new(8)),
        certs: Arc::clone(&certs) as Arc<dyn autumn_web::acme::store::AcmeStore>,
        provider: autumn_web::tls::crypto_provider(),
        verifier: owner_publishes(
            TableVerifier::new(&[("app.clientco.com", points_here())]),
            &registry,
        ),
        issuer: Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
        limiter: Arc::new(IssuanceLimiter::new(5, 50, 300, 86_400)),
        ingress: ExpectedIngress {
            hostname: Some("ingress.myapp.com".to_owned()),
            ipv4: vec!["203.0.113.10".parse().unwrap()],
            ipv6: vec![],
        },
        renew_before_days: 30,
        reporter: Arc::new(move |message: String| sink.lock().unwrap().push(message)),
        recovery: None,
        coordinator: Arc::new(autumn_web::scheduler::InProcessSchedulerCoordinator::new(
            "test-replica",
        )),
        leadership_degraded: false,
        cert_store_paths: Some(certs),
        retained_cert_ids: HashSet::new(),
    };
    registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    registry
        .record_verified("app.clientco.com", NOW)
        .await
        .unwrap();

    store.fail_saves();
    task.tick(NOW).await;

    assert_eq!(
        issuer.count(),
        0,
        "an order whose in-flight state cannot be persisted must not reach the CA"
    );
    assert_eq!(
        registry.get("app.clientco.com").unwrap().status,
        DomainStatus::Verified,
        "and the record stays where it was"
    );
    let alerts = alerts.lock().unwrap().clone();
    assert_eq!(alerts.len(), 1, "the operator is told why: {alerts:?}");
    assert!(alerts[0].contains("could not be persisted"), "{alerts:?}");
}

/// A certificate store that refuses to delete, so a test can assert what
/// offboarding does when the key cannot be removed.
#[derive(Debug)]
struct UndeletableCertStore(Arc<FsAcmeStore>);

impl autumn_web::acme::store::AcmeStore for UndeletableCertStore {
    fn load_account(
        &self,
    ) -> autumn_web::acme::store::StoreFuture<'_, std::io::Result<Option<Vec<u8>>>> {
        self.0.load_account()
    }

    fn save_account<'a>(
        &'a self,
        data: &'a [u8],
    ) -> autumn_web::acme::store::StoreFuture<'a, std::io::Result<()>> {
        self.0.save_account(data)
    }

    fn load_cert<'a>(
        &'a self,
        id: &'a CertId,
    ) -> autumn_web::acme::store::StoreFuture<
        'a,
        std::io::Result<Option<autumn_web::acme::store::StoredCert>>,
    > {
        self.0.load_cert(id)
    }

    fn save_cert<'a>(
        &'a self,
        id: &'a CertId,
        cert: &'a autumn_web::acme::store::StoredCert,
    ) -> autumn_web::acme::store::StoreFuture<'a, std::io::Result<()>> {
        self.0.save_cert(id, cert)
    }

    fn delete_cert<'a>(
        &'a self,
        _id: &'a CertId,
    ) -> autumn_web::acme::store::StoreFuture<'a, std::io::Result<()>> {
        Box::pin(async move { Err(std::io::Error::other("the certificate store is read-only")) })
    }
}

#[tokio::test]
async fn an_offboard_that_cannot_delete_the_certificate_alerts_the_operator() {
    // Offboarding still succeeds — the domain is already unroutable, and
    // reporting failure would suggest none of it happened — but an offboarded
    // tenant's private key left on disk must not be silent. Nothing else
    // retries it: the orphan prune runs only when a `[retention]
    // custom_domains` window is configured, and it is unset by default.
    let issuer = ScriptedIssuer::new(&[]);
    let mut h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.task.certs = Arc::new(UndeletableCertStore(Arc::clone(&h.store)))
        as Arc<dyn autumn_web::acme::store::AcmeStore>;
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    assert!(
        h.task.offboard("app.clientco.com").await.unwrap(),
        "the routing removal still succeeds"
    );
    assert!(h.registry.get("app.clientco.com").is_none());
    let alerts = h.alerts.lock().unwrap().clone();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(alerts[0].contains("app.clientco.com"), "{alerts:?}");
    assert!(alerts[0].contains("private key"), "{alerts:?}");
}

/// A coordinator that holds `try_acquire` until released, so a test can change
/// the registry while an order is waiting for its lease.
#[derive(Debug)]
struct SlowCoordinator {
    inner: autumn_web::scheduler::InProcessSchedulerCoordinator,
    gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    release: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
    entered: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
}

impl SlowCoordinator {
    /// The coordinator, and a receiver that fires once the held `try_acquire`
    /// is entered.
    fn new() -> (Arc<Self>, futures::channel::oneshot::Receiver<()>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        let (entered_tx, entered_rx) = futures::channel::oneshot::channel();
        (
            Arc::new(Self {
                inner: autumn_web::scheduler::InProcessSchedulerCoordinator::new("test-replica"),
                gate: Mutex::new(Some(rx)),
                release: Mutex::new(Some(tx)),
                entered: Mutex::new(Some(entered_tx)),
            }),
            entered_rx,
        )
    }

    fn release(&self) {
        let sender = self.release.lock().unwrap().take();
        if let Some(tx) = sender {
            let _ = tx.send(());
        }
    }
}

impl autumn_web::scheduler::SchedulerCoordinator for SlowCoordinator {
    fn backend(&self) -> &'static str {
        "in_process"
    }

    fn replica_id(&self) -> &str {
        autumn_web::scheduler::SchedulerCoordinator::replica_id(&self.inner)
    }

    fn try_acquire<'a>(
        &'a self,
        task_name: &'a str,
        tick_key: &'a str,
        coordination: autumn_web::task::TaskCoordination,
    ) -> autumn_web::scheduler::SchedulerFuture<
        'a,
        autumn_web::AutumnResult<Option<autumn_web::scheduler::SchedulerLease>>,
    > {
        let held = self.gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(rx) = held {
                let signal = self.entered.lock().unwrap().take();
                if let Some(tx) = signal {
                    let _ = tx.send(());
                }
                let _ = rx.await;
            }
            self.inner
                .try_acquire(task_name, tick_key, coordination)
                .await
        })
    }
}

#[tokio::test]
async fn an_order_is_abandoned_when_the_hostname_stops_being_this_tenants() {
    // Acquiring the lease is an await, and the registry moves underneath it.
    // Ordering anyway spends a slot of the deployment's budget and the CA's
    // rate limit on a certificate `install` would only discard — and, for a
    // hostname re-registered by someone else, moves THAT tenant's record to
    // `issuing` for an order that was never theirs.
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(MemoryCustomDomainStore::new()),
        100,
    ));
    registry.load().await.unwrap();
    let issuer = ScriptedIssuer::new(&[]);
    let (coordinator, reached) = SlowCoordinator::new();
    let task = Arc::new(CustomDomainTask {
        registry: Arc::clone(&registry),
        cache: Arc::new(CustomDomainCertCache::new(8)),
        certs: Arc::clone(&certs) as Arc<dyn autumn_web::acme::store::AcmeStore>,
        provider: autumn_web::tls::crypto_provider(),
        verifier: owner_publishes(
            TableVerifier::new(&[("app.clientco.com", points_here())]),
            &registry,
        ),
        issuer: Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
        limiter: Arc::new(IssuanceLimiter::new(5, 50, 300, 86_400)),
        ingress: ExpectedIngress {
            hostname: Some("ingress.myapp.com".to_owned()),
            ipv4: vec!["203.0.113.10".parse().unwrap()],
            ipv6: vec![],
        },
        renew_before_days: 30,
        reporter: Arc::new(|_| {}),
        recovery: None,
        coordinator: Arc::clone(&coordinator)
            as Arc<dyn autumn_web::scheduler::SchedulerCoordinator>,
        leadership_degraded: false,
        cert_store_paths: Some(Arc::clone(&certs)),
        retained_cert_ids: HashSet::new(),
    });
    registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    let tick = tokio::spawn({
        let task = Arc::clone(&task);
        async move { task.tick(NOW).await }
    });
    reached
        .await
        .expect("the fixture must report reaching its pause");
    // The tenant offboards and another one connects the same hostname.
    assert!(registry.remove("app.clientco.com").await.unwrap());
    registry
        .register("app.clientco.com", "tenant-b", NOW + 1)
        .await
        .unwrap();
    coordinator.release();
    tick.await.unwrap();

    assert_eq!(
        issuer.count(),
        0,
        "the order belonged to a tenant that no longer owns the hostname"
    );
    let record = registry.get("app.clientco.com").unwrap();
    assert_eq!(record.tenant, "tenant-b");
    assert_eq!(
        record.status,
        DomainStatus::PendingDns,
        "the new tenant's record must not be dragged into someone else's order"
    );
}

/// A registry store whose next `delete` blocks until released, so a test can
/// hold the retention sweep inside one offboard and change the registry
/// underneath it.
#[derive(Debug)]
struct PausingDeleteStore {
    inner: MemoryCustomDomainStore,
    gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    release: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
    /// Fires when the paused delete is entered, so a test synchronises on the
    /// suspension itself rather than on a number of `yield_now()`s — which is
    /// a guess about the scheduler, and a flake under a loaded test binary.
    entered: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
}

impl PausingDeleteStore {
    /// The store, and a receiver that fires once the paused delete is entered.
    fn new() -> (Arc<Self>, futures::channel::oneshot::Receiver<()>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        let (entered_tx, entered_rx) = futures::channel::oneshot::channel();
        (
            Arc::new(Self {
                inner: MemoryCustomDomainStore::new(),
                gate: Mutex::new(Some(rx)),
                release: Mutex::new(Some(tx)),
                entered: Mutex::new(Some(entered_tx)),
            }),
            entered_rx,
        )
    }

    fn release(&self) {
        let sender = self.release.lock().unwrap().take();
        if let Some(tx) = sender {
            let _ = tx.send(());
        }
    }
}

impl autumn_web::custom_domain::CustomDomainStore for PausingDeleteStore {
    fn load_all(
        &self,
    ) -> autumn_web::custom_domain::StoreFuture<
        '_,
        std::io::Result<Vec<autumn_web::custom_domain::CustomDomain>>,
    > {
        self.inner.load_all()
    }

    fn save<'a>(
        &'a self,
        domain: &'a autumn_web::custom_domain::CustomDomain,
    ) -> autumn_web::custom_domain::StoreFuture<'a, std::io::Result<()>> {
        self.inner.save(domain)
    }

    fn delete<'a>(
        &'a self,
        hostname: &'a str,
    ) -> autumn_web::custom_domain::StoreFuture<'a, std::io::Result<()>> {
        let held = self.gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(rx) = held {
                let signal = self.entered.lock().unwrap().take();
                if let Some(tx) = signal {
                    let _ = tx.send(());
                }
                let _ = rx.await;
            }
            self.inner.delete(hostname).await
        })
    }
}

#[tokio::test]
async fn a_retention_sweep_leaves_a_domain_that_came_up_while_it_ran() {
    use autumn_web::custom_domain::CustomDomainPruner as _;

    // The sweep picks its candidates from a `list()` snapshot and then awaits
    // an offboard per candidate. The orchestrator ticks concurrently, so a
    // domain that was `pending_dns` when the snapshot was taken can be serving
    // by the time its turn comes — and deleting it then disconnects a tenant
    // seconds after their domain came up, taking the certificate with it.
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let (store, reached) = PausingDeleteStore::new();
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::clone(&store) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    ));
    registry.load().await.unwrap();
    let task = Arc::new(task_over(
        Arc::clone(&registry),
        Arc::new(CustomDomainCertCache::new(8)),
        Arc::clone(&certs),
        TableVerifier::new(&[]) as Arc<dyn DomainVerifier>,
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    ));

    // Both are abandoned when the sweep starts; `list()` sorts by hostname, so
    // `a-` is offboarded first and holds the sweep inside its store delete.
    for host in ["a-abandoned.clientco.com", "b-latecomer.clientco.com"] {
        registry.register(host, "tenant-a", NOW).await.unwrap();
    }
    let cert_id = CertId::from_domains(&["b-latecomer.clientco.com".to_owned()]);
    certs
        .save_cert(
            &cert_id,
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();

    let sweep = tokio::spawn({
        let task = Arc::clone(&task);
        async move { task.prune(NOW + 86_400, false).await.unwrap() }
    });
    reached
        .await
        .expect("the fixture must report reaching its pause");
    // The second domain finishes setup while the sweep is suspended.
    registry
        .record_active("b-latecomer.clientco.com", NOW + 10, NOW + 90 * 86_400)
        .await
        .unwrap();
    store.release();

    assert_eq!(
        sweep.await.unwrap(),
        1,
        "only the still-abandoned domain may be counted"
    );
    assert!(
        registry.get("a-abandoned.clientco.com").is_none(),
        "the abandoned registration is still pruned"
    );
    let survivor = registry
        .get("b-latecomer.clientco.com")
        .expect("a domain that came up mid-sweep must survive it");
    assert_eq!(survivor.status, DomainStatus::Active);
    assert!(
        certs.load_cert(&cert_id).await.unwrap().is_some(),
        "and must keep the certificate it just installed"
    );
}

#[tokio::test]
async fn a_degraded_leadership_refuses_to_order_and_says_why() {
    let issuer = ScriptedIssuer::new(&[]);
    let mut h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.task.leadership_degraded = true;
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;
    assert_eq!(
        issuer.count(),
        0,
        "every replica ordering the same certificate would race the CA"
    );
    let record = h.registry.get("app.clientco.com").unwrap();
    assert!(
        record
            .failure_reason
            .as_deref()
            .unwrap()
            .contains("coordinator"),
        "{record:?}"
    );
}

#[tokio::test]
async fn a_certificate_ordered_for_an_offboarded_domain_is_discarded() {
    // The order takes a round trip. If the domain is offboarded meanwhile,
    // installing would resurrect the deleted certificate and promote a record
    // that was never verified.
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;
    h.task.offboard("app.clientco.com").await.unwrap();

    // Re-registered by a DIFFERENT tenant while the old order was in flight.
    h.registry
        .register("app.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();
    let installed = h
        .task
        .certs
        .load_cert(&CertId::from_domains(&["app.clientco.com".to_owned()]))
        .await
        .unwrap();
    assert!(installed.is_none(), "offboarding deleted the certificate");
    assert_eq!(
        h.registry.get("app.clientco.com").unwrap().status,
        DomainStatus::PendingDns,
        "the new tenant starts from pending, not from the old tenant's certificate"
    );
}

#[tokio::test]
async fn the_prune_refuses_to_run_when_the_registry_never_hydrated() {
    use autumn_web::custom_domain::CustomDomainPruner as _;

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    // A registry that was never `load()`ed stands in for one whose load failed.
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(MemoryCustomDomainStore::new()),
        10,
    ));
    store
        .save_cert(
            &CertId::from_domains(&["app.clientco.com".to_owned()]),
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();

    let task = CustomDomainTask {
        registry,
        cache: Arc::new(CustomDomainCertCache::new(4)),
        certs: Arc::clone(&store) as Arc<dyn autumn_web::acme::store::AcmeStore>,
        provider: autumn_web::tls::crypto_provider(),
        verifier: TableVerifier::new(&[]),
        issuer: ScriptedIssuer::new(&[]),
        limiter: Arc::new(IssuanceLimiter::new(5, 50, 300, 86_400)),
        ingress: ExpectedIngress::default(),
        renew_before_days: 30,
        reporter: Arc::new(|_| {}),
        recovery: None,
        coordinator: Arc::new(autumn_web::scheduler::InProcessSchedulerCoordinator::new(
            "test-replica",
        )),
        leadership_degraded: false,
        cert_store_paths: Some(store.clone()),
        retained_cert_ids: HashSet::new(),
    };

    assert!(
        task.prune(NOW + 86_400, false).await.is_err(),
        "an index that never loaded would treat every certificate as an orphan"
    );
    assert!(
        store
            .load_cert(&CertId::from_domains(&["app.clientco.com".to_owned()]))
            .await
            .unwrap()
            .is_some(),
        "nothing may be deleted"
    );
}

#[tokio::test]
async fn the_prune_refuses_to_run_after_a_partial_load() {
    use autumn_web::custom_domain::{CustomDomainPruner as _, FsCustomDomainStore};

    // A skipped record leaves its tenant's certificate looking orphaned.
    let dir = tempfile::tempdir().unwrap();
    let domains = dir.path().join("domains");
    std::fs::create_dir_all(&domains).unwrap();
    std::fs::write(domains.join("bad.json"), b"{").unwrap();
    let store = Arc::new(FsAcmeStore::new(dir.path().join("acme"), "staging"));
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(FsCustomDomainStore::new(&domains)),
        10,
    ));
    registry.load().await.unwrap();
    store
        .save_cert(
            &CertId::from_domains(&["app.clientco.com".to_owned()]),
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();

    let task = CustomDomainTask {
        registry,
        cache: Arc::new(CustomDomainCertCache::new(4)),
        certs: Arc::clone(&store) as Arc<dyn autumn_web::acme::store::AcmeStore>,
        provider: autumn_web::tls::crypto_provider(),
        verifier: TableVerifier::new(&[]),
        issuer: ScriptedIssuer::new(&[]),
        limiter: Arc::new(IssuanceLimiter::new(5, 50, 300, 86_400)),
        ingress: ExpectedIngress::default(),
        renew_before_days: 30,
        reporter: Arc::new(|_| {}),
        recovery: None,
        coordinator: Arc::new(autumn_web::scheduler::InProcessSchedulerCoordinator::new(
            "test-replica",
        )),
        leadership_degraded: false,
        cert_store_paths: Some(store.clone()),
        retained_cert_ids: HashSet::new(),
    };

    let err = task.prune(NOW + 86_400, false).await.unwrap_err();
    assert!(err.contains("bad.json"), "{err}");
    assert!(
        store
            .load_cert(&CertId::from_domains(&["app.clientco.com".to_owned()]))
            .await
            .unwrap()
            .is_some(),
        "nothing may be deleted"
    );
}

// ── AC5/AC6: restart and scale, against the real on-disk stores ──────────

#[tokio::test]
async fn a_restart_serves_every_connected_domain_without_reordering() {
    use autumn_web::custom_domain::{CustomDomainStore as _, FsCustomDomainStore};

    let dir = tempfile::tempdir().unwrap();
    let registry_dir = dir.path().join("domains");
    let certs = Arc::new(FsAcmeStore::new(dir.path().join("acme"), "staging"));
    let issuer = ScriptedIssuer::new(&[]);

    // First boot: connect two domains and let them go active.
    {
        let store = Arc::new(FsCustomDomainStore::new(&registry_dir));
        let registry = Arc::new(CustomDomainRegistry::new(store, 100));
        registry.load().await.unwrap();
        let task = task_over(
            Arc::clone(&registry),
            Arc::new(CustomDomainCertCache::new(8)),
            Arc::clone(&certs),
            TableVerifier::new(&[
                ("a.clientco.com", points_here()),
                ("b.clientco.com", points_here()),
            ]),
            Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
        );
        registry
            .register("a.clientco.com", "tenant-a", NOW)
            .await
            .unwrap();
        registry
            .register("b.clientco.com", "tenant-b", NOW)
            .await
            .unwrap();
        task.tick(NOW).await;
        assert_eq!(issuer.count(), 2);
    }

    // Second boot: fresh registry and cache over the SAME directories.
    let store = Arc::new(FsCustomDomainStore::new(&registry_dir));
    assert_eq!(
        store.load_all().await.unwrap().len(),
        2,
        "records must survive"
    );
    let registry = Arc::new(CustomDomainRegistry::new(store, 100));
    assert_eq!(registry.load().await.unwrap(), 2);
    let cache = Arc::new(CustomDomainCertCache::new(8));
    let task = task_over(
        Arc::clone(&registry),
        Arc::clone(&cache),
        Arc::clone(&certs),
        TableVerifier::new(&[]),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );

    // Routing survives.
    assert_eq!(
        registry.tenant_for_host("a.clientco.com").as_deref(),
        Some("tenant-a")
    );
    // Serving survives: the certificates load back from the store.
    for host in ["a.clientco.com", "b.clientco.com"] {
        assert!(task.warm(host).await, "{host} must reload from the store");
        assert!(cache.get(host).is_some());
    }
    // And nothing was re-ordered.
    task.tick(NOW + 1).await;
    assert_eq!(issuer.count(), 2, "a restart must not re-order anything");
}

#[tokio::test]
async fn a_thousand_domains_serve_the_right_certificate_through_a_cache_of_two_hundred() {
    use autumn_web::acme::tenant_domains::FsSniCertSource;
    use autumn_web::custom_domain::SniCertResolver;

    const DOMAINS: usize = 1000;
    const CACHE: usize = 200;

    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(MemoryCustomDomainStore::new()),
        DOMAINS,
    ));
    registry.load().await.unwrap();

    // Half the domains get the base fixture, half the renewed one, so "the
    // RIGHT certificate" is checkable rather than just "a certificate".
    for i in 0..DOMAINS {
        let host = format!("tenant{i}.clientco.com");
        let renewed = i % 2 == 1;
        let (chain, key) = if renewed {
            (RENEWED_CERT_PEM, RENEWED_KEY_PEM)
        } else {
            (CERT_PEM, KEY_PEM)
        };
        certs
            .save_cert(
                &CertId::from_domains(std::slice::from_ref(&host)),
                &autumn_web::acme::store::StoredCert {
                    chain_pem: chain.to_owned(),
                    key_pem: key.to_owned(),
                },
            )
            .await
            .unwrap();
        registry
            .register(&host, &format!("tenant-{i}"), NOW)
            .await
            .unwrap();
        registry
            .record_active(&host, NOW, NOW + 80 * 86_400)
            .await
            .unwrap();
    }

    let cache = Arc::new(CustomDomainCertCache::new(CACHE));
    let provider = autumn_web::tls::crypto_provider();
    let base = Arc::new(autumn_web::tls::ReloadableCertResolver::new(
        autumn_web::tls::certified_key_from_pem(CERT_PEM.as_bytes(), KEY_PEM.as_bytes(), &provider)
            .unwrap(),
    ));
    let resolver = SniCertResolver::new(
        base,
        vec!["myapp.com".to_owned()],
        Arc::clone(&registry),
        Arc::clone(&cache),
    )
    .with_source(Arc::new(FsSniCertSource::new(
        Arc::clone(&certs),
        Arc::clone(&provider),
    )));

    // The expected leaf DER for each half, to compare what SNI actually served.
    let plain =
        autumn_web::tls::certified_key_from_pem(CERT_PEM.as_bytes(), KEY_PEM.as_bytes(), &provider)
            .unwrap()
            .cert[0]
            .to_vec();
    let renewed = autumn_web::tls::certified_key_from_pem(
        RENEWED_CERT_PEM.as_bytes(),
        RENEWED_KEY_PEM.as_bytes(),
        &provider,
    )
    .unwrap()
    .cert[0]
        .to_vec();

    // Every domain resolves correctly, in an order that guarantees the cache
    // is thrashed — 1,000 lookups through 200 slots.
    for i in 0..DOMAINS {
        let host = format!("tenant{i}.clientco.com");
        let served = resolver
            .certificate_for(&host)
            .unwrap_or_else(|| panic!("{host} must be served"));
        let expected = if i % 2 == 1 { &renewed } else { &plain };
        assert_eq!(
            served.cert[0].as_ref(),
            expected.as_slice(),
            "{host} was served the wrong certificate"
        );
    }
    assert_eq!(cache.len(), CACHE, "the cache stayed bounded throughout");
    // An unregistered name is still refused, at scale.
    assert!(resolver.certificate_for("attacker.example.net").is_none());
}

// ── Codex round 1 ────────────────────────────────────────────────────────

#[tokio::test]
async fn a_certificate_cannot_activate_a_tenant_that_took_over_mid_order() {
    // The ownership check runs before `save_cert` awaits. If the owner is
    // offboarded and the hostname re-registered in that window, an
    // unconditional activation would carry the NEW tenant from pending_dns
    // straight to active on someone else's certificate, without its DNS ever
    // being verified.
    let h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.registry
        .record_verified("app.clientco.com", NOW)
        .await
        .unwrap();

    // Tenant B takes the hostname over while tenant A's order is in flight.
    h.registry.remove("app.clientco.com").await.unwrap();
    h.registry
        .register("app.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();

    // Activating for the ORIGINAL owner must not apply.
    let applied = h
        .registry
        .record_active_for("app.clientco.com", "tenant-a", NOW, NOW + 86_400)
        .await
        .unwrap();
    assert!(!applied, "activation must not cross tenants");

    let record = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(record.tenant, "tenant-b");
    assert_eq!(
        record.status,
        DomainStatus::PendingDns,
        "the new tenant must still prove its own DNS"
    );
    assert!(record.cert_not_after_unix.is_none());
    assert!(!h.registry.is_servable("app.clientco.com"));

    // Nor does it apply for the CURRENT owner while that record is still
    // `pending_dns`: a re-registration has not proved its own DNS yet, and
    // promoting it here would walk straight past the verification gate.
    assert!(
        !h.registry
            .record_active_for("app.clientco.com", "tenant-b", NOW, NOW + 86_400)
            .await
            .unwrap(),
        "a fresh registration must not be activated by an order it did not place"
    );

    // Once the new tenant has verified, activation applies.
    h.registry
        .record_verified("app.clientco.com", NOW)
        .await
        .unwrap();
    assert!(
        h.registry
            .record_active_for("app.clientco.com", "tenant-b", NOW, NOW + 86_400)
            .await
            .unwrap()
    );
    assert_eq!(
        h.registry.get("app.clientco.com").unwrap().status,
        DomainStatus::Active
    );
}

/// An issuer that hands the hostname to another tenant mid-order, reproducing
/// the window between `install`'s ownership check and its activation.
#[derive(Debug)]
struct TakeoverIssuer {
    registry: Arc<CustomDomainRegistry>,
}

impl DomainIssuer for TakeoverIssuer {
    fn issue<'a>(&'a self, hostname: &'a str) -> BoxFuture<'a, Result<IssuedCertificate, String>> {
        Box::pin(async move {
            self.registry.remove(hostname).await.unwrap();
            self.registry
                .register(hostname, "tenant-b", NOW)
                .await
                .unwrap();
            Ok(IssuedCertificate {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            })
        })
    }
}

#[tokio::test]
async fn a_certificate_issued_for_a_hostname_that_changed_hands_is_discarded() {
    // End to end through `install`: the takeover happens between the ownership
    // check and activation, so the certificate belongs to nobody and must not
    // be left on disk or in the cache.
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(MemoryCustomDomainStore::new()),
        10,
    ));
    registry.load().await.unwrap();
    let cache = Arc::new(CustomDomainCertCache::new(4));
    let task = task_over(
        Arc::clone(&registry),
        Arc::clone(&cache),
        Arc::clone(&certs),
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::new(TakeoverIssuer {
            registry: Arc::clone(&registry),
        }) as Arc<dyn DomainIssuer>,
    );

    registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    task.tick(NOW).await;

    let record = registry.get("app.clientco.com").unwrap();
    assert_eq!(record.tenant, "tenant-b");
    assert_eq!(
        record.status,
        DomainStatus::PendingDns,
        "the tenant that took the hostname over must still prove its own DNS"
    );
    assert!(cache.get("app.clientco.com").is_none());
    assert!(
        certs
            .load_cert(&CertId::from_domains(&["app.clientco.com".to_owned()]))
            .await
            .unwrap()
            .is_none(),
        "a certificate nobody owns must not be left on disk"
    );
}

/// An issuer that hands the hostname to another tenant and then fails, so the
/// error belongs to a tenant that no longer owns the domain.
#[derive(Debug)]
struct FailingTakeoverIssuer {
    registry: Arc<CustomDomainRegistry>,
}

impl DomainIssuer for FailingTakeoverIssuer {
    fn issue<'a>(&'a self, hostname: &'a str) -> BoxFuture<'a, Result<IssuedCertificate, String>> {
        Box::pin(async move {
            self.registry.remove(hostname).await.unwrap();
            self.registry
                .register(hostname, "tenant-b", NOW)
                .await
                .unwrap();
            Err("the CA rejected the order".to_owned())
        })
    }
}

#[tokio::test]
async fn a_failed_order_for_a_hostname_that_changed_hands_spares_the_new_tenant() {
    // The mirror of the discard case: the order fails after the takeover.
    // Charging the failure to whatever record holds the hostname would give
    // tenant B tenant A's error message and a backoff it never earned.
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(MemoryCustomDomainStore::new()),
        10,
    ));
    registry.load().await.unwrap();
    let cache = Arc::new(CustomDomainCertCache::new(4));
    let alerts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&alerts);
    let mut task = task_over(
        Arc::clone(&registry),
        cache,
        certs,
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::new(FailingTakeoverIssuer {
            registry: Arc::clone(&registry),
        }) as Arc<dyn DomainIssuer>,
    );
    task.reporter = Arc::new(move |message: String| sink.lock().unwrap().push(message));

    registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    task.tick(NOW).await;

    let record = registry.get("app.clientco.com").unwrap();
    assert_eq!(record.tenant, "tenant-b");
    assert_eq!(record.status, DomainStatus::PendingDns);
    assert!(
        record.failure_reason.is_none(),
        "the new tenant must not show the previous owner's error: {record:?}"
    );
    assert_eq!(record.consecutive_failures, 0);
    assert!(
        record.next_attempt_unix.is_none(),
        "the new tenant must not wait out a backoff it did not earn"
    );
    assert!(
        alerts.lock().unwrap().is_empty(),
        "a failure nobody owns must not page an operator"
    );
}

/// An issuer that offboards and re-registers the hostname for the SAME tenant
/// and then fails, so the error belongs to a registration that no longer
/// exists (#2655, item 1).
#[derive(Debug)]
struct FailingReregisterIssuer {
    registry: Arc<CustomDomainRegistry>,
    /// Also prove the successor's DNS before failing, so it is `Verified` —
    /// an orderable state — when the dead order's failure lands.
    verify_successor: bool,
}

impl DomainIssuer for FailingReregisterIssuer {
    fn issue<'a>(&'a self, hostname: &'a str) -> BoxFuture<'a, Result<IssuedCertificate, String>> {
        Box::pin(async move {
            self.registry.remove(hostname).await.unwrap();
            // Same tenant, new generation: `registered_at` moves on.
            self.registry
                .register(hostname, "tenant-a", NOW + 1)
                .await
                .unwrap();
            if self.verify_successor {
                self.registry
                    .record_verified(hostname, NOW + 1)
                    .await
                    .unwrap();
            }
            Err("the CA rejected the order".to_owned())
        })
    }
}

#[tokio::test]
async fn a_failed_order_for_a_hostname_that_was_re_registered_spares_the_new_generation() {
    // The same-tenant twin of the takeover test: the stale failure must not
    // charge the re-registered successor either — it is a fresh `PendingDns`
    // an order never flew against, so it gets no reason, no backoff, no
    // failure count, and no alert.
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(MemoryCustomDomainStore::new()),
        10,
    ));
    registry.load().await.unwrap();
    let cache = Arc::new(CustomDomainCertCache::new(4));
    let alerts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&alerts);
    let mut task = task_over(
        Arc::clone(&registry),
        cache,
        certs,
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::new(FailingReregisterIssuer {
            registry: Arc::clone(&registry),
            verify_successor: false,
        }) as Arc<dyn DomainIssuer>,
    );
    task.reporter = Arc::new(move |message: String| sink.lock().unwrap().push(message));

    registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    task.tick(NOW).await;

    let record = registry.get("app.clientco.com").unwrap();
    assert_eq!(record.tenant, "tenant-a");
    assert_eq!(record.status, DomainStatus::PendingDns);
    assert_eq!(
        record.registered_at_unix,
        NOW + 1,
        "the assertions below are about the re-registered generation"
    );
    assert!(
        record.failure_reason.is_none(),
        "the re-registered generation must not show the old order's error: {record:?}"
    );
    assert_eq!(record.consecutive_failures, 0);
    assert!(
        record.next_attempt_unix.is_none(),
        "the re-registered generation must not wait out a backoff it did not earn"
    );
    assert!(
        alerts.lock().unwrap().is_empty(),
        "a failure belonging to a dead registration must not page an operator"
    );
}

#[tokio::test]
async fn a_failed_order_spares_a_re_registered_successor_that_is_already_verified() {
    // Status alone cannot tell registrations apart: the successor here is
    // `Verified` — orderable — when the dead order's failure lands, so only
    // the per-registration token keeps the stale failure off it.
    let dir = tempfile::tempdir().unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path(), "staging"));
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::new(MemoryCustomDomainStore::new()),
        10,
    ));
    registry.load().await.unwrap();
    let cache = Arc::new(CustomDomainCertCache::new(4));
    let alerts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&alerts);
    let mut task = task_over(
        Arc::clone(&registry),
        cache,
        certs,
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::new(FailingReregisterIssuer {
            registry: Arc::clone(&registry),
            verify_successor: true,
        }) as Arc<dyn DomainIssuer>,
    );
    task.reporter = Arc::new(move |message: String| sink.lock().unwrap().push(message));

    registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    task.tick(NOW).await;

    let record = registry.get("app.clientco.com").unwrap();
    assert_eq!(record.registered_at_unix, NOW + 1);
    assert_eq!(record.status, DomainStatus::Verified);
    assert!(
        record.failure_reason.is_none(),
        "a verified successor must not show the dead order's error: {record:?}"
    );
    assert_eq!(record.consecutive_failures, 0);
    assert!(record.next_attempt_unix.is_none());
    assert!(
        alerts.lock().unwrap().is_empty(),
        "a failure belonging to a dead registration must not page an operator"
    );
}

#[tokio::test]
async fn a_failure_is_recorded_only_for_the_tenant_and_generation_that_still_own_the_hostname() {
    let registry = CustomDomainRegistry::new(Arc::new(MemoryCustomDomainStore::new()), 10);
    registry.load().await.unwrap();
    registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    registry.remove("app.clientco.com").await.unwrap();
    registry
        .register("app.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();

    // A failure must never charge a tenant that does not own the hostname.
    assert!(
        !registry
            .record_failure_for("app.clientco.com", "tenant-a", NOW, "stale", 300)
            .await
            .unwrap()
    );
    assert!(
        registry
            .get("app.clientco.com")
            .unwrap()
            .failure_reason
            .is_none()
    );

    // ...and never a `PendingDns` record either, even for its own tenant: an
    // order never flies against one, so a failure arriving for it is stale
    // (#2655, item 1).
    assert!(
        !registry
            .record_failure_for("app.clientco.com", "tenant-b", NOW, "stale", 300)
            .await
            .unwrap(),
        "a failure must not charge a re-registered generation"
    );
    assert!(
        registry
            .get("app.clientco.com")
            .unwrap()
            .failure_reason
            .is_none()
    );

    // Once the record is the orderable generation, its own tenant's failure
    // applies.
    registry
        .record_verified("app.clientco.com", NOW)
        .await
        .unwrap();
    assert!(
        registry
            .record_failure_for("app.clientco.com", "tenant-b", NOW, "mine", 300)
            .await
            .unwrap()
    );
    let record = registry.get("app.clientco.com").unwrap();
    assert_eq!(record.failure_reason.as_deref(), Some("mine"));
    assert_eq!(record.next_attempt_unix, Some(NOW + 300));
}

// ── #2642: ownership proof by TXT token ──────────────────────────────────

/// A hostname that already points here is not verified until the registering
/// tenant publishes ITS token: pointing here is exactly what a dangling record
/// left by someone else also does.
#[tokio::test]
async fn a_hostname_already_pointing_here_waits_for_the_tenants_txt_token() {
    let issuer = ScriptedIssuer::new(&[]);
    let verifier = TableVerifier::new(&[("app.clientco.com", points_here())]);
    let h = strict_harness(
        Arc::clone(&verifier) as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    let domain = h
        .registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;
    let pending = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(pending.status, DomainStatus::PendingDns);
    let reason = pending.failure_reason.unwrap();
    assert!(
        reason.contains("_autumn-challenge.app.clientco.com"),
        "{reason}"
    );
    assert_eq!(issuer.count(), 0, "no order before ownership is proven");

    verifier.publish(
        "app.clientco.com",
        domain.verification_token.as_deref().unwrap(),
    );
    h.task.tick(NOW + 100_000).await;
    assert_eq!(
        h.registry.get("app.clientco.com").unwrap().status,
        DomainStatus::Active
    );
    assert_eq!(issuer.count(), 1);
}

/// The takeover from #2642, end to end: tenant A connects a domain and
/// offboards, leaving its CNAME and TXT records behind. Tenant B registers the
/// same hostname. DNS still points here and still carries A's token, and
/// neither proves anything for B.
#[tokio::test]
async fn a_new_tenant_cannot_inherit_an_offboarded_tenants_verification() {
    let issuer = ScriptedIssuer::new(&[]);
    let verifier = TableVerifier::new(&[("app.clientco.com", points_here())]);
    let h = strict_harness(
        Arc::clone(&verifier) as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );

    let a = h
        .registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    let token_a = a.verification_token.unwrap();
    verifier.publish("app.clientco.com", &token_a);
    h.task.tick(NOW).await;
    assert_eq!(
        h.registry.tenant_for_host("app.clientco.com").as_deref(),
        Some("tenant-a")
    );
    assert_eq!(issuer.count(), 1);

    // A leaves. Its DNS records do not.
    h.task.offboard("app.clientco.com").await.unwrap();

    let b = h
        .registry
        .register("app.clientco.com", "tenant-b", NOW + 10)
        .await
        .unwrap();
    assert_ne!(b.verification_token.as_deref(), Some(token_a.as_str()));
    for tick in 1..=5 {
        h.task.tick(NOW + tick * 100_000).await;
    }
    let record = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(record.tenant, "tenant-b");
    assert_eq!(record.status, DomainStatus::PendingDns);
    assert!(h.registry.tenant_for_host("app.clientco.com").is_none());
    assert_eq!(issuer.count(), 1, "zero orders for tenant B");

    // Only B publishing B's own token lets it through.
    verifier.publish("app.clientco.com", b.verification_token.as_deref().unwrap());
    h.task.tick(NOW + 1_000_000).await;
    assert_eq!(
        h.registry.tenant_for_host("app.clientco.com").as_deref(),
        Some("tenant-b")
    );
    assert_eq!(issuer.count(), 2);
}

/// An `active` domain from before tokens proved control under the old rule. It
/// keeps serving and keeps renewing without one.
#[tokio::test]
async fn a_grandfathered_active_domain_renews_without_a_token() {
    use autumn_web::custom_domain::{CustomDomainStore as _, FsCustomDomainStore};

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FsCustomDomainStore::new(dir.path().join("domains")));
    let writer = CustomDomainRegistry::new(store.clone(), 10);
    writer.load().await.unwrap();
    writer
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    // Inside the 30-day renew window.
    writer
        .record_active("app.clientco.com", NOW, NOW + 10 * 86_400)
        .await
        .unwrap();
    let mut legacy = writer.get("app.clientco.com").unwrap();
    legacy.verification_token = None;
    store.save(&legacy).await.unwrap();

    let registry = Arc::new(CustomDomainRegistry::new(store, 10));
    registry.load().await.unwrap();
    let certs = Arc::new(FsAcmeStore::new(dir.path().join("acme"), "staging"));
    let issuer = ScriptedIssuer::new(&[]);
    let task = CustomDomainTask {
        // No TXT anywhere: a renewal must not ask for one.
        verifier: TableVerifier::new(&[("app.clientco.com", points_here())]),
        ..task_over(
            Arc::clone(&registry),
            Arc::new(CustomDomainCertCache::new(8)),
            certs,
            TableVerifier::new(&[]),
            Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
        )
    };

    task.tick(NOW).await;
    let record = registry.get("app.clientco.com").unwrap();
    assert_eq!(record.status, DomainStatus::Active);
    assert!(record.verification_token.is_none());
    assert_eq!(
        registry.tenant_for_host("app.clientco.com").as_deref(),
        Some("tenant-a")
    );
    assert_eq!(
        issuer.calls(),
        vec!["app.clientco.com".to_owned()],
        "renewed"
    );
}

/// The TXT lookup awaits. If the hostname changes hands during it, the result
/// was graded against the old registration's token and must not promote the
/// new one.
#[tokio::test]
async fn a_txt_result_for_a_registration_that_changed_hands_is_discarded() {
    /// Re-registers the hostname for tenant B mid-lookup, then answers with
    /// tenant A's token.
    struct HandoverVerifier {
        registry: std::sync::OnceLock<Arc<CustomDomainRegistry>>,
    }
    impl DomainVerifier for HandoverVerifier {
        fn observe<'a>(&'a self, _hostname: &'a str) -> BoxFuture<'a, ObservedTarget> {
            Box::pin(async move { points_here() })
        }
        fn observe_txt<'a>(&'a self, name: &'a str) -> BoxFuture<'a, ObservedTxt> {
            Box::pin(async move {
                let registry = self.registry.get().unwrap();
                let host = name.strip_prefix("_autumn-challenge.").unwrap();
                let old = registry.get(host).unwrap();
                registry.remove(host).await.unwrap();
                registry.register(host, "tenant-b", NOW + 1).await.unwrap();
                ObservedTxt::Values(old.verification_token.into_iter().collect())
            })
        }
    }

    let verifier = Arc::new(HandoverVerifier {
        registry: std::sync::OnceLock::new(),
    });
    let issuer = ScriptedIssuer::new(&[]);
    let h = strict_harness(
        Arc::clone(&verifier) as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    verifier.registry.set(Arc::clone(&h.registry)).ok().unwrap();
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task.tick(NOW).await;
    let record = h.registry.get("app.clientco.com").unwrap();
    assert_eq!(record.tenant, "tenant-b");
    assert_eq!(record.status, DomainStatus::PendingDns);
    assert!(
        record.failure_reason.is_none(),
        "A's result is not B's failure either"
    );
    assert_eq!(issuer.count(), 0);
}

/// Codex review on #2936: each verification can wait out a DNS timeout, so a
/// pass over many pending domains must not add those waits up.
#[tokio::test(start_paused = true)]
async fn pending_domains_are_verified_at_the_same_time() {
    struct SlowVerifier;
    impl DomainVerifier for SlowVerifier {
        fn observe<'a>(&'a self, _hostname: &'a str) -> BoxFuture<'a, ObservedTarget> {
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_secs(6)).await;
                ObservedTarget::None
            })
        }
        fn observe_txt<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, ObservedTxt> {
            Box::pin(async move { ObservedTxt::Values(Vec::new()) })
        }
    }

    let issuer = ScriptedIssuer::new(&[]);
    let h = strict_harness(Arc::new(SlowVerifier), issuer as Arc<dyn DomainIssuer>);
    for i in 0..32 {
        h.registry
            .register(&format!("app{i}.clientco.com"), "tenant-a", NOW)
            .await
            .unwrap();
    }

    let started = tokio::time::Instant::now();
    h.task.tick(NOW).await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(32 * 6 / 4),
        "one pass took {elapsed:?}"
    );
    for i in 0..32 {
        let domain = h.registry.get(&format!("app{i}.clientco.com")).unwrap();
        assert!(domain.failure_reason.is_some(), "app{i} was not verified");
    }
}

// ── One tenant's slow DNS cannot stall the others (#2650) ────────────────

/// Names starting `slow` never answer; every other name points here.
struct BlackholeVerifier;

impl DomainVerifier for BlackholeVerifier {
    fn observe<'a>(&'a self, hostname: &'a str) -> BoxFuture<'a, ObservedTarget> {
        Box::pin(async move {
            if hostname.starts_with("slow") {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            }
            points_here()
        })
    }
    fn observe_txt<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, ObservedTxt> {
        Box::pin(async { ObservedTxt::Values(Vec::new()) })
    }
}

/// Registers `host` as active with a stored certificate inside its renew window.
async fn register_due_for_renewal(h: &Harness, host: &str) {
    h.task
        .certs
        .save_cert(
            &CertId::from_domains(&[host.to_owned()]),
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();
    h.registry.register(host, "tenant-b", NOW).await.unwrap();
    h.registry
        .record_active(host, NOW, NOW + 10 * 86_400)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn hung_verifications_do_not_delay_issuance_or_renewal() {
    let budget = std::time::Duration::from_secs(5);
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        Arc::new(BlackholeVerifier),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    for i in 0..64 {
        h.registry
            .register(&format!("slow{i}.clientco.com"), "tenant-a", NOW)
            .await
            .unwrap();
    }
    h.registry
        .register("ready.clientco.com", "tenant-c", NOW)
        .await
        .unwrap();
    h.registry
        .record_verified("ready.clientco.com", NOW)
        .await
        .unwrap();
    register_due_for_renewal(&h, "renew.clientco.com").await;

    let started = tokio::time::Instant::now();
    h.task.tick_within(NOW, budget).await;

    assert!(
        started.elapsed() <= budget + std::time::Duration::from_millis(100),
        "the pass took {:?}",
        started.elapsed()
    );
    let calls = issuer.calls();
    assert!(
        calls.contains(&"ready.clientco.com".to_owned()),
        "{calls:?}"
    );
    assert!(
        calls.contains(&"renew.clientco.com".to_owned()),
        "{calls:?}"
    );
}

/// Hangs `slow*` names while `hang` is set; every name points here.
struct GateVerifier(std::sync::atomic::AtomicBool);

impl DomainVerifier for GateVerifier {
    fn observe<'a>(&'a self, hostname: &'a str) -> BoxFuture<'a, ObservedTarget> {
        Box::pin(async move {
            if hostname.starts_with("slow") && self.0.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            }
            points_here()
        })
    }
    fn observe_txt<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, ObservedTxt> {
        Box::pin(async { ObservedTxt::Values(Vec::new()) })
    }
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_domain_is_verified_once_its_backoff_ends() {
    let gate = Arc::new(GateVerifier(std::sync::atomic::AtomicBool::new(true)));
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        Arc::clone(&gate) as Arc<dyn DomainVerifier>,
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("slow.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();

    h.task
        .tick_within(NOW, std::time::Duration::from_secs(5))
        .await;
    let record = h.registry.get("slow.clientco.com").unwrap();
    assert_eq!(
        record.failure_reason.as_deref(),
        Some("the DNS lookup timed out")
    );
    assert!(h.registry.pending_verification(NOW + 1).is_empty());

    gate.0.store(false, Ordering::SeqCst);
    h.task.tick(NOW + 1_000).await;
    assert_eq!(issuer.calls(), vec!["slow.clientco.com".to_owned()]);
}

#[tokio::test(start_paused = true)]
async fn hung_names_that_sort_first_cannot_starve_a_healthy_domain() {
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        Arc::new(BlackholeVerifier),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    for i in 0..32 {
        h.registry
            .register(&format!("slow{i:02}.clientco.com"), "tenant-a", NOW)
            .await
            .unwrap();
    }
    h.registry
        .register("zhealthy.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();

    // Tick one times out the first 16 and cuts off the rest. Those 16 are in
    // backoff on tick two, so the next 16 take the slots and the healthy
    // domain is reached.
    let budget = std::time::Duration::from_secs(30);
    h.task.tick_within(NOW, budget).await;
    h.task.tick_within(NOW + 100, budget).await;

    assert_eq!(issuer.calls(), vec!["zhealthy.clientco.com".to_owned()]);
    let timed_out = h.registry.get("slow00.clientco.com").unwrap();
    assert_eq!(
        timed_out.failure_reason.as_deref(),
        Some("the DNS lookup timed out")
    );
}

/// A short poll interval gives verification a budget below the per-domain
/// limit. Cut-off checks must still back off, or the same names return first.
#[tokio::test(start_paused = true)]
async fn a_short_budget_still_lets_hung_names_yield_their_slots() {
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        Arc::new(BlackholeVerifier),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    for i in 0..20 {
        h.registry
            .register(&format!("slow{i:02}.clientco.com"), "tenant-a", NOW)
            .await
            .unwrap();
    }
    h.registry
        .register("zhealthy.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();

    let budget = std::time::Duration::from_secs(12);
    h.task.tick_within(NOW, budget).await;
    h.task.tick_within(NOW + 100, budget).await;

    assert_eq!(issuer.calls(), vec!["zhealthy.clientco.com".to_owned()]);
}

/// A store whose saves take `delay` once armed.
#[derive(Debug, Default)]
struct SlowSaveStore {
    inner: MemoryCustomDomainStore,
    delay_secs: AtomicUsize,
}

impl autumn_web::custom_domain::CustomDomainStore for SlowSaveStore {
    fn load_all(
        &self,
    ) -> autumn_web::custom_domain::StoreFuture<
        '_,
        std::io::Result<Vec<autumn_web::custom_domain::CustomDomain>>,
    > {
        self.inner.load_all()
    }

    fn save<'a>(
        &'a self,
        domain: &'a autumn_web::custom_domain::CustomDomain,
    ) -> autumn_web::custom_domain::StoreFuture<'a, std::io::Result<()>> {
        Box::pin(async move {
            let secs = self.delay_secs.load(Ordering::SeqCst) as u64;
            tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
            self.inner.save(domain).await
        })
    }

    fn delete<'a>(
        &'a self,
        hostname: &'a str,
    ) -> autumn_web::custom_domain::StoreFuture<'a, std::io::Result<()>> {
        self.inner.delete(hostname)
    }
}

/// The budget limits DNS work only. A save that starts must finish, or a
/// detached write could land after a newer record or an offboard.
#[tokio::test(start_paused = true)]
async fn the_budget_never_cancels_a_registry_write() {
    let store = Arc::new(SlowSaveStore::default());
    let h = harness(
        Arc::new(BlackholeVerifier),
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    );
    let registry = Arc::new(CustomDomainRegistry::new(
        Arc::clone(&store) as Arc<dyn autumn_web::custom_domain::CustomDomainStore>,
        100,
    ));
    registry.load().await.unwrap();
    registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    let task = CustomDomainTask {
        registry: Arc::clone(&registry),
        verifier: owner_publishes(Arc::new(BlackholeVerifier), &registry),
        ..h.task
    };

    // DNS answers at once. The save then outlasts the 2 second budget.
    store.delay_secs.store(3, Ordering::SeqCst);
    task.tick_within(NOW, std::time::Duration::from_secs(2))
        .await;

    let record = registry.get("app.clientco.com").unwrap();
    assert_ne!(
        record.status,
        DomainStatus::PendingDns,
        "the save was cut off"
    );
}

/// A slow ingress lookup says nothing about the tenant's domain. The renewal
/// goes ahead, as it does for any other slow lookup.
#[tokio::test(start_paused = true)]
async fn a_slow_ingress_lookup_does_not_skip_a_renewal() {
    struct SlowIngress;
    impl DomainVerifier for SlowIngress {
        fn observe<'a>(&'a self, hostname: &'a str) -> BoxFuture<'a, ObservedTarget> {
            Box::pin(async move {
                if hostname == "ingress.myapp.com" {
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                }
                points_here()
            })
        }
        fn observe_txt<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, ObservedTxt> {
            Box::pin(async { ObservedTxt::Values(Vec::new()) })
        }
    }

    let issuer = ScriptedIssuer::new(&[]);
    let mut h = harness(
        Arc::new(SlowIngress),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    h.task.ingress = ExpectedIngress {
        hostname: Some("ingress.myapp.com".to_owned()),
        ipv4: vec![],
        ipv6: vec![],
    };
    register_due_for_renewal(&h, "renew.clientco.com").await;

    h.task.tick(NOW).await;

    assert_eq!(issuer.calls(), vec!["renew.clientco.com".to_owned()]);
    let record = h.registry.get("renew.clientco.com").unwrap();
    assert!(
        record.failure_reason.is_none(),
        "{:?}",
        record.failure_reason
    );
}

/// With a tiny backoff, a failure expires before the next tick. Repeat
/// offenders must still go behind domains that have not failed.
#[tokio::test(start_paused = true)]
async fn domains_that_keep_timing_out_go_behind_the_rest() {
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness_with_limiter(
        Arc::new(BlackholeVerifier),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
        IssuanceLimiter::new(5, 50, 1, 1),
    );
    for i in 0..64 {
        h.registry
            .register(&format!("slow{i:02}.clientco.com"), "tenant-a", NOW)
            .await
            .unwrap();
    }
    h.registry
        .register("zhealthy.clientco.com", "tenant-b", NOW)
        .await
        .unwrap();

    let budget = std::time::Duration::from_secs(30);
    for tick in 0..4 {
        h.task.tick_within(NOW + tick * 100, budget).await;
    }

    assert_eq!(issuer.calls(), vec!["zhealthy.clientco.com".to_owned()]);
}

#[tokio::test(start_paused = true)]
async fn hung_renewal_rechecks_run_at_the_same_time_and_time_out() {
    let issuer = ScriptedIssuer::new(&[]);
    let h = harness(
        Arc::new(BlackholeVerifier),
        Arc::clone(&issuer) as Arc<dyn DomainIssuer>,
    );
    for i in 0..32 {
        register_due_for_renewal(&h, &format!("slow{i}.clientco.com")).await;
    }
    register_due_for_renewal(&h, "renew.clientco.com").await;

    let started = tokio::time::Instant::now();
    h.task.tick(NOW).await;

    assert!(
        started.elapsed() <= std::time::Duration::from_secs(30),
        "the pass took {:?}",
        started.elapsed()
    );
    // A re-check that times out is a blip: the renewal goes ahead.
    assert_eq!(issuer.calls().len(), 33);
    assert!(
        h.registry
            .get("slow0.clientco.com")
            .unwrap()
            .failure_reason
            .is_none()
    );
}

// ── Certificate and cache writes sit inside the hostname gate (#2649) ────

/// Time for a spawned task to run into whatever it will block on.
async fn settle() {
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
}

/// Bounds a wait, so a lost wake-up fails the test instead of hanging it.
async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), fut)
        .await
        .expect("timed out: the code under test never reached the seam, or deadlocked")
}

/// Suspends the first caller of [`hit`](Self::hit) until the test releases it.
#[derive(Debug)]
struct PausePoint {
    armed: Mutex<
        Option<(
            futures::channel::oneshot::Sender<()>,
            futures::channel::oneshot::Receiver<()>,
        )>,
    >,
}

/// The test's side of a [`PausePoint`].
struct PauseHandle {
    entered: futures::channel::oneshot::Receiver<()>,
    release: futures::channel::oneshot::Sender<()>,
}

impl PausePoint {
    fn armed() -> (Arc<Self>, PauseHandle) {
        let (entered_tx, entered) = futures::channel::oneshot::channel();
        let (release, release_rx) = futures::channel::oneshot::channel();
        (
            Arc::new(Self {
                armed: Mutex::new(Some((entered_tx, release_rx))),
            }),
            PauseHandle { entered, release },
        )
    }

    fn disarmed() -> Arc<Self> {
        Arc::new(Self {
            armed: Mutex::new(None),
        })
    }

    async fn hit(&self) {
        let armed = self.armed.lock().unwrap().take();
        if let Some((entered, release)) = armed {
            let _ = entered.send(());
            let _ = release.await;
        }
    }
}

impl PauseHandle {
    /// Wait for the code under test to reach the pause.
    async fn reached(&mut self) {
        within(&mut self.entered)
            .await
            .expect("the pause point was dropped unreached");
    }

    fn release(self) {
        let _ = self.release.send(());
    }
}

/// A certificate store that can suspend a load after it read, or a delete
/// before it removes anything.
#[derive(Debug)]
struct HookedCertStore {
    inner: Arc<FsAcmeStore>,
    after_load: Arc<PausePoint>,
    before_delete: Arc<PausePoint>,
}

impl HookedCertStore {
    fn new(
        inner: Arc<FsAcmeStore>,
        after_load: Arc<PausePoint>,
        before_delete: Arc<PausePoint>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            after_load,
            before_delete,
        })
    }
}

impl autumn_web::acme::store::AcmeStore for HookedCertStore {
    fn load_account(
        &self,
    ) -> autumn_web::acme::store::StoreFuture<'_, std::io::Result<Option<Vec<u8>>>> {
        self.inner.load_account()
    }

    fn save_account<'a>(
        &'a self,
        data: &'a [u8],
    ) -> autumn_web::acme::store::StoreFuture<'a, std::io::Result<()>> {
        self.inner.save_account(data)
    }

    fn load_cert<'a>(
        &'a self,
        id: &'a CertId,
    ) -> autumn_web::acme::store::StoreFuture<
        'a,
        std::io::Result<Option<autumn_web::acme::store::StoredCert>>,
    > {
        Box::pin(async move {
            let loaded = self.inner.load_cert(id).await;
            self.after_load.hit().await;
            loaded
        })
    }

    fn save_cert<'a>(
        &'a self,
        id: &'a CertId,
        cert: &'a autumn_web::acme::store::StoredCert,
    ) -> autumn_web::acme::store::StoreFuture<'a, std::io::Result<()>> {
        self.inner.save_cert(id, cert)
    }

    fn delete_cert<'a>(
        &'a self,
        id: &'a CertId,
    ) -> autumn_web::acme::store::StoreFuture<'a, std::io::Result<()>> {
        Box::pin(async move {
            self.before_delete.hit().await;
            self.inner.delete_cert(id).await
        })
    }
}

/// An issuer whose first certificate is the original fixture and every later
/// one the renewed fixture.
#[derive(Debug, Default)]
struct RenewingOnSecondOrder(AtomicUsize);

impl DomainIssuer for RenewingOnSecondOrder {
    fn issue<'a>(&'a self, _hostname: &'a str) -> BoxFuture<'a, Result<IssuedCertificate, String>> {
        Box::pin(async move {
            let (chain_pem, key_pem) = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                (CERT_PEM, KEY_PEM)
            } else {
                (RENEWED_CERT_PEM, RENEWED_KEY_PEM)
            };
            Ok(IssuedCertificate {
                chain_pem: chain_pem.to_owned(),
                key_pem: key_pem.to_owned(),
            })
        })
    }
}

fn cert_id(host: &str) -> CertId {
    CertId::from_domains(&[host.to_owned()])
}

/// Register `host` for `tenant` and drive it through one tick, as a successor
/// to whoever held the hostname before.
async fn successor_issues(task: Arc<CustomDomainTask>, host: &str, tenant: &str) {
    task.registry.register(host, tenant, NOW + 1).await.unwrap();
    task.tick(NOW + 1).await;
}

#[tokio::test]
async fn a_certificate_written_during_the_prunes_deletion_pass_survives() {
    // A stale pair sits at the id of a hostname with no record. The prune
    // decides it is an orphan; while it deletes, that hostname registers and
    // completes an issuance. The new certificate must not be swept up with the
    // stale one.
    let mut h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    );
    let (before_delete, mut pause) = PausePoint::armed();
    h.task.certs =
        HookedCertStore::new(Arc::clone(&h.store), PausePoint::disarmed(), before_delete);
    h.store
        .save_cert(
            &cert_id("app.clientco.com"),
            &autumn_web::acme::store::StoredCert {
                chain_pem: RENEWED_CERT_PEM.to_owned(),
                key_pem: RENEWED_KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();
    let store = Arc::clone(&h.store);
    let registry = Arc::clone(&h.registry);
    let task = Arc::new(h.task);

    let prune = tokio::spawn({
        let task = Arc::clone(&task);
        async move { autumn_web::custom_domain::CustomDomainPruner::prune(&*task, NOW, false).await }
    });
    pause.reached().await;
    let successor = tokio::spawn(successor_issues(
        Arc::clone(&task),
        "app.clientco.com",
        "tenant-b",
    ));
    settle().await;
    pause.release();

    assert_eq!(within(prune).await.unwrap().unwrap(), 1);
    within(successor).await.unwrap();

    let stored = store
        .load_cert(&cert_id("app.clientco.com"))
        .await
        .unwrap()
        .expect("the certificate issued during the prune must survive it");
    assert_eq!(stored.chain_pem, CERT_PEM);
    assert_eq!(
        registry.get("app.clientco.com").unwrap().status,
        DomainStatus::Active
    );
}

#[tokio::test]
async fn an_offboard_leaves_the_certificate_of_a_successor_that_issues_during_it() {
    // The offboard has removed the record and is deleting the certificate. A
    // successor registers and completes a CA issuance in that window. Its
    // certificate and cache entry must both be intact afterwards.
    let mut h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;
    let (before_delete, mut pause) = PausePoint::armed();
    h.task.certs =
        HookedCertStore::new(Arc::clone(&h.store), PausePoint::disarmed(), before_delete);
    let store = Arc::clone(&h.store);
    let registry = Arc::clone(&h.registry);
    let cache = Arc::clone(&h.cache);
    let task = Arc::new(h.task);

    let offboard = tokio::spawn({
        let task = Arc::clone(&task);
        async move { task.offboard("app.clientco.com").await }
    });
    pause.reached().await;
    let successor = tokio::spawn(successor_issues(
        Arc::clone(&task),
        "app.clientco.com",
        "tenant-b",
    ));
    settle().await;
    pause.release();

    assert!(within(offboard).await.unwrap().unwrap());
    within(successor).await.unwrap();

    assert!(
        store
            .load_cert(&cert_id("app.clientco.com"))
            .await
            .unwrap()
            .is_some(),
        "the successor's certificate must survive the offboard"
    );
    assert!(cache.get("app.clientco.com").is_some());
    assert_eq!(
        registry.get("app.clientco.com").unwrap().status,
        DomainStatus::Active
    );
}

#[tokio::test]
async fn a_successor_is_never_active_with_nothing_durable_after_a_slow_tenant_teardown() {
    // A slow `delete_cert` is pending while the hostname is taken again. Once
    // everything settles, "active" must mean "the certificate is on disk".
    let mut h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;
    let (before_delete, mut pause) = PausePoint::armed();
    h.task.certs =
        HookedCertStore::new(Arc::clone(&h.store), PausePoint::disarmed(), before_delete);
    let store = Arc::clone(&h.store);
    let registry = Arc::clone(&h.registry);
    let task = Arc::new(h.task);

    let teardown = tokio::spawn({
        let task = Arc::clone(&task);
        async move {
            task.offboard_tenant(&autumn_web::tenancy::TenantId::new("tenant-a"))
                .await
        }
    });
    pause.reached().await;
    let successor = tokio::spawn(successor_issues(
        Arc::clone(&task),
        "app.clientco.com",
        "tenant-b",
    ));
    settle().await;
    pause.release();

    assert_eq!(within(teardown).await.unwrap().unwrap(), 1);
    within(successor).await.unwrap();

    let record = registry.get("app.clientco.com").unwrap();
    assert_eq!(record.status, DomainStatus::Active);
    assert!(
        store
            .load_cert(&cert_id("app.clientco.com"))
            .await
            .unwrap()
            .is_some(),
        "an active domain must have a durable certificate"
    );
}

#[tokio::test]
async fn a_cold_load_that_overlaps_a_renewal_cannot_publish_the_older_pair() {
    // A warm loads the stored pair and is preempted; a renewal then persists
    // and caches the new pair. The warm must not publish its stale copy over
    // it: the registry already records the new `notAfter`, so nothing would
    // schedule a repair.
    let mut h = harness(
        TableVerifier::new(&[("app.clientco.com", points_here())]),
        Arc::new(RenewingOnSecondOrder::default()) as Arc<dyn DomainIssuer>,
    );
    h.registry
        .register("app.clientco.com", "tenant-a", NOW)
        .await
        .unwrap();
    h.task.tick(NOW).await;
    // Inside the renew window, so the next tick orders again.
    h.registry
        .record_active("app.clientco.com", NOW, NOW + 10 * 86_400)
        .await
        .unwrap();
    h.cache.remove("app.clientco.com");
    let (after_load, mut pause) = PausePoint::armed();
    h.task.certs = HookedCertStore::new(Arc::clone(&h.store), after_load, PausePoint::disarmed());
    let cache = Arc::clone(&h.cache);
    let task = Arc::new(h.task);

    let warm = tokio::spawn({
        let task = Arc::clone(&task);
        async move { task.warm("app.clientco.com").await }
    });
    pause.reached().await;
    let renewal = tokio::spawn({
        let task = Arc::clone(&task);
        async move { task.tick(NOW).await }
    });
    settle().await;
    pause.release();

    within(warm).await.unwrap();
    within(renewal).await.unwrap();

    let renewed = autumn_web::tls::certified_key_from_pem(
        RENEWED_CERT_PEM.as_bytes(),
        RENEWED_KEY_PEM.as_bytes(),
        &autumn_web::tls::crypto_provider(),
    )
    .unwrap();
    let served = cache.get("app.clientco.com").unwrap();
    assert_eq!(
        served.cert[0], renewed.cert[0],
        "the cache must hold the renewed certificate"
    );
}

#[tokio::test]
async fn a_dry_run_prune_counts_what_a_real_one_deletes() {
    let h = harness(
        TableVerifier::new(&[]),
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    );
    for host in ["gone-a.clientco.com", "gone-b.clientco.com"] {
        h.store
            .save_cert(
                &cert_id(host),
                &autumn_web::acme::store::StoredCert {
                    chain_pem: CERT_PEM.to_owned(),
                    key_pem: KEY_PEM.to_owned(),
                },
            )
            .await
            .unwrap();
    }
    let prune =
        |dry_run| autumn_web::custom_domain::CustomDomainPruner::prune(&h.task, NOW, dry_run);

    assert_eq!(prune(true).await.unwrap(), 2);
    assert_eq!(
        h.store.list_certs().unwrap().len(),
        2,
        "a dry run deletes nothing"
    );
    assert_eq!(prune(false).await.unwrap(), 2);
    assert!(h.store.list_certs().unwrap().is_empty());
    assert_eq!(prune(false).await.unwrap(), 0);
}

#[tokio::test]
async fn a_prune_does_not_count_a_certificate_it_could_not_delete() {
    let mut h = harness(
        TableVerifier::new(&[]),
        ScriptedIssuer::new(&[]) as Arc<dyn DomainIssuer>,
    );
    h.task.certs = Arc::new(UndeletableCertStore(Arc::clone(&h.store)))
        as Arc<dyn autumn_web::acme::store::AcmeStore>;
    h.store
        .save_cert(
            &cert_id("gone.clientco.com"),
            &autumn_web::acme::store::StoredCert {
                chain_pem: CERT_PEM.to_owned(),
                key_pem: KEY_PEM.to_owned(),
            },
        )
        .await
        .unwrap();

    let removed = autumn_web::custom_domain::CustomDomainPruner::prune(&h.task, NOW, false)
        .await
        .unwrap();

    assert_eq!(removed, 0);
    assert_eq!(h.store.list_certs().unwrap().len(), 1);
}
