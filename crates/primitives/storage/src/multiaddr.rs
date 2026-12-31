// SPDX-License-Identifier: Apache-2.0

//! Conversion of a provider's on-chain multiaddr to an HTTP(S) base URL.
//!
//! `storage-client` and the provider node both reach a provider through the
//! multiaddr it registered on chain. Both use [`multiaddr_to_http_url`], so
//! one address gives one URL on both sides.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::fmt;
use core::net::{Ipv4Addr, Ipv6Addr};

/// A multiaddr that [`multiaddr_to_http_url`] cannot convert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiaddrError {
    /// The bytes are not valid UTF-8.
    NotUtf8,
    /// The address has fewer segments than `/<proto>/<host>/tcp/<port>`.
    TooShort(String),
    /// The first segment is not `ip4`, `ip6`, `dns4`, `dns6` or `dns`.
    UnsupportedProtocol(String),
    /// The third segment is not `tcp`.
    UnsupportedTransport(String),
    /// The host is not an IPv4 address (`ip4`), an IPv6 address (`ip6`) or a
    /// host name (`dns`, `dns4`, `dns6`): labels of ASCII letters, digits, `-`
    /// and `_`, separated by `.`. An internationalized host name must be in
    /// its `xn--` form.
    InvalidHost(String),
    /// The port is not a number from 1 to 65535.
    InvalidPort(String),
    /// `http-path` is the last segment and has no value.
    MissingHttpPath,
    /// The decoded `http-path` is not valid UTF-8, or it contains `?`, `#`
    /// or a control character.
    InvalidHttpPath(String),
}

impl fmt::Display for MultiaddrError {
    // The text in a variant comes from chain state that any provider can set.
    // `{:?}` quotes it and escapes control characters such as a line break.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotUtf8 => write!(f, "multiaddr is not valid UTF-8"),
            Self::TooShort(multiaddr) => write!(f, "invalid multiaddr format: {multiaddr:?}"),
            Self::UnsupportedProtocol(protocol) => {
                write!(f, "unsupported multiaddr protocol: {protocol:?}")
            }
            Self::UnsupportedTransport(transport) => {
                write!(f, "unsupported multiaddr transport: {transport:?}")
            }
            Self::InvalidHost(host) => write!(f, "invalid multiaddr host: {host:?}"),
            Self::InvalidPort(port) => write!(f, "invalid multiaddr port: {port:?}"),
            Self::MissingHttpPath => write!(f, "missing value for http-path in multiaddr"),
            Self::InvalidHttpPath(path) => write!(f, "invalid http-path in multiaddr: {path:?}"),
        }
    }
}

impl core::error::Error for MultiaddrError {}

/// Convert a multiaddr to an HTTP(S) base URL.
///
/// Handles the two forms the provider node registers on chain:
/// - `/ip4/<host>/tcp/<port>` (also `ip6`/`dns4`/`dns6`/`dns`) gives
///   `http://<host>:<port>`
/// - `/dns4/<host>/tcp/443/tls/http/http-path/<path>` gives
///   `https://<host>/<path>`
///
/// A `tls` (or `https`/`wss`) segment before `http-path` selects `https`.
/// The default port of the scheme (`443` for https, `80` for http) is left
/// out of the URL. An `http-path/<segment>` appends the percent-decoded
/// segment as the path, without a `/` at its end; segments after it are
/// ignored. `ip6` hosts are bracketed.
///
/// The address comes from chain state that any provider can set, and callers
/// append a request path to the result. The host must therefore be an IP
/// address or a host name, the port must not be 0, and the decoded path must
/// not contain `?`, `#` or a control character.
///
/// It does not implement the full multiaddr grammar. A bare `tcp/443` stays
/// http and a trailing `/p2p/...` is ignored. The TypeScript side
/// (`parseMultiaddrToUrl`) uses a multiaddr library and can return a
/// different URL, or none, for the same address.
pub fn multiaddr_to_http_url(multiaddr: &[u8]) -> Result<String, MultiaddrError> {
    let multiaddr = core::str::from_utf8(multiaddr).map_err(|_| MultiaddrError::NotUtf8)?;
    let parts: Vec<&str> = multiaddr.split('/').filter(|s| !s.is_empty()).collect();

    // The shortest accepted form is `<proto>/<host>/tcp/<port>`.
    if parts.len() < 4 {
        return Err(MultiaddrError::TooShort(multiaddr.to_string()));
    }

    let host = parts[1];
    // Labels separated by `.`, none of them empty. One `.` at the end is the
    // fully qualified form.
    let is_host_name = |host: &str| {
        host.strip_suffix('.')
            .unwrap_or(host)
            .split('.')
            .all(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
    };
    let (valid_host, host_in_url) = match parts[0] {
        "ip4" => (host.parse::<Ipv4Addr>().is_ok(), host.to_string()),
        "ip6" => (host.parse::<Ipv6Addr>().is_ok(), format!("[{host}]")),
        "dns4" | "dns6" | "dns" => (is_host_name(host), host.to_string()),
        other => return Err(MultiaddrError::UnsupportedProtocol(other.to_string())),
    };
    if !valid_host {
        return Err(MultiaddrError::InvalidHost(host.to_string()));
    }

    if parts[2] != "tcp" {
        return Err(MultiaddrError::UnsupportedTransport(parts[2].to_string()));
    }
    let port = match parts[3].parse::<u16>() {
        Ok(port) if port != 0 => port,
        _ => return Err(MultiaddrError::InvalidPort(parts[3].to_string())),
    };

    // Segments after `tcp/<port>` select the scheme and an optional path.
    // The value of `http-path` is a path, not a protocol name.
    let rest = &parts[4..];
    let http_path = rest.iter().position(|p| *p == "http-path");
    let protocols = &rest[..http_path.unwrap_or(rest.len())];
    let tls = protocols
        .iter()
        .any(|p| matches!(*p, "tls" | "https" | "wss"));
    let scheme = if tls { "https" } else { "http" };

    let path = match http_path {
        Some(idx) => {
            let raw = rest.get(idx + 1).ok_or(MultiaddrError::MissingHttpPath)?;
            let decoded = percent_decode(raw)
                .filter(|path| !path.contains(|c: char| matches!(c, '?' | '#') || c.is_control()))
                .ok_or_else(|| MultiaddrError::InvalidHttpPath(raw.to_string()))?;
            // Callers append `/<request path>`, so the base has no `/` at
            // its end.
            match decoded.trim_matches('/') {
                "" => String::new(),
                path => format!("/{path}"),
            }
        }
        None => String::new(),
    };

    let default_port = if tls { 443 } else { 80 };
    let port_suffix = if port == default_port {
        String::new()
    } else {
        format!(":{port}")
    };
    Ok(format!("{scheme}://{host_in_url}{port_suffix}{path}"))
}

/// Decode `%XX` escapes in an `http-path` segment, where `XX` is two hex
/// digits. Other bytes are copied. `None` when the result is not valid UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    fn hex_digit(byte: u8) -> Option<u8> {
        char::from(byte).to_digit(16).map(|digit| digit as u8)
    }

    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                out.push(high << 4 | low);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(multiaddr: &str) -> Result<String, MultiaddrError> {
        multiaddr_to_http_url(multiaddr.as_bytes())
    }

    #[test]
    fn ip4_is_http() {
        assert_eq!(
            url("/ip4/127.0.0.1/tcp/3333").unwrap(),
            "http://127.0.0.1:3333"
        );
    }

    #[test]
    fn dns_host_is_http() {
        for protocol in ["dns", "dns4", "dns6"] {
            assert_eq!(
                url(&format!("/{protocol}/provider.example/tcp/8080")).unwrap(),
                "http://provider.example:8080"
            );
        }
    }

    #[test]
    fn ip6_host_is_bracketed() {
        assert_eq!(url("/ip6/::1/tcp/3333").unwrap(), "http://[::1]:3333");
    }

    #[test]
    fn default_http_port_is_left_out() {
        assert_eq!(url("/ip4/127.0.0.1/tcp/80").unwrap(), "http://127.0.0.1");
    }

    #[test]
    fn tls_is_https_without_the_default_port() {
        assert_eq!(
            url("/dns4/host.example.com/tcp/443/tls/http").unwrap(),
            "https://host.example.com"
        );
    }

    #[test]
    fn https_and_wss_segments_are_https() {
        for segment in ["https", "wss"] {
            assert_eq!(
                url(&format!("/dns4/host.example.com/tcp/443/{segment}")).unwrap(),
                "https://host.example.com"
            );
        }
    }

    #[test]
    fn port_443_without_a_tls_segment_stays_http() {
        assert_eq!(
            url("/dns4/host.example.com/tcp/443").unwrap(),
            "http://host.example.com:443"
        );
    }

    #[test]
    fn trailing_p2p_segment_is_ignored() {
        assert_eq!(
            url("/ip4/127.0.0.1/tcp/3333/p2p/12D3KooWExample").unwrap(),
            "http://127.0.0.1:3333"
        );
    }

    #[test]
    fn tls_keeps_a_non_default_port() {
        assert_eq!(
            url("/dns4/host.example.com/tcp/8443/tls/http").unwrap(),
            "https://host.example.com:8443"
        );
    }

    #[test]
    fn http_path_is_appended_for_a_hosted_provider() {
        // The form the PreviewNet preset and `--public-multiaddr` advertise.
        assert_eq!(
            url("/dns4/previewnet.substrate.dev/tcp/443/tls/http/http-path/web3-storage-provider")
                .unwrap(),
            "https://previewnet.substrate.dev/web3-storage-provider"
        );
    }

    #[test]
    fn http_path_is_percent_decoded() {
        assert_eq!(
            url("/dns4/host.example.com/tcp/443/tls/http/http-path/a%2fb%2fc").unwrap(),
            "https://host.example.com/a/b/c"
        );
    }

    #[test]
    fn upper_case_escape_at_the_end_of_the_path_is_decoded() {
        assert_eq!(
            url("/dns4/host.example.com/tcp/443/tls/http/http-path/a%2Fb%41").unwrap(),
            "https://host.example.com/a/bA"
        );
    }

    #[test]
    fn error_message_escapes_a_line_break_in_the_multiaddr() {
        let error = url("/ip4/127.0.0.1/udp\nforged log line/1").unwrap_err();
        assert_eq!(
            error.to_string(),
            r#"unsupported multiaddr transport: "udp\nforged log line""#
        );
    }

    #[test]
    fn percent_sign_without_two_hex_digits_is_copied() {
        for path in ["a%", "a%2", "%zz", "%+f"] {
            assert_eq!(
                url(&format!(
                    "/dns4/host.example.com/tcp/443/tls/http/http-path/{path}"
                ))
                .unwrap(),
                format!("https://host.example.com/{path}")
            );
        }
    }

    #[test]
    fn percent_sign_before_a_multi_byte_character_is_copied() {
        // `%` is followed by a 3-byte character, so the two bytes after it
        // are not a character boundary.
        assert_eq!(
            url("/dns4/host.example.com/tcp/443/tls/http/http-path/%€x").unwrap(),
            "https://host.example.com/%€x"
        );
    }

    #[test]
    fn http_path_without_a_value_is_rejected() {
        assert_eq!(
            url("/dns4/host.example.com/tcp/443/tls/http/http-path"),
            Err(MultiaddrError::MissingHttpPath)
        );
    }

    #[test]
    fn address_without_a_port_is_rejected() {
        assert_eq!(
            url("/ip4/127.0.0.1"),
            Err(MultiaddrError::TooShort("/ip4/127.0.0.1".to_string()))
        );
    }

    #[test]
    fn empty_address_is_rejected() {
        assert_eq!(url(""), Err(MultiaddrError::TooShort(String::new())));
    }

    #[test]
    fn unsupported_protocol_is_rejected() {
        assert_eq!(
            url("/unix/var/run/sock/tcp/3333"),
            Err(MultiaddrError::UnsupportedProtocol("unix".to_string()))
        );
    }

    #[test]
    fn transport_other_than_tcp_is_rejected() {
        assert_eq!(
            url("/dns4/example/udp/1"),
            Err(MultiaddrError::UnsupportedTransport("udp".to_string()))
        );
    }

    #[test]
    fn port_that_is_not_a_number_is_rejected() {
        assert_eq!(
            url("/ip4/127.0.0.1/tcp/http"),
            Err(MultiaddrError::InvalidPort("http".to_string()))
        );
        assert_eq!(
            url("/ip4/127.0.0.1/tcp/70000"),
            Err(MultiaddrError::InvalidPort("70000".to_string()))
        );
    }

    #[test]
    fn port_zero_is_rejected() {
        assert_eq!(
            url("/ip4/127.0.0.1/tcp/0"),
            Err(MultiaddrError::InvalidPort("0".into()))
        );
    }

    #[test]
    fn host_that_is_not_an_address_or_a_host_name_is_rejected() {
        for (multiaddr, host) in [
            ("/ip4/example.com/tcp/80", "example.com"),
            ("/ip4/1.2.3/tcp/80", "1.2.3"),
            ("/ip6/zz/tcp/80", "zz"),
            ("/ip6/127.0.0.1/tcp/80", "127.0.0.1"),
            ("/dns4/user@10.0.0.1/tcp/80", "user@10.0.0.1"),
            ("/dns4/h?x=/tcp/1", "h?x="),
            ("/dns/h:1/tcp/1", "h:1"),
            ("/dns/[::1]/tcp/1", "[::1]"),
            ("/dns/../tcp/80", ".."),
            ("/dns/./tcp/80", "."),
            ("/dns/a..b/tcp/80", "a..b"),
            ("/dns/.example/tcp/80", ".example"),
        ] {
            assert_eq!(
                url(multiaddr),
                Err(MultiaddrError::InvalidHost(host.into())),
                "{multiaddr}"
            );
        }
    }

    #[test]
    fn host_names_with_digits_hyphens_and_underscores_are_accepted() {
        assert_eq!(
            url("/dns/provider_1.my-host.example/tcp/3333").unwrap(),
            "http://provider_1.my-host.example:3333"
        );
    }

    /// The value of `http-path` is a path. A path named like a protocol does
    /// not select the scheme.
    #[test]
    fn scheme_name_as_the_http_path_value_does_not_select_https() {
        for path in ["tls", "https", "wss"] {
            assert_eq!(
                url(&format!("/dns4/h/tcp/8080/http/http-path/{path}")).unwrap(),
                format!("http://h:8080/{path}")
            );
        }
        assert_eq!(
            url("/dns4/h/tcp/443/tls/http/http-path/tls").unwrap(),
            "https://h/tls"
        );
    }

    /// Callers append a request path to the URL. A `?` or `#` in the base
    /// would turn that request path into a query or a fragment.
    #[test]
    fn http_path_with_a_query_fragment_or_control_character_is_rejected() {
        for path in ["x%3F", "x%23y", "x?y", "a%0d%0ab", "a%00"] {
            assert_eq!(
                url(&format!("/dns4/h/tcp/443/tls/http/http-path/{path}")),
                Err(MultiaddrError::InvalidHttpPath(path.into())),
                "{path}"
            );
        }
    }

    #[test]
    fn http_path_that_does_not_decode_to_utf8_is_rejected() {
        assert_eq!(
            url("/dns4/h/tcp/443/tls/http/http-path/a%ff"),
            Err(MultiaddrError::InvalidHttpPath("a%ff".into()))
        );
    }

    #[test]
    fn segments_after_the_http_path_value_are_ignored() {
        assert_eq!(
            url("/dns4/h/tcp/443/tls/http/http-path/a/b").unwrap(),
            "https://h/a"
        );
        assert_eq!(
            url("/dns4/h/tcp/8080/http/http-path/x/tls").unwrap(),
            "http://h:8080/x",
            "a tls segment after the path does not select https"
        );
    }

    /// An empty segment is skipped, so the segments after it move one place.
    #[test]
    fn address_without_a_host_is_rejected() {
        assert_eq!(
            url("/dns4//tcp/80/tls"),
            Err(MultiaddrError::UnsupportedTransport("80".into()))
        );
    }

    #[test]
    fn fully_qualified_host_name_is_accepted() {
        assert_eq!(
            url("/dns/provider.example./tcp/8080").unwrap(),
            "http://provider.example.:8080"
        );
    }

    #[test]
    fn ip6_host_with_a_zone_id_is_rejected() {
        assert_eq!(
            url("/ip6/fe80::1%eth0/tcp/80"),
            Err(MultiaddrError::InvalidHost("fe80::1%eth0".into()))
        );
    }

    #[test]
    fn ip4_mapped_ip6_host_is_accepted() {
        assert_eq!(
            url("/ip6/::ffff:127.0.0.1/tcp/8080").unwrap(),
            "http://[::ffff:127.0.0.1]:8080"
        );
    }

    #[test]
    fn upper_case_and_punycode_host_names_are_accepted() {
        assert_eq!(
            url("/dns/Provider.Example/tcp/8080").unwrap(),
            "http://Provider.Example:8080"
        );
        assert_eq!(
            url("/dns/xn--bcher-kva.example/tcp/8080").unwrap(),
            "http://xn--bcher-kva.example:8080"
        );
    }

    #[test]
    fn host_name_that_is_not_ascii_is_rejected() {
        assert_eq!(
            url("/dns/bücher.example/tcp/8080"),
            Err(MultiaddrError::InvalidHost("bücher.example".into()))
        );
    }

    /// These values stay inside the path of the URL.
    #[test]
    fn http_path_escapes_that_stay_in_the_path_are_decoded() {
        for (path, decoded) in [
            ("%2e%2e", ".."),
            ("a%5cb", "a\\b"),
            ("%2541", "%41"),
            ("a%20b", "a b"),
        ] {
            assert_eq!(
                url(&format!("/dns4/h/tcp/443/tls/http/http-path/{path}")).unwrap(),
                format!("https://h/{decoded}"),
                "{path}"
            );
        }
    }

    /// Callers append `/<request path>` to the URL.
    #[test]
    fn http_path_has_no_slash_at_its_end() {
        assert_eq!(
            url("/dns4/h/tcp/443/tls/http/http-path/a%2f").unwrap(),
            "https://h/a"
        );
        assert_eq!(
            url("/dns4/h/tcp/443/tls/http/http-path/%2f").unwrap(),
            "https://h"
        );
        // The path cannot start a second host.
        assert_eq!(
            url("/dns4/h/tcp/443/tls/http/http-path/%2f%2fevil.example").unwrap(),
            "https://h/evil.example"
        );
    }

    #[test]
    fn bytes_that_are_not_utf8_are_rejected() {
        assert_eq!(
            multiaddr_to_http_url(&[0xff, 0xfe]),
            Err(MultiaddrError::NotUtf8)
        );
    }
}
