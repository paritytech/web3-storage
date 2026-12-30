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
    /// The port is not a number from 0 to 65535.
    InvalidPort(String),
    /// `http-path` is the last segment and has no value.
    MissingHttpPath,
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
            Self::InvalidPort(port) => write!(f, "invalid multiaddr port: {port:?}"),
            Self::MissingHttpPath => write!(f, "missing value for http-path in multiaddr"),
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
/// A `tls` (or `https`/`wss`) segment selects `https`. The default port of
/// the scheme (`443` for https, `80` for http) is left out of the URL. An
/// `http-path/<segment>` appends a percent-decoded path. `ip6` hosts are
/// bracketed.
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

    let host = match parts[0] {
        "ip4" | "dns4" | "dns6" | "dns" => parts[1].to_string(),
        "ip6" => format!("[{}]", parts[1]),
        other => return Err(MultiaddrError::UnsupportedProtocol(other.to_string())),
    };

    if parts[2] != "tcp" {
        return Err(MultiaddrError::UnsupportedTransport(parts[2].to_string()));
    }
    let port: u16 = parts[3]
        .parse()
        .map_err(|_| MultiaddrError::InvalidPort(parts[3].to_string()))?;

    // Segments after `tcp/<port>` select the scheme and an optional path.
    let rest = &parts[4..];
    let tls = rest.iter().any(|p| matches!(*p, "tls" | "https" | "wss"));
    let scheme = if tls { "https" } else { "http" };

    let path = match rest.iter().position(|p| *p == "http-path") {
        Some(idx) => {
            let raw = rest.get(idx + 1).ok_or(MultiaddrError::MissingHttpPath)?;
            format!("/{}", percent_decode(raw).trim_start_matches('/'))
        }
        None => String::new(),
    };

    let default_port = if tls { 443 } else { 80 };
    let port_suffix = if port == default_port {
        String::new()
    } else {
        format!(":{port}")
    };
    Ok(format!("{scheme}://{host}{port_suffix}{path}"))
}

/// Decode `%XX` escapes in an `http-path` segment, where `XX` is two hex
/// digits. Other bytes are copied.
fn percent_decode(s: &str) -> String {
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
    String::from_utf8_lossy(&out).into_owned()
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
    fn bytes_that_are_not_utf8_are_rejected() {
        assert_eq!(
            multiaddr_to_http_url(&[0xff, 0xfe]),
            Err(MultiaddrError::NotUtf8)
        );
    }
}
