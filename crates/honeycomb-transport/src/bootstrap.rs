use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use honeycomb_core::{HostChannel, Protocol, Route};

use crate::{MAX_SLOTS, TRANSPORT_VERSION};

pub const FILE_NAME: &str = "handles";
const MAX_BYTES: usize = 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Listener {
    Tcp {
        ip: IpAddr,
        proxy: bool,
        pipes: Vec<usize>,
    },
    Proxy {
        pipes: Vec<usize>,
    },
    Udp {
        ip: IpAddr,
        pipe: usize,
    },
}

fn accept_handle(seen: &mut HashSet<usize>, value: usize) -> bool {
    // One control pipe plus at most MAX_SLOTS data pipes.
    seen.len() <= MAX_SLOTS && value != 0 && value != usize::MAX && seen.insert(value)
}

#[derive(PartialEq, Eq)]
enum Kind {
    Tcp,
    Udp,
    Connect,
    Proxy,
}

struct Binding {
    ip: IpAddr,
    kind: Kind,
    slots: usize,
}

/// The helper sees only loopback listeners and handles.
pub struct Layout(Vec<Binding>);

impl Layout {
    /// Combine listeners in endpoint order and enforce the shared slot budget.
    ///
    /// # Errors
    /// Requires at least one listener and at most `MAX_SLOTS` pipes.
    pub fn combined(
        channels: &[HostChannel],
        routes: &[Route],
        proxy_slots: usize,
    ) -> io::Result<Self> {
        let mut listeners = Vec::new();
        if !channels.is_empty() {
            listeners.extend(Self::host(channels)?.0);
        }
        if !routes.is_empty() {
            listeners.extend(Self::routes(routes)?.0);
        }
        if proxy_slots != 0 {
            listeners.push(Binding {
                ip: Ipv4Addr::LOCALHOST.into(),
                kind: Kind::Proxy,
                slots: proxy_slots,
            });
        }
        let mut available = MAX_SLOTS;
        for listener in &listeners {
            available = available
                .checked_sub(listener.slots)
                .ok_or(io::ErrorKind::InvalidInput)?;
        }
        if listeners.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self(listeners))
    }

    /// # Errors
    /// Rejects invalid or excessive routes.
    pub fn routes(routes: &[Route]) -> io::Result<Self> {
        crate::rules::validate(routes)?;
        Ok(Self(
            routes
                .iter()
                .map(|route| Binding {
                    ip: if route.target.is_ipv4() {
                        Ipv4Addr::LOCALHOST.into()
                    } else {
                        Ipv6Addr::LOCALHOST.into()
                    },
                    kind: match route.protocol {
                        Protocol::Tcp => Kind::Tcp,
                        Protocol::Connect(_) => Kind::Connect,
                        Protocol::Udp => Kind::Udp,
                    },
                    slots: route.slots,
                })
                .collect(),
        ))
    }

    /// # Errors
    /// Requires one to `MAX_SLOTS` host channels.
    pub fn host(channels: &[HostChannel]) -> io::Result<Self> {
        if !(1..=MAX_SLOTS).contains(&channels.len()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self(
            channels
                .iter()
                .map(|channel| Binding {
                    ip: Ipv4Addr::LOCALHOST.into(),
                    kind: match channel {
                        HostChannel::Stream => Kind::Tcp,
                        HostChannel::Datagram | HostChannel::DatagramWithPeer { .. } => Kind::Udp,
                    },
                    slots: 1,
                })
                .collect(),
        ))
    }
}

/// # Errors
/// Rejects mismatched counts and invalid or repeated handles.
pub fn encode(control: usize, layout: &Layout, mut pipes: &[usize]) -> io::Result<Vec<u8>> {
    let mut seen = HashSet::new();
    if !accept_handle(&mut seen, control) || !pipes.iter().all(|&h| accept_handle(&mut seen, h)) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut output = Vec::new();
    write!(output, "{TRANSPORT_VERSION}\n{control}")?;
    for route in &layout.0 {
        let family = if route.ip.is_ipv4() { 4 } else { 6 };
        let kind = match route.kind {
            Kind::Tcp => "tcp",
            Kind::Connect => "connect",
            Kind::Proxy => "proxy",
            Kind::Udp => "udp",
        };
        let (group, rest) = pipes
            .split_at_checked(route.slots)
            .ok_or(io::ErrorKind::InvalidInput)?;
        write!(output, "\n{family} {kind}")?;
        for handle in group {
            write!(output, " {handle}")?;
        }
        pipes = rest;
    }
    if !pipes.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(output)
}

/// Validate the complete handoff before the peer takes ownership of any handle.
///
/// # Errors
/// Rejects invalid, duplicate or excessive handles and incompatible listeners.
pub fn read(input: impl Read) -> io::Result<(usize, Vec<Listener>)> {
    let mut spec = String::new();
    input.take(MAX_BYTES as u64 + 1).read_to_string(&mut spec)?;
    let mut lines = spec.lines();
    if spec.len() > MAX_BYTES || lines.next() != Some(TRANSPORT_VERSION) {
        return Err(io::ErrorKind::InvalidData.into());
    }

    let mut seen = HashSet::new();
    let mut handle = |word: &str| {
        let value = word
            .parse::<usize>()
            .map_err(|_| io::ErrorKind::InvalidData)?;
        if word.starts_with(['+', '0']) || !accept_handle(&mut seen, value) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(value)
    };
    let control = handle(lines.next().ok_or(io::ErrorKind::InvalidData)?)?;
    let mut listeners = Vec::new();
    for line in lines {
        let mut fields = line.split(' ');
        let ip: IpAddr = match fields.next() {
            Some("4") => Ipv4Addr::LOCALHOST.into(),
            Some("6") => Ipv6Addr::LOCALHOST.into(),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        let kind = fields.next().ok_or(io::ErrorKind::InvalidData)?;
        let pipes = fields.map(&mut handle).collect::<io::Result<Vec<_>>>()?;
        let listener = match (kind, pipes.as_slice()) {
            ("proxy", [_, ..]) if ip.is_ipv4() => Listener::Proxy { pipes },
            ("udp", &[pipe]) => Listener::Udp { ip, pipe },
            ("tcp" | "connect", [_, ..]) => Listener::Tcp {
                ip,
                proxy: kind == "connect",
                pipes,
            },
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        listeners.push(listener);
    }
    if listeners.is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((control, listeners))
}

/// One big-endian port per listener, in policy order.
///
/// # Errors
/// Rejects empty or oversized lists and unbound ports.
pub fn encode_ports(ports: &[u16]) -> io::Result<Vec<u8>> {
    if !(1..=MAX_SLOTS).contains(&ports.len()) || ports.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut reply = Vec::with_capacity(TRANSPORT_VERSION.len() + size_of_val(ports));
    reply.extend_from_slice(TRANSPORT_VERSION.as_bytes());
    for port in ports {
        reply.extend_from_slice(&port.to_be_bytes());
    }
    Ok(reply)
}

/// The helper supplies only ports. The host chooses each loopback address.
///
/// # Errors
/// Fails on incompatible, incomplete or conflicting listener assignments.
pub async fn read_endpoints(
    control: &mut (impl tokio::io::AsyncRead + Unpin),
    layout: &Layout,
) -> io::Result<Vec<SocketAddr>> {
    use tokio::io::AsyncReadExt;
    let routes = &layout.0;
    let mut version = [0; TRANSPORT_VERSION.len()];
    control.read_exact(&mut version).await?;
    if version != TRANSPORT_VERSION.as_bytes() {
        return Err(io::Error::other("Incompatible Honeycomb transport"));
    }

    let mut endpoints = Vec::with_capacity(routes.len());
    let mut seen = HashSet::with_capacity(routes.len());
    for route in routes {
        let port = control.read_u16().await?;
        let local = SocketAddr::new(route.ip, port);
        if port == 0 || !seen.insert((local, route.kind == Kind::Udp)) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        endpoints.push(local);
    }
    Ok(endpoints)
}

#[cfg(test)]
#[path = "../tests/unit/bootstrap.rs"]
mod tests;
