//! Connections to the SMTP server, kept open between messages.
//!
//! A new connection costs a TCP and a TLS handshake, two `EHLO`s and a login
//! before the first message can go out. [`SmtpConnections::send`] therefore
//! keeps the connection of a delivered message for the next one.
//!
//! lettre has a connection pool of its own (its `pool` feature). It does not
//! fit here: it spawns when it is built and when it is dropped, and a
//! [`Mailer`](super::Mailer) can be built and dropped outside a runtime. It
//! also keeps the connection of a cancelled send, which is still in the middle
//! of a message.

use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use lettre::Message;
use lettre::transport::smtp::authentication::{Credentials, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::transport::smtp::{Error, SMTP_PORT, SUBMISSION_PORT, SUBMISSIONS_PORT};
use tokio::runtime;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::TlsMode;

/// How many unused connections stay open. More can be in use at a time.
const MAX_IDLE: usize = 4;
/// How long an unused connection stays open. Mail servers drop a silent client
/// after minutes, so a connection this young is normally still good.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an idle connection may take to answer that it is still there.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the server may take to answer one command.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Where the mail server is and how to log in to it.
pub(super) struct SmtpServer {
    host: String,
    port: u16,
    tls: Tls,
    credentials: Option<Credentials>,
}

impl SmtpServer {
    /// Without a `port`, the standard one of the TLS mode is used.
    pub(super) fn new(
        host: String,
        port: Option<u16>,
        tls: TlsMode,
        credentials: Option<Credentials>,
    ) -> Result<Self, Error> {
        let (tls, standard_port) = match tls {
            TlsMode::Disabled => (Tls::None, SMTP_PORT),
            TlsMode::StartTls => (
                Tls::Required(TlsParameters::new(host.clone())?),
                SUBMISSION_PORT,
            ),
            TlsMode::Tls => (
                Tls::Wrapper(TlsParameters::new(host.clone())?),
                SUBMISSIONS_PORT,
            ),
        };
        Ok(Self {
            host,
            port: port.unwrap_or(standard_port),
            tls,
            credentials,
        })
    }

    /// Opens a connection that is encrypted (unless TLS is off) and logged in.
    async fn connect(&self) -> Result<AsyncSmtpConnection, Error> {
        let hello = ClientId::default();
        let wrapper = match &self.tls {
            Tls::Wrapper(parameters) => Some(parameters.clone()),
            _ => None,
        };
        let mut connection = AsyncSmtpConnection::connect_tokio1(
            (self.host.as_str(), self.port),
            Some(COMMAND_TIMEOUT),
            &hello,
            wrapper,
            None,
        )
        .await?;
        if let Tls::Required(parameters) = &self.tls {
            connection.starttls(parameters.clone(), &hello).await?;
        }
        if let Some(credentials) = &self.credentials {
            connection.auth(DEFAULT_MECHANISMS, credentials).await?;
        }
        Ok(connection)
    }
}

/// Sends messages to one server over connections it keeps open in between.
pub(super) struct SmtpConnections {
    server: SmtpServer,
    idle: Arc<Mutex<Idle>>,
}

#[derive(Default)]
struct Idle {
    /// Oldest first.
    connections: Vec<IdleConnection>,
    /// Closes the connections that time out. Runs only while there are any.
    sweeper: Option<JoinHandle<()>>,
}

struct IdleConnection {
    connection: AsyncSmtpConnection,
    since: Instant,
    /// A connection works only on the runtime that opened it.
    runtime: runtime::Id,
}

impl SmtpConnections {
    pub(super) fn new(server: SmtpServer) -> Self {
        Self {
            server,
            idle: Arc::default(),
        }
    }

    /// Delivers `message`, over a kept connection when there is a good one.
    pub(super) async fn send(&self, message: &Message) -> Result<(), Error> {
        let envelope = message.envelope();
        let content = message.formatted();

        // A connection goes back only after a delivered message. A failed send
        // has closed its connection, and a cancelled one drops it here.
        if let Some(mut connection) = self.take_idle().await {
            match connection.send(envelope, &content).await {
                Ok(_) => {
                    self.keep(connection);
                    return Ok(());
                }
                // A temporary refusal can be about this connection: servers
                // limit the messages of one session. The message was not
                // accepted, so a new connection can offer it again.
                Err(error) if error.is_transient() => {}
                Err(error) => return Err(error),
            }
        }

        let mut connection = self.server.connect().await?;
        connection.send(envelope, &content).await?;
        self.keep(connection);
        Ok(())
    }

    /// The most recently used idle connection that still answers.
    async fn take_idle(&self) -> Option<AsyncSmtpConnection> {
        loop {
            let mut connection = {
                let mut idle = lock(&self.idle);
                let here = runtime::Handle::current().id();
                idle.connections.retain(|idle| idle.runtime == here);
                idle.connections.pop()?.connection
            };
            let probe = tokio::time::timeout(PROBE_TIMEOUT, connection.test_connected());
            if probe.await == Ok(true) {
                return Some(connection);
            }
        }
    }

    fn keep(&self, connection: AsyncSmtpConnection) {
        let mut idle = lock(&self.idle);
        if idle.connections.len() >= MAX_IDLE {
            return;
        }
        idle.connections.push(IdleConnection {
            connection,
            since: Instant::now(),
            runtime: runtime::Handle::current().id(),
        });
        // A sweeper whose runtime has stopped is finished, not absent.
        if idle.sweeper.as_ref().is_none_or(JoinHandle::is_finished) {
            idle.sweeper = Some(tokio::spawn(sweep(Arc::downgrade(&self.idle))));
        }
    }
}

/// Closes each idle connection when it times out. Ends when none is left.
async fn sweep(idle: Weak<Mutex<Idle>>) {
    let mut wait = Some(IDLE_TIMEOUT);
    while let Some(time) = wait {
        tokio::time::sleep(time).await;
        let Some(idle) = idle.upgrade() else { return };
        let (expired, next) = lock(&idle).take_expired();
        drop(idle);
        wait = next;
        for mut idle in expired {
            // Says `QUIT` first. A server that no longer answers must not hold
            // up the others.
            let _ = tokio::time::timeout(PROBE_TIMEOUT, idle.connection.abort()).await;
        }
    }
}

impl Idle {
    /// Removes the connections that timed out. Also says how long the next one
    /// has left, or `None` after taking the sweeper off duty.
    fn take_expired(&mut self) -> (Vec<IdleConnection>, Option<Duration>) {
        let expired = self
            .connections
            .extract_if(.., |idle| idle.since.elapsed() >= IDLE_TIMEOUT)
            .collect();
        let next = self
            .connections
            .first()
            .map(|oldest| IDLE_TIMEOUT.saturating_sub(oldest.since.elapsed()));
        if next.is_none() {
            self.sweeper = None;
        }
        (expired, next)
    }
}

fn lock(idle: &Mutex<Idle>) -> std::sync::MutexGuard<'_, Idle> {
    idle.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::MutexGuard;

    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;
    use crate::mail::{Mail, MailConfig, Mailer, SmtpConfig, Transport};

    /// What the mail server does apart from taking each message.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Quirk {
        None,
        /// Hangs up after each message, without a word.
        HangsUpAfterMessage,
        /// Takes one message per connection and answers `421` to the next.
        OneMessagePerConnection,
        /// Refuses the recipient `nobody@example.com` for good.
        RefusesNobody,
        /// Never answers the content of a message to `slow@example.com`.
        StallsForSlow,
    }

    #[derive(Clone, Default)]
    struct Seen {
        connections: usize,
        closed: usize,
        logins: usize,
        mail_from: usize,
        /// The recipient of each delivered message.
        delivered: Vec<String>,
    }

    #[derive(Clone)]
    struct Server {
        port: u16,
        seen: Arc<Mutex<Seen>>,
    }

    impl Server {
        async fn start(quirk: Quirk) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let server = Self {
                port: listener.local_addr().unwrap().port(),
                seen: Arc::default(),
            };
            let accepting = server.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    accepting.record().connections += 1;
                    let server = accepting.clone();
                    tokio::spawn(async move {
                        let _ = server.session(stream, quirk).await;
                        server.record().closed += 1;
                    });
                }
            });
            server
        }

        fn seen(&self) -> Seen {
            self.record().clone()
        }

        fn record(&self) -> MutexGuard<'_, Seen> {
            self.seen.lock().unwrap()
        }

        async fn session(&self, stream: TcpStream, quirk: Quirk) -> std::io::Result<()> {
            let mut stream = BufReader::new(stream);
            let mut recipient = String::new();
            let mut delivered = 0;
            stream.write_all(b"220 mx.test ESMTP\r\n").await?;
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await? == 0 {
                    return Ok(());
                }
                let reply = match line.get(..4).unwrap_or_default() {
                    "EHLO" => "250-mx.test\r\n250-STARTTLS\r\n250 AUTH PLAIN\r\n",
                    "STAR" => "220 go ahead\r\n",
                    "AUTH" => {
                        self.record().logins += 1;
                        "235 ok\r\n"
                    }
                    "MAIL" => {
                        self.record().mail_from += 1;
                        if quirk == Quirk::OneMessagePerConnection && delivered == 1 {
                            "421 4.7.0 too many messages in this session\r\n"
                        } else {
                            "250 ok\r\n"
                        }
                    }
                    "RCPT" => {
                        recipient = line
                            .trim()
                            .trim_start_matches("RCPT TO:<")
                            .trim_end_matches('>')
                            .to_owned();
                        if quirk == Quirk::RefusesNobody && recipient == "nobody@example.com" {
                            "550 5.1.1 no such user\r\n"
                        } else {
                            "250 ok\r\n"
                        }
                    }
                    "DATA" => {
                        stream.write_all(b"354 go ahead\r\n").await?;
                        while line != ".\r\n" {
                            line.clear();
                            if stream.read_line(&mut line).await? == 0 {
                                return Ok(());
                            }
                        }
                        if quirk == Quirk::StallsForSlow && recipient == "slow@example.com" {
                            // Ends when the client hangs up.
                            stream.read_line(&mut line).await?;
                            return Ok(());
                        }
                        delivered += 1;
                        self.record().delivered.push(recipient.clone());
                        stream.write_all(b"250 queued\r\n").await?;
                        if quirk == Quirk::HangsUpAfterMessage {
                            return Ok(());
                        }
                        continue;
                    }
                    "QUIT" => {
                        stream.write_all(b"221 bye\r\n").await?;
                        return Ok(());
                    }
                    _ => "250 ok\r\n",
                };
                stream.write_all(reply.as_bytes()).await?;
            }
        }

        fn client(&self, tls: TlsMode) -> SmtpConnections {
            let server = SmtpServer::new("127.0.0.1".to_owned(), Some(self.port), tls, None);
            SmtpConnections::new(server.unwrap())
        }
    }

    fn to(recipient: &str) -> Message {
        Message::builder()
            .from("sender@example.com".parse().unwrap())
            .to(recipient.parse().unwrap())
            .subject("test")
            .body("body".to_owned())
            .unwrap()
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_mailer_logs_in_once_for_several_mails() {
        // The transport's breaker is a process-wide one.
        let _lock = crate::circuit_breaker::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::circuit_breaker::global_registry().clear();

        let server = Server::start(Quirk::None).await;
        let mailer = Mailer::from_config(&MailConfig {
            transport: Transport::Smtp,
            from: Some("sender@example.com".to_owned()),
            smtp: SmtpConfig {
                host: Some("127.0.0.1".to_owned()),
                port: Some(server.port),
                username: Some("app".to_owned()),
                // Any variable that is always set: the server takes every password.
                password_env: Some("PATH".to_owned()),
                tls: TlsMode::Disabled,
            },
            ..MailConfig::default()
        })
        .unwrap();
        for recipient in ["a@example.com", "b@example.com", "c@example.com"] {
            let mail = Mail::builder().to(recipient).subject("test").text("body");
            mailer.send(mail.build().unwrap()).await.unwrap();
        }

        let seen = server.seen();
        assert_eq!(seen.connections, 1);
        assert_eq!(seen.logins, 1);
        assert_eq!(
            seen.delivered,
            ["a@example.com", "b@example.com", "c@example.com"]
        );
    }

    #[tokio::test]
    async fn a_connection_the_server_closed_is_replaced() {
        let server = Server::start(Quirk::HangsUpAfterMessage).await;
        let client = server.client(TlsMode::Disabled);
        client.send(&to("a@example.com")).await.unwrap();
        client.send(&to("b@example.com")).await.unwrap();

        let seen = server.seen();
        assert_eq!(seen.connections, 2);
        assert_eq!(seen.delivered, ["a@example.com", "b@example.com"]);
    }

    #[tokio::test]
    async fn a_session_limit_moves_the_message_to_a_new_connection() {
        let server = Server::start(Quirk::OneMessagePerConnection).await;
        let client = server.client(TlsMode::Disabled);
        client.send(&to("a@example.com")).await.unwrap();
        client.send(&to("b@example.com")).await.unwrap();

        let seen = server.seen();
        assert_eq!(seen.connections, 2);
        assert_eq!(seen.delivered, ["a@example.com", "b@example.com"]);
    }

    #[tokio::test]
    async fn a_permanent_refusal_is_not_tried_again() {
        let server = Server::start(Quirk::RefusesNobody).await;
        let client = server.client(TlsMode::Disabled);
        client.send(&to("a@example.com")).await.unwrap();
        let error = client.send(&to("nobody@example.com")).await.unwrap_err();
        assert!(error.is_permanent(), "{error}");
        assert_eq!(server.seen().mail_from, 2);

        // The refused message closed its connection.
        client.send(&to("b@example.com")).await.unwrap();
        let seen = server.seen();
        assert_eq!(seen.connections, 2);
        assert_eq!(seen.delivered, ["a@example.com", "b@example.com"]);
    }

    #[tokio::test]
    async fn the_connection_of_a_cancelled_send_is_not_used_again() {
        let server = Server::start(Quirk::StallsForSlow).await;
        let client = server.client(TlsMode::Disabled);
        client.send(&to("a@example.com")).await.unwrap();
        let slow = to("slow@example.com");
        tokio::time::timeout(Duration::from_millis(200), client.send(&slow))
            .await
            .expect_err("the server never answers");
        client.send(&to("b@example.com")).await.unwrap();

        let seen = server.seen();
        assert_eq!(seen.connections, 2);
        assert_eq!(seen.delivered, ["a@example.com", "b@example.com"]);
    }

    #[tokio::test]
    async fn idle_connections_are_capped_and_time_out() {
        let server = Server::start(Quirk::None).await;
        let client = server.client(TlsMode::Disabled);
        for _ in 0..MAX_IDLE + 2 {
            let connection = client.server.connect().await.unwrap();
            client.keep(connection);
        }
        assert_eq!(lock(&client.idle).connections.len(), MAX_IDLE);
        assert!(lock(&client.idle).sweeper.is_some());

        tokio::time::pause();
        tokio::time::sleep(IDLE_TIMEOUT * 2).await;
        tokio::time::resume();
        assert!(lock(&client.idle).connections.is_empty());
        assert!(lock(&client.idle).sweeper.is_none());
        while server.seen().closed < MAX_IDLE + 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[test]
    fn a_connection_of_a_stopped_runtime_is_not_used() {
        let runtime = || {
            runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        };
        let serving = runtime();
        let server = serving.block_on(Server::start(Quirk::None));
        let stop = Arc::new(tokio::sync::Notify::new());
        let stopped = Arc::clone(&stop);
        let thread = std::thread::spawn(move || serving.block_on(stopped.notified()));

        // Built and dropped outside a runtime, like a mailer can be.
        let client = server.client(TlsMode::Disabled);
        for recipient in ["a@example.com", "b@example.com"] {
            runtime().block_on(client.send(&to(recipient))).unwrap();
        }
        drop(client);

        assert_eq!(server.seen().connections, 2);
        assert_eq!(server.seen().delivered, ["a@example.com", "b@example.com"]);
        stop.notify_one();
        thread.join().unwrap();
    }

    #[tokio::test]
    async fn nothing_is_sent_when_tls_fails() {
        crate::tls_provider::install_process_default();
        // The server answers in plain text where a TLS handshake is due.
        let server = Server::start(Quirk::None).await;
        for tls in [TlsMode::StartTls, TlsMode::Tls] {
            let client = server.client(tls);
            client.send(&to("a@example.com")).await.unwrap_err();
        }
        let seen = server.seen();
        assert_eq!(seen.logins, 0);
        assert_eq!(seen.mail_from, 0);
    }

    #[test]
    fn the_port_defaults_to_the_one_of_the_tls_mode() {
        crate::tls_provider::install_process_default();
        let port = |tls, port| {
            SmtpServer::new("mx.test".to_owned(), port, tls, None)
                .unwrap()
                .port
        };
        assert_eq!(port(TlsMode::Disabled, None), 25);
        assert_eq!(port(TlsMode::StartTls, None), 587);
        assert_eq!(port(TlsMode::Tls, None), 465);
        assert_eq!(port(TlsMode::Tls, Some(2465)), 2465);
    }
}
