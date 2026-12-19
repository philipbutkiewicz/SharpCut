//! Keeps an address taken from a project file away from this computer and
//! link-local services, after redirects and name lookup.

use std::net::IpAddr;

use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;
use url::Url;

pub(super) fn local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => a.is_loopback() || a.is_link_local() || a.octets()[0] == 0,
        IpAddr::V6(a) => a.is_loopback() || a.is_unspecified() || a.is_unicast_link_local(),
    }
}

/// Judged by the address alone, since a proxy would do the lookup.
pub(super) fn local_name(url: &str) -> bool {
    match Url::parse(url).ok().as_ref().and_then(Url::host) {
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(a)) => local(a.into()),
        Some(url::Host::Ipv6(a)) => local(a.into()),
        None => false,
    }
}

#[derive(Debug)]
pub(super) struct Blocked;

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("address not allowed")
    }
}

impl std::error::Error for Blocked {}

#[derive(Debug, Default)]
pub(super) struct Guard {
    guarded: bool,
    inner: DefaultResolver,
}

impl Guard {
    pub(super) fn new(guarded: bool) -> Guard {
        Guard {
            guarded,
            ..Guard::default()
        }
    }
}

impl Resolver for Guard {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let all = self.inner.resolve(uri, config, timeout)?;
        // A proxy of the user's own may well be on this computer.
        let proxy = config.proxy().is_some_and(|p| uri.host() == Some(p.host()));
        if !self.guarded || proxy {
            return Ok(all);
        }
        let mut out = self.empty();
        for &a in all.iter().filter(|a| !local(a.ip())) {
            out.push(a);
        }
        if out.is_empty() {
            return Err(ureq::Error::Other(Box::new(Blocked)));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_computer_and_link_local_are_local_the_lan_is_not() {
        for a in [
            "127.0.0.1",
            "0.0.0.0",
            "169.254.169.254",
            "::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(local(a.parse().unwrap()), "{a}");
        }
        for a in ["192.168.1.2", "10.0.0.1", "8.8.8.8", "fd00::1"] {
            assert!(!local(a.parse().unwrap()), "{a}");
        }
        assert!(local_name("http://localhost./x"));
        assert!(local_name("http://2130706433/x"));
        assert!(!local_name("http://nas.lan/x"));
    }
}
