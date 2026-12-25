//! Redis-backed session storage.
//!
//! Provides the [`RedisStore`] implementation for the [`SessionStore`] trait,
//! using the `redis` crate to persist session data in a Redis database.

// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::collections::HashMap;

use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use redis::{AsyncCommands, ExistenceCheck, SetExpiry, SetOptions};

use crate::session::{
    SessionBackendConfigError, SessionConfig, SessionId, SessionStore, SessionStoreError,
};

#[derive(Clone, Debug)]
pub struct RedisStore {
    connection: ConnectionManager,
    key_prefix: String,
    ttl_secs: u64,
}

impl RedisStore {
    pub(crate) fn from_config(config: &SessionConfig) -> Result<Self, SessionBackendConfigError> {
        let url = config
            .redis
            .url
            .clone()
            .filter(|url| !url.trim().is_empty())
            .ok_or(SessionBackendConfigError::MissingRedisUrl)?;
        let client = crate::redis_tls::open_client(&url)
            .map_err(|error| SessionBackendConfigError::InvalidRedisUrl(error.to_string()))?;
        let connection =
            ConnectionManager::new_lazy_with_config(client, ConnectionManagerConfig::new())
                .map_err(|error| SessionBackendConfigError::InvalidRedisUrl(error.to_string()))?;

        Ok(Self {
            connection,
            key_prefix: config.redis.key_prefix.clone(),
            ttl_secs: config.max_age_secs,
        })
    }

    fn key_for(&self, id: &str) -> String {
        format!("{}:{id}", self.key_prefix)
    }

    /// Write a session with the configured TTL. Returns `false` when the
    /// condition in `options` stopped the write.
    async fn write(
        &self,
        id: &SessionId,
        data: &HashMap<String, String>,
        options: SetOptions,
    ) -> Result<bool, SessionStoreError> {
        inject_fault("save session").await?;
        let payload = serde_json::to_string(data).map_err(|error| {
            SessionStoreError::backend(
                "serialize session payload",
                format!("{}: {error}", self.redacted_key()),
            )
        })?;
        let mut connection = self.connection.clone();
        // `OK` when Redis wrote the value, nil when the condition failed.
        let reply: Option<String> = connection
            .set_options(
                self.key_for(id.as_str()),
                payload,
                options.with_expiration(SetExpiry::EX(self.ttl_secs)),
            )
            .await
            .map_err(|error| {
                SessionStoreError::backend(
                    "save session",
                    format!("{}: {error}", self.redacted_key()),
                )
            })?;
        Ok(reply.is_some())
    }

    /// The key as error text shows it. The id is a bearer secret, so only
    /// the prefix is named.
    fn redacted_key(&self) -> String {
        format!("{}:<redacted>", self.key_prefix)
    }
}

/// Staging fault injection (#3071). Inert outside a fault scope.
async fn inject_fault(operation: &'static str) -> Result<(), SessionStoreError> {
    crate::fault_injection::inject(crate::fault_injection::FaultTarget::Redis)
        .await
        .map_err(|fault| SessionStoreError::backend(operation, fault))
}

impl SessionStore for RedisStore {
    async fn load(
        &self,
        id: &SessionId,
    ) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
        inject_fault("load session").await?;
        let mut connection = self.connection.clone();
        let key = self.key_for(id.as_str());
        match connection.get::<_, Option<String>>(&key).await {
            Ok(Some(payload)) => match serde_json::from_str::<HashMap<String, String>>(&payload) {
                Ok(session) => Ok(Some(session)),
                Err(error) => Err(SessionStoreError::backend(
                    "deserialize session payload",
                    format!("{}: {error}", self.redacted_key()),
                )),
            },
            Ok(None) => Ok(None),
            Err(error) => Err(SessionStoreError::backend(
                "load session",
                format!("{}: {error}", self.redacted_key()),
            )),
        }
    }

    async fn save(
        &self,
        id: &SessionId,
        data: HashMap<String, String>,
    ) -> Result<(), SessionStoreError> {
        self.write(id, &data, SetOptions::default()).await?;
        Ok(())
    }

    /// `SET … XX EX`: Redis checks and writes in one step.
    async fn update(
        &self,
        id: &SessionId,
        data: HashMap<String, String>,
    ) -> Result<bool, SessionStoreError> {
        let only_existing = SetOptions::default().conditional_set(ExistenceCheck::XX);
        self.write(id, &data, only_existing).await
    }

    async fn destroy(&self, id: &SessionId) -> Result<(), SessionStoreError> {
        inject_fault("destroy session").await?;
        let mut connection = self.connection.clone();
        let key = self.key_for(id.as_str());
        connection.del::<_, ()>(&key).await.map_err(|error| {
            SessionStoreError::backend(
                "destroy session",
                format!("{}: {error}", self.redacted_key()),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
    use tokio::net::TcpListener;

    use super::*;

    use crate::session::SessionRedisConfig;

    /// A `redis` fault fails each store operation before it reaches Redis.
    #[tokio::test]
    async fn an_injected_redis_fault_fails_the_operation() {
        use crate::fault_injection::{FaultKind, FaultRule, FaultTarget, with_faults};

        let config = SessionConfig {
            redis: SessionRedisConfig {
                url: Some("redis://127.0.0.1:1".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        };
        let store = RedisStore::from_config(&config).expect("a lazy store builds");
        let rules = [FaultRule::new(FaultTarget::Redis, FaultKind::Error, 1.0)];
        let error = with_faults(&rules, store.load(&"id".into()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("fault injection"), "{error}");
        let error = with_faults(&rules, store.destroy(&"id".into()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("fault injection"), "{error}");
    }

    /// One RESP command: `*<n>`, then `$<len>` and a value for each part.
    /// `None` at the end of the stream.
    async fn read_command<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>) -> Option<Vec<String>> {
        let header = lines.next_line().await.ok()??;
        let parts = header.strip_prefix('*')?.parse::<usize>().ok()?;
        let mut command = Vec::with_capacity(parts);
        for _ in 0..parts {
            lines.next_line().await.ok()??;
            command.push(lines.next_line().await.ok()??);
        }
        Some(command)
    }

    /// A Redis stand-in on a real socket, for one client. It keeps `SET`
    /// values, obeys `XX`, and refuses a key that ends in `:refused`. The real
    /// server is in `security::session_logout_race` (Docker).
    async fn redis_stand_in() -> (RedisStore, Arc<Mutex<Vec<Vec<String>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let sets = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&sets);
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            let mut data: HashMap<String, String> = HashMap::new();
            while let Some(command) = read_command(&mut lines).await {
                let reply = match command[0].as_str() {
                    "SET" if command[1].ends_with(":refused") => "-ERR refused\r\n".to_owned(),
                    "SET" => {
                        seen.lock().unwrap().push(command.clone());
                        let only_existing = command.iter().any(|part| part == "XX");
                        if only_existing && !data.contains_key(&command[1]) {
                            "$-1\r\n".to_owned()
                        } else {
                            data.insert(command[1].clone(), command[2].clone());
                            "+OK\r\n".to_owned()
                        }
                    }
                    "DEL" => format!(":{}\r\n", u8::from(data.remove(&command[1]).is_some())),
                    _ => "+OK\r\n".to_owned(),
                };
                write.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let config = SessionConfig {
            max_age_secs: 60,
            redis: SessionRedisConfig {
                url: Some(format!("redis://127.0.0.1:{port}")),
                key_prefix: "test".to_owned(),
            },
            ..Default::default()
        };
        (RedisStore::from_config(&config).unwrap(), sets)
    }

    /// `update` is one `SET … XX EX`, so a destroyed session stays destroyed.
    #[tokio::test]
    async fn update_writes_only_a_session_that_redis_still_holds() {
        let (store, sets) = redis_stand_in().await;
        let id = SessionId::from("sess");

        assert_eq!(store.update(&id, HashMap::new()).await, Ok(false));
        assert_eq!(store.save(&id, HashMap::new()).await, Ok(()));
        assert_eq!(store.update(&id, HashMap::new()).await, Ok(true));
        assert_eq!(store.destroy(&id).await, Ok(()));
        assert_eq!(store.update(&id, HashMap::new()).await, Ok(false));

        let update = ["SET", "test:sess", "{}", "XX", "EX", "60"];
        let save = ["SET", "test:sess", "{}", "EX", "60"];
        let sent = sets.lock().unwrap().clone();
        assert_eq!(sent, [&update[..], &save, &update, &update]);
    }

    #[tokio::test]
    async fn a_refused_write_is_an_error_without_the_session_id() {
        let (store, _) = redis_stand_in().await;
        let id = SessionId::from("secret:refused");
        for error in [
            store.save(&id, HashMap::new()).await.unwrap_err(),
            store.update(&id, HashMap::new()).await.unwrap_err(),
        ] {
            let error = error.to_string();
            assert!(error.contains("save session failed"), "{error}");
            assert!(!error.contains("secret"), "{error}");
        }
    }

    #[tokio::test]
    async fn redis_store_from_config_missing_url() {
        let config = SessionConfig {
            redis: SessionRedisConfig {
                url: None,
                ..Default::default()
            },
            ..Default::default()
        };
        let result = RedisStore::from_config(&config);
        assert!(matches!(
            result,
            Err(SessionBackendConfigError::MissingRedisUrl)
        ));
    }

    #[tokio::test]
    async fn redis_store_from_config_empty_url() {
        let config = SessionConfig {
            redis: SessionRedisConfig {
                url: Some("   ".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let result = RedisStore::from_config(&config);
        assert!(matches!(
            result,
            Err(SessionBackendConfigError::MissingRedisUrl)
        ));
    }

    #[tokio::test]
    async fn redis_store_from_config_invalid_url() {
        let config = SessionConfig {
            redis: SessionRedisConfig {
                url: Some("not a redis url".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let result = RedisStore::from_config(&config);
        assert!(matches!(
            result,
            Err(SessionBackendConfigError::InvalidRedisUrl(_))
        ));
    }

    #[tokio::test]
    async fn redis_store_key_for() {
        let store = RedisStore {
            connection: ConnectionManager::new_lazy_with_config(
                crate::redis_tls::open_client("redis://127.0.0.1/").unwrap(),
                ConnectionManagerConfig::new(),
            )
            .unwrap(),
            key_prefix: "autumn:session".to_string(),
            ttl_secs: 3600,
        };
        assert_eq!(store.key_for("12345"), "autumn:session:12345");
    }
}
