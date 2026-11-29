//! Who may use the service (a port of `Security/AccessControl.cs`).
//!
//! - A token is configured: every request must present it, as the `X-Kea-Token` header or the
//!   `kea_token` cookie.
//! - No token: only loopback is served.
//! - `AllowAnonymous`: open to everyone; only sensible behind a proxy that authenticates.

use std::net::IpAddr;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub const HEADER_NAME: &str = "x-kea-token";
pub const COOKIE_NAME: &str = "kea_token";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessDecision {
    Allowed,
    TokenRequired,
    LoopbackOnly,
}

impl AccessDecision {
    /// The enum name, which the 401 body reports as `reason`.
    pub fn name(self) -> &'static str {
        match self {
            AccessDecision::Allowed => "Allowed",
            AccessDecision::TokenRequired => "TokenRequired",
            AccessDecision::LoopbackOnly => "LoopbackOnly",
        }
    }
}

pub struct AccessControl {
    expected: Option<[u8; 32]>,
    allow_anonymous: bool,
}

fn hash(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

impl AccessControl {
    pub fn new(token: &str, allow_anonymous: bool) -> Self {
        AccessControl {
            expected: (!token.is_empty()).then(|| hash(token)),
            allow_anonymous,
        }
    }

    pub fn token_required(&self) -> bool {
        self.expected.is_some()
    }

    pub fn allows_remote(&self) -> bool {
        self.token_required() || self.allow_anonymous
    }

    /// Compares hashes in constant time, which also hides the token's length.
    pub fn is_valid_token(&self, candidate: Option<&str>) -> bool {
        match (self.expected, candidate) {
            (Some(expected), Some(c)) if !c.is_empty() => bool::from(hash(c).ct_eq(&expected)),
            _ => false,
        }
    }

    /// Decides one request. `header` is the first `X-Kea-Token` value, present even if empty;
    /// `cookie` the `kea_token` cookie, already unescaped. `X-Forwarded-For` is never trusted.
    pub fn check(&self, peer: Option<IpAddr>, header: Option<&str>, cookie: Option<&str>) -> AccessDecision {
        if self.token_required() {
            let presented = header.or(cookie);
            return if self.is_valid_token(presented) {
                AccessDecision::Allowed
            } else {
                AccessDecision::TokenRequired
            };
        }
        if self.allow_anonymous {
            return AccessDecision::Allowed;
        }
        if peer.is_some_and(is_loopback) {
            AccessDecision::Allowed
        } else {
            AccessDecision::LoopbackOnly
        }
    }
}

/// Loopback, including a v4 loopback address mapped into v6 on a dual-stack socket.
pub fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
    }
}

/// Finds one cookie in a `Cookie` header and unescapes it, as ASP.NET Core does.
pub fn find_cookie(header: &str, name: &str) -> Option<String> {
    for part in header.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if k.trim() == name {
                let v = v.trim().trim_matches('"');
                return Some(percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned());
            }
        }
    }
    None
}

/// `Uri.EscapeDataString`, which is how ASP.NET Core writes a cookie value.
pub fn escape_cookie(value: &str) -> String {
    use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
    utf8_percent_encode(value, KEEP).to_string()
}

#[cfg(test)]
mod tests {
    //! Port of tests/Kea.Web.Tests/AccessControlTests.cs.
    use super::*;

    fn ip(s: &str) -> Option<IpAddr> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn without_a_token_local_requests_are_allowed() {
        for a in ["127.0.0.1", "::1", "127.0.0.5"] {
            assert_eq!(
                AccessControl::new("", false).check(ip(a), None, None),
                AccessDecision::Allowed
            );
        }
    }

    #[test]
    fn without_a_token_remote_requests_are_refused() {
        for a in ["192.168.1.50", "10.0.0.3", "203.0.113.9"] {
            assert_eq!(
                AccessControl::new("", false).check(ip(a), None, None),
                AccessDecision::LoopbackOnly
            );
        }
    }

    #[test]
    fn without_a_token_an_unknown_peer_is_refused() {
        assert_eq!(
            AccessControl::new("", false).check(None, None, None),
            AccessDecision::LoopbackOnly
        );
    }

    #[test]
    fn with_a_token_the_header_or_cookie_is_accepted() {
        let a = AccessControl::new("s3cret", false);
        assert_eq!(
            a.check(ip("203.0.113.9"), Some("s3cret"), None),
            AccessDecision::Allowed
        );
        assert_eq!(
            a.check(ip("203.0.113.9"), None, Some("s3cret")),
            AccessDecision::Allowed
        );
    }

    #[test]
    fn with_a_token_anything_else_is_refused() {
        let a = AccessControl::new("s3cret", false);
        for p in ["wrong", "s3cre", "s3cret ", "S3CRET", ""] {
            assert_eq!(
                a.check(ip("203.0.113.9"), Some(p), None),
                AccessDecision::TokenRequired,
                "{p}"
            );
        }
        // An empty header still counts as presented, so a good cookie does not rescue it.
        assert_eq!(
            a.check(ip("203.0.113.9"), Some(""), Some("s3cret")),
            AccessDecision::TokenRequired
        );
    }

    #[test]
    fn with_a_token_even_local_requests_must_present_it() {
        assert_eq!(
            AccessControl::new("s3cret", false).check(ip("127.0.0.1"), None, None),
            AccessDecision::TokenRequired
        );
    }

    #[test]
    fn is_valid_token_rejects_null_and_empty() {
        let a = AccessControl::new("s3cret", false);
        assert!(!a.is_valid_token(None));
        assert!(!a.is_valid_token(Some("")));
        assert!(a.is_valid_token(Some("s3cret")));
        assert!(!AccessControl::new("", false).is_valid_token(Some("anything")));
    }

    #[test]
    fn allow_anonymous_serves_everyone_but_a_token_still_wins() {
        assert_eq!(
            AccessControl::new("", true).check(ip("203.0.113.9"), None, None),
            AccessDecision::Allowed
        );
        assert_eq!(
            AccessControl::new("s3cret", true).check(ip("203.0.113.9"), None, None),
            AccessDecision::TokenRequired
        );
    }

    #[test]
    fn allows_remote_reports_reachability() {
        assert!(!AccessControl::new("", false).allows_remote());
        assert!(AccessControl::new("s3cret", false).allows_remote());
        assert!(AccessControl::new("", true).allows_remote());
    }

    #[test]
    fn is_loopback_handles_ipv4_mapped_addresses() {
        assert!(is_loopback("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_loopback("::ffff:203.0.113.9".parse().unwrap()));
    }

    #[test]
    fn cookies_round_trip_base64_tokens() {
        let token = "ab+/cd==";
        let escaped = escape_cookie(token);
        assert_eq!(escaped, "ab%2B%2Fcd%3D%3D");
        assert_eq!(
            find_cookie(&format!("x=1; kea_token={escaped}"), COOKIE_NAME).as_deref(),
            Some(token)
        );
    }
}
