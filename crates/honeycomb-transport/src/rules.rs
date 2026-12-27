use std::io;
use std::net::SocketAddr;

use honeycomb_core::{Protocol, Route};

/// Maximum combined slot count across all routes in a session.
pub const MAX_SLOTS: usize = 16;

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
            || !valid(route.target, &route.protocol)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        available -= route.slots;
    }
    Ok(())
}

fn valid(target: SocketAddr, mode: &Protocol) -> bool {
    if matches!(target.port(), 0 | 53 | 853 | 5353 | 5355) {
        return false;
    }
    if let Protocol::Connect(authority) = mode
        && !valid_authority(authority, target.port())
    {
        return false;
    }
    match target {
        SocketAddr::V4(a) => {
            let ip = a.ip();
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
        SocketAddr::V6(a) => {
            let [first, second, third, ..] = a.ip().segments();
            a.scope_id() == 0
                && a.flowinfo() == 0
                && (0x2000..=0x3fff).contains(&first)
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
