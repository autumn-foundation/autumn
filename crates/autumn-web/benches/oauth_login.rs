//! Finishes social sign-ins against a real HTTP identity provider, so the cost
//! of one login can be profiled.
//!
//! Each iteration calls [`oauth2_finish_login`] the way a generated
//! `/auth/{provider}/callback` route does: with the session that
//! `oauth2_authorize_url` left behind (state, nonce and PKCE verifier) and the
//! `code` + `state` of the callback. The framework then checks the state,
//! exchanges the code at the token endpoint, gets the user's claims, checks the
//! nonce and rotates the session id.
//!
//! - `--provider oidc` (the default, and the profiled one): the token response
//!   carries an RS256 `id_token`. The framework fetches the provider's three-key
//!   JWKS and verifies the signature. The Google and Microsoft presets.
//! - `--provider github`: no `id_token`. The framework fetches the userinfo
//!   endpoint with the access token.
//!
//! The provider is two axum servers on loopback, on the same current-thread
//! runtime: one for the token endpoint and one for JWKS and userinfo, because
//! Google and GitHub serve them from different hosts. Their cost is in the
//! profile. They answer with fixed bodies. The `id_token` was signed once, by a
//! key that no longer exists, so no signing is in the profile. The session is
//! seeded with the nonce that token carries.
//!
//! Plain HTTP only. A real provider is on `https`, so each connection a login
//! opens there also makes a TLS handshake, which this bench does not measure.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench oauth_login --features oauth2
//! BIN=$(find target/release/deps -maxdepth 1 -name "oauth_login-*" -type f ! -name "*.d")
//!
//! # Instruction profile, marginal per login (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --logins 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --logins 500
//!
//! # Syscalls per login.
//! strace -f -c "$BIN" --logins 500
//! ```
//!
//! `--logins N` finishes N logins after a fixed 20-login warm-up. The last line
//! says how many connections the provider accepted.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use autumn_web::auth::{OAuth2Callback, OAuth2ProviderConfig, oauth2_finish_login};
use autumn_web::session::Session;
use axum::serve::ListenerExt as _;
use base64::Engine as _;

const WARM_UP: u64 = 20;
const NONCE: &str = "bench-nonce-0123456789";
const STATE: &str = "bench-state-0123456789";
const SUBJECT: &str = "110169484474386276334";

/// The RSA-2048 moduli of the provider's published keys. The second one signed
/// the token.
const MODULI: [&str; 3] = [
    "ixlspfc6SZV5HEZWJs6coMJxMSY3lRR_lzt2z9-\
     Xfk9pzHgwQHGJVxJ2KD9CYpIAX8ZT0A5E02ezFhMnyYio4QGtcQyvSr3yrdF8EGQVbIJ\
     ET6Ot56exiy5Yw8y-pSiGNKBljLHoYEPCSkAr_JyPD8sDZ0pQGbMbXPyt-\
     l1dwbZuW6IlusgrLJj3-B18jRZjAM6nv-Nmt97pmE_JMysC_5M_HaE2GqiwRFqnTcSC4\
     ijsKKEBh71wnS0c9Zem4SrUrUJdkoMwZhAivGHcL-\
     CU9yfzZocsx6v9HFuRRYtVFWKtr-VAARepWP2MKIauVhHtJJ5FG0d8FpafYD5t6B7ETQ",
    "kwoLXmRtLZEdYvIjOR8H4EFnC9bHjoleCRkmJ2T9rC_ZGQWzIepRHc3xyhVyKT71IzBW\
     OUSPuxuvNSNSqVChyXeEnvPVsSl_lld72yMAIXsndsM1Efp_3XCr_sDiEG7J9rn5WKYW\
     kF-Rd2xl1mtvmzQNmUl_Kz90KUwXv4H4r0xijoVFJzXuJvIntKz2NcGTGgKeeWQ8RfiW\
     n7cgTA4uaCqofGZ7-3dKBagKmGaUx9E1koRbE69sNV_30efWHrYCQ-gaQIika-AAdIYd\
     yXdtFtS1kq2OiSlvLVMeLjSYQZRrzr8ivt6GIuAGb2QRMkecpVE39t_qiUJ7fGSbqzu3\
     fw",
    "lQEXtcWwVsAPk53lMx60W3hwkfZPXOX1-yBW_9FQPXpl4tS-Ii6P445yXvkeU_4rPUf-\
     rGD623NulS672v2SFwLtrbJvUEB8tirWYx2kZ4JpVWT2JqlicPbaYwljh1WXYS9P3HWS\
     CxHRV5kfRzhidCkkL70GUe9jZxhSp5y9Rzsp_h9Ogkjq3cML17s50HgHqSnFPuRNeHQ7\
     NK0aNtIqgjK5M4YgDHOpcu83W9buEgwCXC0ZAKlHLy6Q58qJTNUMZuoJQfElH56DjEkQ\
     a4tx-dqVsSiIAvnmwbg_IgkeX2uEkGSd5ixu4l5jzrzBO2wF-\
     pdjm69ebRP5pFNcGeDAoQ",
];

/// The RS256 signature of [`TOKEN_HEADER`] and [`TOKEN_CLAIMS`].
const TOKEN_SIGNATURE: &str = "RK9Y9KN8QKUVpfIvErYAeKYpG0K5Ptylm4VVXo2_tbhz6w2tuwsXBxhvldV4U3WhGTVP\
    8qiScyWOtQfgjRLgliYmPkH8s2b_lZRAuZZuppRhsL2Bh6hexBqqfeztuf5E0_4UUAsx\
    uLM9Uce8-\
    lAya4v3c4GzFOAyeIylAHWWQ3XNtG7PInpAuG4Tg2ufY_9lQ7wqHONeHqk1cSjEm7xHJ\
    mfV4T2ZN_Jhmc_htK_h474WCFW06P7tqbLMDmL81-\
    ceZpUiR5iy7WaGeJ6LH6Lpvnk5VHdTh6smtakJEpFKLrhpZFEH4Ev1FtTSJASQn_U5-\
    _xv-CK5KZ8XHXfxqUeWEw";

const TOKEN_HEADER: &str = r#"{"alg":"RS256","kid":"bench-key-2","typ":"JWT"}"#;

/// `exp` is 2100-01-01.
const TOKEN_CLAIMS: &str = concat!(
    r#"{"iss":"https://accounts.idp.test","azp":"bench-client","aud":"bench-client","#,
    r#""sub":"110169484474386276334","email":"buyer@example.com","email_verified":true,"#,
    r#""nonce":"bench-nonce-0123456789","name":"Example Buyer","#,
    r#""iat":1766448000,"exp":4102444800}"#,
);

static CONNECTIONS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Oidc,
    Github,
}

fn token_response(provider: Provider) -> String {
    let access_token = "ya29.a0AfH6SMBx".repeat(8);
    match provider {
        Provider::Oidc => {
            let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
            let id_token = format!(
                "{}.{}.{TOKEN_SIGNATURE}",
                b64.encode(TOKEN_HEADER),
                b64.encode(TOKEN_CLAIMS)
            );
            serde_json::json!({
                "access_token": access_token,
                "expires_in": 3599,
                "scope": "openid profile email",
                "token_type": "Bearer",
                "id_token": id_token,
            })
        }
        Provider::Github => serde_json::json!({
            "access_token": access_token,
            "scope": "read:user,user:email",
            "token_type": "bearer",
        }),
    }
    .to_string()
}

fn jwks() -> String {
    let keys: Vec<serde_json::Value> = MODULI
        .iter()
        .enumerate()
        .map(|(i, modulus)| {
            serde_json::json!({
                "kty": "RSA",
                "use": "sig",
                "alg": "RS256",
                "kid": format!("bench-key-{}", i + 1),
                "n": modulus,
                "e": "AQAB",
            })
        })
        .collect();
    serde_json::json!({ "keys": keys }).to_string()
}

fn userinfo() -> String {
    serde_json::json!({
        "sub": SUBJECT,
        "login": "example-buyer",
        "name": "Example Buyer",
        "email": "buyer@example.com",
        "avatar_url": "https://avatars.idp.test/u/583231?v=4",
        "html_url": "https://idp.test/example-buyer",
        "company": null,
        "location": "San Francisco",
        "public_repos": 8,
        "followers": 20,
        "created_at": "2011-01-25T18:44:36Z",
    })
    .to_string()
}

/// Serves `router` on a loopback port of its own and returns its base URL.
async fn serve(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the provider");
    let addr = listener.local_addr().expect("provider address");
    let listener = listener.tap_io(|_| {
        CONNECTIONS.fetch_add(1, Ordering::Relaxed);
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    format!("http://{addr}")
}

fn json(body: String) -> axum::routing::MethodRouter {
    axum::routing::any(move || {
        let body = body.clone();
        async move { ([("content-type", "application/json")], body) }
    })
}

async fn login(config: &OAuth2ProviderConfig, i: u64) {
    let session = Session::new_for_test(
        format!("session-{i:032}"),
        HashMap::from([
            ("oauth2:idp:state".to_owned(), STATE.to_owned()),
            ("oauth2:idp:nonce".to_owned(), NONCE.to_owned()),
            (
                "oauth2:idp:code_verifier".to_owned(),
                "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned(),
            ),
        ]),
    );
    let callback = OAuth2Callback {
        code: format!("4/0AX4XfWh{i:056}"),
        state: STATE.to_owned(),
    };
    let identity = Box::pin(oauth2_finish_login(&session, "idp", config, &callback))
        .await
        .expect("the login finishes");
    assert_eq!(identity.subject, SUBJECT);
    assert_eq!(identity.email.as_deref(), Some("buyer@example.com"));
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    let logins: u64 = arg("--logins").and_then(|v| v.parse().ok()).unwrap_or(500);
    let provider = match arg("--provider").as_deref() {
        None | Some("oidc") => Provider::Oidc,
        Some("github") => Provider::Github,
        Some(other) => panic!("unknown --provider {other}: use oidc or github"),
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");
    rt.block_on(async {
        let tokens =
            serve(axum::Router::new().route("/token", json(token_response(provider)))).await;
        let api = serve(
            axum::Router::new()
                .route("/certs", json(jwks()))
                .route("/userinfo", json(userinfo())),
        )
        .await;
        let config = OAuth2ProviderConfig {
            client_id: "bench-client".to_owned(),
            client_secret: "bench-client-secret".to_owned(),
            authorize_url: "https://accounts.idp.test/authorize".to_owned(),
            token_url: format!("{tokens}/token"),
            userinfo_url: Some(format!("{api}/userinfo")),
            redirect_uri: "http://localhost:3000/auth/idp/callback".to_owned(),
            scope: "openid profile email".to_owned(),
            issuer: Some("https://accounts.idp.test".to_owned()),
            jwks_url: Some(format!("{api}/certs")),
            discovery_url: None,
        };
        for i in 0..WARM_UP + logins {
            login(&config, i).await;
        }
    });

    println!(
        "finished {} logins over {} connections",
        WARM_UP + logins,
        CONNECTIONS.load(Ordering::Relaxed)
    );
}
