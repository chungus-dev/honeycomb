use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use honeycomb_core::{HostChannel, Protocol, Route, RouteScope};

use crate::MAX_SLOTS;

pub(super) fn validate(routes: &[Route]) -> io::Result<()> {
    if routes.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut available = MAX_SLOTS;
    for (index, route) in routes.iter().enumerate() {
        let udp = route.protocol == Protocol::Udp;
        if route.slots == 0
            || route.slots > available
            || (udp && route.slots != 1)
            || routes[..index].iter().any(|other| {
                other.target == route.target && (other.protocol == Protocol::Udp) == udp
            })
            || !valid(route.target, &route.protocol, route.scope)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        available -= route.slots;
    }
    Ok(())
}

pub(super) fn host_peers(channels: &[HostChannel]) -> io::Result<Vec<Route>> {
    let mut peers = Vec::new();
    for &channel in channels {
        if let HostChannel::DatagramWithPeer { target, scope } = channel {
            peers.push(Route {
                target,
                scope,
                protocol: Protocol::Udp,
                slots: 1,
            });
        }
    }
    if !peers.is_empty() {
        validate(&peers)?;
    }
    Ok(peers)
}

pub(super) fn normalize_authority(authority: &str) -> Option<String> {
    let (_, port) = authority.split_once(':')?;
    let port = port.parse::<u16>().ok()?;
    (allowed_port(port) && valid_authority(authority, port)).then(|| authority.to_ascii_lowercase())
}

pub(super) fn valid_proxy_target(authority: &str, target: SocketAddr) -> bool {
    valid_authority(authority, target.port()) && valid(target, &Protocol::Tcp, RouteScope::Public)
}

fn allowed_port(port: u16) -> bool {
    !matches!(port, 0 | 53 | 853 | 5353 | 5355)
}

fn valid(target: SocketAddr, mode: &Protocol, scope: RouteScope) -> bool {
    if !allowed_port(target.port()) {
        return false;
    }
    if let Protocol::Connect(authority) = mode
        && (scope != RouteScope::Public || !valid_authority(authority, target.port()))
    {
        return false;
    }
    if let SocketAddr::V6(v6) = target
        && (v6.scope_id() != 0 || v6.flowinfo() != 0)
    {
        return false;
    }
    match scope {
        RouteScope::Public => public(target.ip()),
        RouteScope::Loopback => match target {
            SocketAddr::V4(a) => *a.ip() == Ipv4Addr::LOCALHOST,
            SocketAddr::V6(a) => a.ip().is_loopback(),
        },
        RouteScope::Private => match target {
            SocketAddr::V4(a) => a.ip().is_private(),
            SocketAddr::V6(a) => {
                let [first, second, ..] = a.ip().segments();
                // Exclude the AWS and Google Cloud service ranges within ULA.
                (0xfd00..=0xfdff).contains(&first)
                    && !matches!((first, second), (0xfd00, 0x0ec2) | (0xfd20, 0x00ce))
            }
        },
    }
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [x, y, z, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && x != 0
                && x < 224
                && ip.octets() != [168, 63, 129, 16]
                && !matches!(
                    (x, y, z),
                    (100, 64..=127, _)
                        | (192, 0, 0)
                        | (192, 31, 196)
                        | (192, 52, 193)
                        | (192, 175, 48)
                        | (192, 88, 99)
                        | (198, 18..=19, _)
                )
        }
        IpAddr::V6(ip) => {
            let [first, second, third, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&first)
                && first != 0x2002
                && (first, second, third) != (0x2620, 0x4f, 0x8000)
                && !(first == 0x2001 && second < 0x200)
        }
    }
}

fn valid_authority(authority: &str, expected_port: u16) -> bool {
    let Some((host, port)) = authority.split_once(':') else {
        return false;
    };
    port == expected_port.to_string() && honeycomb_core::valid_connect_host(host)
}

#[cfg(test)]
#[path = "../tests/unit/rules.rs"]
mod tests;
