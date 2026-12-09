//! Public-address guard: a fetch only reaches public IP addresses.
//!
//! Why: `fetch` takes URLs from a model, so without a guard a page (or a
//! redirect) could aim it at loopback, the LAN or a cloud metadata endpoint.
//! What: resolves the host itself, refuses the host when ANY resolved address
//! is not public (upstream checked only the first), unwraps IPv4-mapped and
//! NAT64 (`64:ff9b::/96`) addresses first, and returns the checked addresses
//! so the caller pins the connection to them (no second DNS lookup). The
//! caller runs it on every redirect hop.
//! Test: `refuses_private_address`, `refuses_loopback_address`,
//! `refuses_redirect_to_loopback` (in `fetch.rs`), and
//! `classifies_addresses_like_upstream`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use url::{Host, Url};

use crate::error::FetchError;

/// Checks hosts before a request.
#[derive(Debug, Clone, Default)]
pub(crate) struct Guard {
    /// Addresses let through although not public; only tests set it, to
    /// reach a loopback test server.
    allow: Vec<IpAddr>,
}

/// Where a checked request may connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checked {
    /// The DNS name to pin, or `None` for an IP-literal host.
    pub name: Option<String>,
    /// Every address the name resolved to, all checked.
    pub addresses: Vec<SocketAddr>,
}

impl Guard {
    /// A guard that also lets `allow` through (test servers on loopback).
    #[cfg(test)]
    pub(crate) fn allowing(allow: Vec<IpAddr>) -> Self {
        Guard { allow }
    }

    /// Why: one check per hop, used for the first URL and every redirect.
    /// What: http(s) with a host and port only; resolves names with the
    /// system resolver; refuses when any address is not public.
    /// Test: `refuses_private_address`, `refuses_loopback_address`.
    pub(crate) async fn check(&self, url: &Url) -> Result<Checked, FetchError> {
        let not_http = || FetchError::NotHttp(url.to_string());
        if !matches!(url.scheme(), "http" | "https") {
            return Err(not_http());
        }
        let port = url.port_or_known_default().ok_or_else(not_http)?;
        let host = url.host().ok_or_else(not_http)?;
        let (name, addresses) = match host {
            Host::Ipv4(ip) => (None, vec![SocketAddr::new(IpAddr::V4(ip), port)]),
            Host::Ipv6(ip) => (None, vec![SocketAddr::new(IpAddr::V6(ip), port)]),
            Host::Domain(domain) => {
                let found: Vec<SocketAddr> = tokio::net::lookup_host((domain, port))
                    .await
                    .map_err(|_| FetchError::Resolve(domain.to_owned()))?
                    .collect();
                if found.is_empty() {
                    return Err(FetchError::Resolve(domain.to_owned()));
                }
                (Some(domain.to_owned()), found)
            }
        };
        let shown = url.host_str().unwrap_or_default().to_owned();
        for address in &addresses {
            if !is_public(address.ip()) && !self.allow.contains(&address.ip()) {
                return Err(FetchError::NotPublic(shown));
            }
        }
        Ok(Checked { name, addresses })
    }
}

/// Why: the address rule upstream takes from Python's `is_global`.
/// What: unwraps IPv4-mapped and NAT64 addresses, then refuses private,
/// loopback, link-local, shared, documentation, benchmark, reserved and
/// multicast ranges. IPv6 must sit in global unicast `2000::/3`, outside the
/// documentation, Teredo/IETF and 6to4 blocks.
/// Test: `classifies_addresses_like_upstream`.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => match unwrap_v4(v6) {
            Some(v4) => is_public_v4(v4),
            None => is_public_v6(v6),
        },
    }
}

/// The IPv4 address inside an IPv4-mapped or NAT64 address.
fn unwrap_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return Some(v4);
    }
    let s = ip.segments();
    let nat64 = s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|&x| x == 0);
    // The low 32 bits are the IPv4 address; the mask makes the cast exact.
    nat64.then(|| Ipv4Addr::from((u128::from(ip) & 0xffff_ffff) as u32))
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let blocked = a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224;
    !blocked
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let global_unicast = s[0] & 0xe000 == 0x2000;
    let documentation = (s[0] == 0x2001 && s[1] == 0x0db8) || s[0] & 0xfff0 == 0x3ff0;
    let ietf = s[0] == 0x2001 && s[1] < 0x0200;
    let six_to_four = s[0] == 0x2002;
    global_unicast && !documentation && !ietf && !six_to_four
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_addresses_like_upstream() {
        let refused = [
            "127.0.0.1",
            "10.0.0.1",
            "172.17.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "224.0.0.1",
            "0.0.0.0",
            "::1",
            "::ffff:127.0.0.1",
            "fe80::1",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "fc00::1",
            "2001:db8::1",
        ];
        for text in refused {
            let ip: IpAddr = text.parse().expect("test literal parses");
            assert!(!is_public(ip), "{text} must be refused");
        }
        let accepted = [
            "93.184.215.14",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
        ];
        for text in accepted {
            let ip: IpAddr = text.parse().expect("test literal parses");
            assert!(is_public(ip), "{text} must be accepted");
        }
    }

    #[tokio::test]
    async fn refuses_private_address() {
        for address in [
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://[::ffff:10.0.0.1]/",
        ] {
            let url = Url::parse(address).expect("test URL parses");
            let refused = Guard::default().check(&url).await;
            assert!(
                matches!(refused, Err(FetchError::NotPublic(_))),
                "{address}: {refused:?}"
            );
        }
    }

    #[tokio::test]
    async fn refuses_loopback_address() {
        for address in [
            "http://127.0.0.1/",
            "http://[::1]/",
            "http://localhost:8080/",
        ] {
            let url = Url::parse(address).expect("test URL parses");
            let refused = Guard::default().check(&url).await;
            assert!(
                matches!(refused, Err(FetchError::NotPublic(_))),
                "{address}: {refused:?}"
            );
        }
    }

    #[tokio::test]
    async fn refuses_non_http_schemes() {
        for address in ["file:///etc/hosts", "ftp://example.com/"] {
            let url = Url::parse(address).expect("test URL parses");
            let refused = Guard::default().check(&url).await;
            assert!(
                matches!(refused, Err(FetchError::NotHttp(_))),
                "{address}: {refused:?}"
            );
        }
    }
}
