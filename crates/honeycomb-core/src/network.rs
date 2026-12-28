use std::net::SocketAddr;

/// Relative to the build directory. One UTF-8 loopback address per route or host channel, in policy order.
pub const ENDPOINTS_FILE: &str = ".honeycomb/endpoints";

/// A session-local listener with no remote network destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostChannel {
    /// One TCP connection for the lifetime of this listener.
    Stream,
    /// One UDP sender, selected by its first datagram.
    Datagram,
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

/// Only the trusted host chooses and resolves destinations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    /// Fixed remote IP address and port.
    pub target: SocketAddr,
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
