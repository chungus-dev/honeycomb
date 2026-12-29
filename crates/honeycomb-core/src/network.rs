use std::net::SocketAddr;
use std::time::Duration;

/// Relative to the build directory. One UTF-8 loopback address per listener, in policy order.
pub const ENDPOINTS_FILE: &str = ".honeycomb/endpoints";

/// A session-local listener. Only the host can use a configured remote peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostChannel {
    /// One TCP connection for the lifetime of this listener.
    Stream,
    /// One UDP sender, selected by its first datagram.
    Datagram,
    /// A local datagram channel and a separate, host-only UDP socket.
    /// No packets are forwarded automatically. Loss of the route ends the session.
    DatagramWithPeer {
        /// Fixed destination for the host socket.
        target: SocketAddr,
        /// Permitted address class, selected independently of DNS.
        scope: RouteScope,
    },
}

/// How the local listener forwards traffic to its destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Protocol {
    /// Forward a byte stream.
    Tcp,
    /// Forward datagrams from one local sender.
    Udp,
    /// HTTP/1.1 CONNECT for an exact ASCII host:port. The tunnel payload is opaque.
    Connect(String),
}

/// Address class the host permits for one endpoint. Never infer it from DNS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RouteScope {
    /// Public destinations subject to the broker's port and route checks.
    #[default]
    Public,
    /// Only `127.0.0.1` or `::1` on the host. TCP and UDP only.
    Loopback,
    /// RFC 1918 IPv4 or locally assigned IPv6 ULA. TCP and UDP only.
    Private,
}

/// Only the trusted host chooses and resolves destinations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    /// Fixed remote IP address and port.
    pub target: SocketAddr,
    /// The fixed target must match this scope.
    pub scope: RouteScope,
    /// Transport accepted by this listener.
    pub protocol: Protocol,
    /// Concurrent streams, or exactly one sender for UDP.
    pub slots: usize,
}

/// Accept only ASCII hostnames with a non-numeric suffix for CONNECT.
#[must_use]
pub fn valid_connect_host(host: &str) -> bool {
    let Some((_, suffix)) = host.rsplit_once('.') else {
        return false;
    };
    host.len() <= 253
        && suffix.bytes().any(|b| b.is_ascii_alphabetic())
        && !suffix
            .strip_prefix("0x")
            .or_else(|| suffix.strip_prefix("0X"))
            .is_some_and(|tail| tail.bytes().all(|b| b.is_ascii_hexdigit()))
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Maximum combined slot count across all listeners in a session.
pub const MAX_SLOTS: usize = 16;

/// Upper bound used by the helper while waiting for the host.
pub const MAX_DECISION_TIMEOUT: Duration = Duration::from_secs(60);

/// Limits for a session's optional dynamic HTTP CONNECT listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectProxyPolicy {
    /// Concurrent connections, including those waiting for approval.
    pub max_connections: usize,
    /// Number of connections that may wait for a decision, at most `max_connections`.
    pub max_pending: usize,
    /// Session grants, including those without an open connection (1 to 256).
    pub max_grants: usize,
    /// Deadline shared by all clients waiting for the same authority.
    pub decision_timeout: Duration,
}

impl Default for ConnectProxyPolicy {
    fn default() -> Self {
        Self {
            max_connections: 8,
            max_pending: 8,
            max_grants: 64,
            decision_timeout: Duration::from_secs(15),
        }
    }
}

impl ConnectProxyPolicy {
    /// Check the listener limits before starting the helper.
    ///
    /// # Errors
    /// Requires 1 to 16 connections, a positive pending limit no larger than
    /// the slot count, 1 to 256 grants and a deadline from 1 ms to 60 s.
    pub fn validate(self) -> std::io::Result<()> {
        if !(1..=MAX_SLOTS).contains(&self.max_connections)
            || !(1..=self.max_connections).contains(&self.max_pending)
            || !(1..=256).contains(&self.max_grants)
            || !(Duration::from_millis(1)..=MAX_DECISION_TIMEOUT).contains(&self.decision_timeout)
        {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        Ok(())
    }
}
