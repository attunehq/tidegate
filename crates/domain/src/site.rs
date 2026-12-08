//! Where Tidegate is served from: its public origin.

use std::fmt;

use url::{Host, Url};

/// Tidegate's public origin, such as `https://tidegate.attune.inc`: a scheme, host, and port
/// only, exactly as the WHATWG URL standard serializes an origin (no path, no trailing slash,
/// lower case host, no default port).
#[derive(Clone, PartialEq, Eq)]
pub struct Origin(String);

/// A value that is not just an origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotAnOrigin;

impl Origin {
    /// The origin, if `value` is exactly one (`url::Url::parse(value)`'s origin serializes back
    /// to `value`, and isn't the opaque `null`).
    pub fn parse(value: &str) -> Result<Self, NotAnOrigin> {
        let url = Url::parse(value).map_err(|_parse_error| NotAnOrigin)?;
        let origin = url.origin();
        if !origin.is_tuple() || origin.ascii_serialization() != value {
            return Err(NotAnOrigin);
        }
        Ok(Self(value.to_owned()))
    }

    /// Whether its host is this machine (`localhost`, `127.0.0.1`, or `[::1]`), so only a process
    /// beside the server can answer it.
    pub fn is_loopback(&self) -> bool {
        Url::parse(&self.0).is_ok_and(|url| match url.host() {
            Some(Host::Domain(domain)) => domain == "localhost",
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        })
    }

    /// The origin's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether it is served over HTTPS, which decides the sign-in cookie's name and `Secure`.
    pub fn is_https(&self) -> bool {
        self.0.starts_with("https:")
    }

    /// The MCP endpoint's resource identifier (RFC 8707): the origin and `/mcp`.
    pub fn mcp_resource(&self) -> String {
        format!("{}/mcp", self.0)
    }

    /// Where Google sends a person back after signing in: the origin and `/auth/callback`.
    pub fn callback_uri(&self) -> String {
        format!("{}/auth/callback", self.0)
    }

    /// Where GitHub sends a person back after signing in: the origin and `/auth/github/callback`.
    pub fn github_callback_uri(&self) -> String {
        format!("{}/auth/github/callback", self.0)
    }

    /// Where Slack sends an admin back after they choose a channel: the origin and
    /// `/auth/slack/callback`.
    pub fn slack_callback_uri(&self) -> String {
        format!("{}/auth/slack/callback", self.0)
    }
}

impl fmt::Debug for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
