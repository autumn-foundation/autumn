//! Sends mail through `mail.transport = "smtp"`, so the cost of one delivered
//! message can be profiled.
//!
//! The mailer is built from a [`MailConfig`] the way an app builds it, with a
//! username and a password, and each message goes through [`Mailer::send`].
//! Each iteration is one password-reset mail to one user, with an HTML and a
//! text part.
//!
//! The mail server is a task on the same current-thread runtime, on loopback.
//! It answers the ESMTP commands with fixed lines and drops the message. Its
//! cost is in the profile.
//!
//! No TLS: the transport trusts only the public web roots, so a local server
//! cannot offer a certificate it accepts. A real relay is on STARTTLS or TLS,
//! so each connection opened there also makes a TLS handshake, which this bench
//! does not measure.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench mail_smtp --features mail
//! BIN=$(find target/release/deps -maxdepth 1 -name "mail_smtp-*" -type f ! -name "*.d")
//!
//! # Instruction profile, marginal per message (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --messages 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --messages 500
//!
//! # Syscalls per message.
//! strace -f -c "$BIN" --messages 500
//! ```
//!
//! `--messages N` sends N messages after a fixed 20-message warm-up. The last
//! line says how many connections and how many messages the server accepted.

use std::sync::atomic::{AtomicU64, Ordering};

use autumn_web::mail::{Mail, MailConfig, Mailer, SmtpConfig, TlsMode, Transport};
use maud::html;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

const WARM_UP: u64 = 20;

static CONNECTIONS: AtomicU64 = AtomicU64::new(0);
static MESSAGES: AtomicU64 = AtomicU64::new(0);

/// One SMTP session: the part of ESMTP that a client sending mail uses.
async fn session(stream: tokio::net::TcpStream) -> std::io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let mut line = Vec::new();
    write.write_all(b"220 mx.bench.test ESMTP\r\n").await?;
    loop {
        line.clear();
        if read.read_until(b'\n', &mut line).await? == 0 {
            return Ok(());
        }
        let verb = line.get(..4).unwrap_or_default().to_ascii_uppercase();
        let reply: &[u8] = match verb.as_slice() {
            b"EHLO" => {
                b"250-mx.bench.test\r\n250-PIPELINING\r\n250-SIZE 10485760\r\n\
                  250-AUTH PLAIN LOGIN\r\n250-ENHANCEDSTATUSCODES\r\n\
                  250-8BITMIME\r\n250 SMTPUTF8\r\n"
            }
            b"AUTH" => b"235 2.7.0 Authentication successful\r\n",
            b"DATA" => {
                write
                    .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                    .await?;
                while line != b".\r\n" {
                    line.clear();
                    if read.read_until(b'\n', &mut line).await? == 0 {
                        return Ok(());
                    }
                }
                MESSAGES.fetch_add(1, Ordering::Relaxed);
                b"250 2.0.0 Ok: queued as 4bXyZ12345\r\n"
            }
            b"QUIT" => {
                write.write_all(b"221 2.0.0 Bye\r\n").await?;
                return Ok(());
            }
            _ => b"250 2.1.0 Ok\r\n",
        };
        write.write_all(reply).await?;
    }
}

async fn serve() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the mail server");
    let port = listener.local_addr().expect("server address").port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            CONNECTIONS.fetch_add(1, Ordering::Relaxed);
            tokio::spawn(session(stream));
        }
    });
    port
}

fn password_reset(i: u64) -> Mail {
    let link = format!("https://app.example.com/password/reset?token={i:064x}");
    Mail::builder()
        .to(format!("Buyer {i} <buyer{i}@example.com>"))
        .subject("Reset your password")
        .html(html! {
            div style="font-family: sans-serif; max-width: 560px" {
                h1 { "Reset your password" }
                p { "Hi Buyer " (i) "," }
                p {
                    "Someone asked to reset the password of your account. If it was you, "
                    "use the link below. It works for the next 30 minutes."
                }
                p { a href=(link) { "Choose a new password" } }
                p { "If it was not you, ignore this mail. Your password stays the same." }
                p { "The Example team" }
            }
        })
        .text(format!(
            "Hi Buyer {i},\n\nSomeone asked to reset the password of your account. \
             If it was you, use the link below. It works for the next 30 minutes.\n\n\
             {link}\n\nIf it was not you, ignore this mail. Your password stays the \
             same.\n\nThe Example team\n"
        ))
        .build()
        .expect("a valid mail")
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn mailer(port: u16) -> Mailer {
    let config = MailConfig {
        transport: Transport::Smtp,
        from: Some("Example <no-reply@example.com>".to_owned()),
        smtp: SmtpConfig {
            host: Some("127.0.0.1".to_owned()),
            port: Some(port),
            username: Some("bench".to_owned()),
            // Any variable that is always set: the server takes every password.
            password_env: Some("PATH".to_owned()),
            tls: TlsMode::Disabled,
        },
        ..MailConfig::default()
    };
    Mailer::from_config(&config).expect("a valid mail config")
}

fn main() {
    let messages: u64 = arg("--messages")
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");
    rt.block_on(async {
        let mailer = mailer(serve().await);
        let total = WARM_UP + messages;
        for i in 0..total {
            mailer
                .send(password_reset(i))
                .await
                .expect("the mail is accepted");
        }
        assert_eq!(MESSAGES.load(Ordering::Relaxed), total);
    });

    println!(
        "sent {} messages over {} connections",
        MESSAGES.load(Ordering::Relaxed),
        CONNECTIONS.load(Ordering::Relaxed)
    );
}
