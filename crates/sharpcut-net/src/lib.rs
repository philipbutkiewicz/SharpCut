//! The one HTTP client setup: ring, the system's certificate verification, a generic
//! User-Agent, a redirect limit and finite timeouts. Nothing identifying is ever sent.

use std::sync::Arc;
use std::time::Duration;

use ureq::Agent;
use ureq::config::ConfigBuilder;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::typestate::AgentScope;

pub const CONNECT: Duration = Duration::from_secs(10);
pub const ANSWER: Duration = Duration::from_secs(20);
pub const REDIRECTS: u32 = 5;

pub fn user_agent() -> String {
    format!("SharpCut/{}", env!("CARGO_PKG_VERSION"))
}

pub fn tls() -> TlsConfig {
    // Deprecated for lacking post-quantum exchange; the other provider needs NASM and CMake on Windows.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(Arc::new(provider))
        .build()
}

/// The shared settings, for callers that adjust some (status handling, scheme limits).
pub fn config() -> ConfigBuilder<AgentScope> {
    Agent::config_builder()
        .tls_config(tls())
        .user_agent(user_agent())
        .max_redirects(REDIRECTS)
        .timeout_resolve(Some(CONNECT))
        .timeout_connect(Some(CONNECT))
        .timeout_recv_response(Some(ANSWER))
}

pub fn agent() -> Agent {
    Agent::new_with_config(config().https_only(false).build())
}
