use super::*;

#[test]
fn reject_ambiguous_or_unbounded_routes() -> io::Result<()> {
    let target = "192.0.2.10:443".parse().map_err(io::Error::other)?;
    let route = |protocol, slots| Route {
        scope: RouteScope::Public,
        target,
        protocol,
        slots,
    };
    validate(&[route(Protocol::Tcp, MAX_SLOTS - 1), route(Protocol::Udp, 1)])?;
    for routes in [
        vec![],
        vec![route(Protocol::Tcp, 0)],
        vec![route(Protocol::Udp, 2)],
        vec![route(Protocol::Tcp, usize::MAX)],
        vec![route(Protocol::Tcp, MAX_SLOTS), route(Protocol::Udp, 1)],
        vec![
            route(Protocol::Tcp, 1),
            route(Protocol::Connect("a.test:443".into()), 1),
        ],
        vec![route(Protocol::Udp, 1), route(Protocol::Udp, 1)],
    ] {
        assert!(matches!(validate(&routes), Err(err) if err.kind() == io::ErrorKind::InvalidInput));
    }
    Ok(())
}

#[test]
fn each_destination_requires_its_exact_scope() -> io::Result<()> {
    use RouteScope::{Loopback, Private, Public};

    assert_eq!(RouteScope::default(), Public);
    for (host, required) in [
        ("127.0.0.1", Loopback),
        ("::1", Loopback),
        ("10.2.3.4", Private),
        ("172.16.0.1", Private),
        ("172.31.255.1", Private),
        ("192.168.0.1", Private),
        ("fd00::1", Private),
        ("fdff:abcd::1", Private),
        ("172.32.0.1", Public),
        ("2606:4700:4700::1111", Public),
    ] {
        let ip = host.parse().map_err(io::Error::other)?;
        let target = SocketAddr::new(ip, 443);
        for scope in [Loopback, Private, Public] {
            for protocol in [Protocol::Tcp, Protocol::Udp] {
                assert_eq!(valid(target, &protocol, scope), scope == required, "{host}");
            }
            let connect = Protocol::Connect("service.test:443".into());
            assert_eq!(
                valid(target, &connect, scope),
                required == Public && scope == Public
            );
        }
        for port in [0, 53, 853, 5353, 5355] {
            assert!(!valid(SocketAddr::new(ip, port), &Protocol::Udp, required));
        }
    }
    Ok(())
}

#[test]
fn no_scope_accepts_special_addresses_or_aliases() -> io::Result<()> {
    for host in [
        "0.0.0.0",
        "100.65.0.1",
        "127.1.1.1",
        "169.254.169.254",
        "168.63.129.16",
        "192.31.196.1",
        "192.52.193.2",
        "192.175.48.1",
        "2620:4f:8000::1",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "fc00::1",
        "fd00:ec2::254",
        "fd20:ce::254",
        "fe80::1",
        "::ffff:192.0.2.10",
        "::ffff:127.0.0.1",
        "::ffff:10.1.2.3",
        "64:ff9b::1",
        "2002::1",
        "2001::1",
        "ff02::1",
    ] {
        let ip = host.parse().map_err(io::Error::other)?;
        for scope in [
            RouteScope::Public,
            RouteScope::Loopback,
            RouteScope::Private,
        ] {
            assert!(
                !valid(SocketAddr::new(ip, 443), &Protocol::Tcp, scope),
                "{host}"
            );
        }
    }
    for (host, scope) in [
        ("::1", RouteScope::Loopback),
        ("fd12::1", RouteScope::Private),
        ("2001:db8::1", RouteScope::Public),
    ] {
        let ip = host.parse().map_err(io::Error::other)?;
        for (flow, zone) in [(0, 1), (1, 0)] {
            let addr = std::net::SocketAddrV6::new(ip, 443, flow, zone);
            assert!(!valid(addr.into(), &Protocol::Tcp, scope));
        }
    }
    Ok(())
}

#[test]
fn connect_requires_the_exact_authority() -> io::Result<()> {
    let addr = "192.0.2.10:443".parse().map_err(io::Error::other)?;
    for name in [
        "localhost:443",
        "127.1:443",
        "127.0x1:443",
        "0177.0.0.1:443",
        "a.b:0443",
        "test.example:444",
        "user@a.b:443",
        "test..example:443",
        "*.example:443",
        "192.0.2.10:443",
    ] {
        assert!(!valid(
            addr,
            &Protocol::Connect(name.into()),
            RouteScope::Public
        ));
    }
    Ok(())
}

#[test]
fn host_peers_use_the_same_route_validation() -> io::Result<()> {
    let target: SocketAddr = "[::1]:4000".parse().map_err(io::Error::other)?;
    let peer = |scope| HostChannel::DatagramWithPeer { target, scope };
    let local = peer(RouteScope::Loopback);
    assert_eq!(
        host_peers(&[HostChannel::Stream, local, HostChannel::Datagram])?,
        [Route {
            target,
            protocol: Protocol::Udp,
            scope: RouteScope::Loopback,
            slots: 1,
        }]
    );
    assert!(host_peers(&[local, local]).is_err());
    assert!(host_peers(&[peer(RouteScope::Public)]).is_err());
    assert!(host_peers(&[peer(RouteScope::Private)]).is_err());
    Ok(())
}
