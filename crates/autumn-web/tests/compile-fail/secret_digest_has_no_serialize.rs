//! A secret digest has no `Serialize` impl, so it cannot reach JSON.
//! `expose_secret()` is the only way out.

fn main() {
    let digest = autumn_web::auth::PasswordDigest::new("$2b$12$secret");
    let _ = serde_json::to_value(&digest);
}
