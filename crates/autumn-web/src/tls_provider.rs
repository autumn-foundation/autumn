//! The rustls crypto provider for every framework TLS config.
//!
//! The provider is `aws-lc-rs` with post-quantum key exchange first. A peer
//! that records a session today cannot decrypt it with a future quantum
//! computer, because the session key also comes from ML-KEM.
//!
//! The groups, in order of preference:
//!
//! 1. `X25519MLKEM768`: the hybrid that browsers and current TLS stacks send.
//! 2. `MLKEM1024`: pure ML-KEM at NSA CNSA 2.0 strength, for peers that ask
//!    for it.
//! 3. `SECP256R1MLKEM768`: the hybrid on the NIST P-256 curve.
//! 4. `X25519`, `SECP256R1`, `SECP384R1`: classical, for peers that have no
//!    post-quantum group yet (many Postgres, Redis and SMTP servers).
//!
//! A client sends a key share for the first group and for its X25519 half, so
//! a classical server needs no extra round trip. TLS 1.3 signs the transcript,
//! so an attacker in the path cannot force a classical group on two peers that
//! both have a post-quantum one.
//!
//! Framework code gets its provider from [`provider`](crate::tls_provider::provider). It never calls
//! `rustls::crypto::ring::default_provider()`. A test in this module scans the
//! sources for that call.

use std::sync::{Arc, LazyLock};

use rustls::crypto::aws_lc_rs::kx_group;
use rustls::crypto::{CryptoProvider, SupportedKxGroup};

/// The key-exchange groups of [`provider`], post-quantum first.
pub static KX_GROUPS: &[&dyn SupportedKxGroup] = &[
    kx_group::X25519MLKEM768,
    kx_group::MLKEM1024,
    kx_group::SECP256R1MLKEM768,
    kx_group::X25519,
    kx_group::SECP256R1,
    kx_group::SECP384R1,
];

/// The post-quantum groups of [`KX_GROUPS`], with no classical fallback.
pub static POST_QUANTUM_KX_GROUPS: &[&dyn SupportedKxGroup] = &[
    kx_group::X25519MLKEM768,
    kx_group::MLKEM1024,
    kx_group::SECP256R1MLKEM768,
];

static POST_QUANTUM_ONLY: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
    Arc::new(CryptoProvider {
        kx_groups: POST_QUANTUM_KX_GROUPS.to_vec(),
        ..rustls::crypto::aws_lc_rs::default_provider()
    })
});

/// [`provider`] with [`POST_QUANTUM_KX_GROUPS`] only. A peer that offers no
/// ML-KEM group cannot complete a handshake. For NSA CNSA 2.0 deployments.
#[must_use]
pub fn post_quantum_only() -> Arc<CryptoProvider> {
    Arc::clone(&POST_QUANTUM_ONLY)
}

static PROVIDER: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
    Arc::new(CryptoProvider {
        kx_groups: KX_GROUPS.to_vec(),
        ..rustls::crypto::aws_lc_rs::default_provider()
    })
});

/// The crypto provider for framework TLS: `aws-lc-rs` with [`KX_GROUPS`].
///
/// The value is built once. Each call returns the same `Arc`.
#[must_use]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::clone(&PROVIDER)
}

/// Install [`provider`] as the process-wide default if no provider is
/// installed.
///
/// Some dependencies (`redis`, `instant-acme`, `lettre`) build their rustls
/// config from the process default. Call this before you build one of their
/// clients. A provider that the application installed stays: the app owns
/// that choice.
pub fn install_process_default() {
    if CryptoProvider::get_default().is_none() {
        // An error means another thread installed one first. That is enough.
        let _ = CryptoProvider::clone(&PROVIDER).install_default();
    }
}

/// The names of the key-exchange groups of `provider`, in order.
#[cfg(test)]
pub(crate) fn group_names(provider: &CryptoProvider) -> Vec<rustls::NamedGroup> {
    provider
        .kx_groups
        .iter()
        .map(|group| group.name())
        .collect()
}

/// Handshake helpers for tests of framework TLS configs.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Arc;

    use rustls::NamedGroup;
    use rustls::crypto::CryptoProvider;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};

    /// Accepts any server certificate. These tests check key exchange, not
    /// the chain. The handshake signature is still verified.
    #[derive(Debug)]
    pub struct AcceptAnyCert(Arc<CryptoProvider>);

    impl rustls::client::danger::ServerCertVerifier for AcceptAnyCert {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(
                message,
                cert,
                dss,
                &self.0.signature_verification_algorithms,
            )
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                dss,
                &self.0.signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    /// The `localhost` certificate and key from the test fixtures.
    pub fn localhost_cert() -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        use rustls::pki_types::pem::PemObject as _;
        let cert = CertificateDer::from_pem_slice(include_bytes!(
            "../tests/fixtures/tls/localhost.cert.pem"
        ))
        .expect("fixture cert parses");
        let key = PrivateKeyDer::from_pem_slice(include_bytes!(
            "../tests/fixtures/tls/localhost.key.pem"
        ))
        .expect("fixture key parses");
        (cert, key)
    }

    /// A TLS 1.3 client config on `provider` that accepts any server
    /// certificate and offers `alpn`.
    pub fn test_client(provider: Arc<CryptoProvider>, alpn: &[&[u8]]) -> rustls::ClientConfig {
        let verifier = Arc::new(AcceptAnyCert(Arc::clone(&provider)));
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("aws-lc-rs supports TLS 1.3")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
        config
    }

    /// Run one in-memory handshake. Return the group that the client
    /// negotiated.
    pub fn handshake_group(
        client_config: rustls::ClientConfig,
        server_config: Arc<rustls::ServerConfig>,
    ) -> Result<NamedGroup, rustls::Error> {
        let mut client = rustls::ClientConnection::new(
            Arc::new(client_config),
            ServerName::try_from("localhost").expect("valid name"),
        )?;
        let mut server = rustls::ServerConnection::new(server_config)?;
        for _ in 0..16 {
            let mut buf = Vec::new();
            client.write_tls(&mut buf).expect("write client");
            server.read_tls(&mut buf.as_slice()).expect("read server");
            server.process_new_packets()?;
            let mut buf = Vec::new();
            server.write_tls(&mut buf).expect("write server");
            client.read_tls(&mut buf.as_slice()).expect("read client");
            client.process_new_packets()?;
            if !client.is_handshaking() && !server.is_handshaking() {
                return Ok(client
                    .negotiated_key_exchange_group()
                    .expect("a finished handshake has a group")
                    .name());
            }
        }
        panic!("the in-memory handshake did not finish");
    }

    /// Run one in-memory TLS 1.3 handshake between two providers.
    pub fn negotiated_group(
        client_provider: Arc<CryptoProvider>,
        server_provider: Arc<CryptoProvider>,
    ) -> Result<NamedGroup, rustls::Error> {
        let (cert, key) = localhost_cert();
        let server_config = rustls::ServerConfig::builder_with_provider(server_provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)?;
        handshake_group(test_client(client_provider, &[]), Arc::new(server_config))
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::negotiated_group;
    use super::*;
    use rustls::NamedGroup;
    use rusty_fork::rusty_fork_test;

    #[test]
    fn hybrid_ml_kem_is_the_first_group() {
        let names = group_names(&provider());
        assert_eq!(names.first(), Some(&NamedGroup::X25519MLKEM768));
        assert!(names.contains(&NamedGroup::MLKEM1024), "{names:?}");
        assert!(
            names.iter().all(|name| {
                rustls::crypto::aws_lc_rs::ALL_KX_GROUPS
                    .iter()
                    .any(|group| group.name() == *name)
            }),
            "each group comes from aws-lc-rs: {names:?}"
        );
    }

    #[test]
    fn classical_groups_stay_as_fallback() {
        let names = group_names(&provider());
        let first_classical = names
            .iter()
            .position(|name| *name == NamedGroup::X25519)
            .expect("X25519 stays for classical peers");
        assert!(
            names[..first_classical]
                .iter()
                .all(|name| is_post_quantum(*name)),
            "post-quantum groups come before classical ones: {names:?}"
        );
    }

    rusty_fork_test! {
        #[test]
        fn install_process_default_installs_the_post_quantum_provider() {
            assert!(CryptoProvider::get_default().is_none(), "fresh process");
            install_process_default();
            let installed = CryptoProvider::get_default().expect("installed");
            assert_eq!(group_names(installed), group_names(&provider()));
        }

        #[test]
        fn install_process_default_keeps_the_application_provider() {
            let mut own = rustls::crypto::aws_lc_rs::default_provider();
            own.kx_groups = vec![kx_group::X25519];
            own.install_default().expect("fresh process");
            install_process_default();
            let installed = CryptoProvider::get_default().expect("installed");
            assert_eq!(group_names(installed), vec![NamedGroup::X25519]);
        }
    }

    #[test]
    fn post_quantum_only_refuses_a_classical_client() {
        let result = negotiated_group(classical_only(), post_quantum_only());
        assert!(result.is_err(), "{result:?}");
    }

    #[test]
    fn post_quantum_only_accepts_hybrid_and_cnsa_clients() {
        let hybrid = negotiated_group(provider(), post_quantum_only()).expect("handshake");
        assert_eq!(hybrid, NamedGroup::X25519MLKEM768);
        let cnsa = negotiated_group(ml_kem_1024_only(), post_quantum_only()).expect("handshake");
        assert_eq!(cnsa, NamedGroup::MLKEM1024);
    }

    #[test]
    fn post_quantum_only_has_no_classical_group() {
        let names = group_names(&post_quantum_only());
        assert!(names.iter().all(|name| is_post_quantum(*name)), "{names:?}");
        assert_eq!(names[..], group_names(&provider())[..names.len()]);
    }

    #[test]
    fn provider_is_built_once() {
        assert!(Arc::ptr_eq(&provider(), &provider()));
    }

    fn is_post_quantum(name: NamedGroup) -> bool {
        matches!(
            name,
            NamedGroup::X25519MLKEM768
                | NamedGroup::secp256r1MLKEM768
                | NamedGroup::MLKEM768
                | NamedGroup::MLKEM1024
        )
    }

    fn classical_only() -> Arc<CryptoProvider> {
        Arc::new(CryptoProvider {
            kx_groups: vec![kx_group::X25519, kx_group::SECP256R1],
            ..rustls::crypto::aws_lc_rs::default_provider()
        })
    }

    fn ml_kem_1024_only() -> Arc<CryptoProvider> {
        Arc::new(CryptoProvider {
            kx_groups: vec![kx_group::MLKEM1024],
            ..rustls::crypto::aws_lc_rs::default_provider()
        })
    }

    #[test]
    fn two_framework_peers_agree_on_hybrid_ml_kem() {
        let group = negotiated_group(provider(), provider()).expect("handshake");
        assert_eq!(group, NamedGroup::X25519MLKEM768);
    }

    #[test]
    fn a_classical_client_still_connects() {
        let group = negotiated_group(classical_only(), provider()).expect("handshake");
        assert_eq!(group, NamedGroup::X25519);
    }

    #[test]
    fn a_classical_server_still_accepts_the_framework_client() {
        let group = negotiated_group(provider(), classical_only()).expect("handshake");
        assert_eq!(group, NamedGroup::X25519);
    }

    #[test]
    fn a_cnsa_client_gets_ml_kem_1024() {
        let group = negotiated_group(ml_kem_1024_only(), provider()).expect("handshake");
        assert_eq!(group, NamedGroup::MLKEM1024);
    }

    #[test]
    fn a_cnsa_server_gets_ml_kem_1024_from_the_framework_client() {
        let group = negotiated_group(provider(), ml_kem_1024_only()).expect("handshake");
        assert_eq!(group, NamedGroup::MLKEM1024);
    }

    /// No framework source builds a `ring` provider. A config built from
    /// `ring` has no post-quantum group.
    #[test]
    fn framework_sources_get_their_provider_from_this_module() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        visit(&src, &mut offenders);
        assert!(
            offenders.is_empty(),
            "a ring provider has no post-quantum group; use \
             `crate::tls_provider::provider()`: {offenders:#?}"
        );
    }

    fn visit(dir: &std::path::Path, offenders: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("read src dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(&path, offenders);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("read source");
            for (index, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or_default();
                if code.contains(concat!("crypto::", "ring::")) {
                    offenders.push(format!("{}:{}", path.display(), index + 1));
                }
            }
        }
    }
}
