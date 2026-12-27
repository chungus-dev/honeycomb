use super::*;

#[test]
fn reject_ambiguous_or_unbounded_routes() -> io::Result<()> {
    let target = "192.0.2.10:443".parse().map_err(io::Error::other)?;
    let route = |protocol, slots| Route {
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
fn reject_local_aliases_and_bad_authorities() -> io::Result<()> {
    for host in [
        "0.0.0.0",
        "10.2.3.4",
        "100.65.0.1",
        "127.1.1.1",
        "172.16.0.1",
        "192.168.0.1",
        "169.254.169.254",
        "168.63.129.16",
        "192.31.196.1",
        "192.52.193.2",
        "192.175.48.1",
        "2620:4f:8000::1",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "fc00::1",
        "fe80::1",
        "::ffff:192.0.2.10",
        "64:ff9b::1",
        "2002::1",
        "2001::1",
        "ff02::1",
    ] {
        let ip = host.parse().map_err(io::Error::other)?;
        assert!(!valid(SocketAddr::new(ip, 443), &Protocol::Tcp), "{host}");
    }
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
        assert!(!valid(addr, &Protocol::Connect(name.into())));
    }
    assert!(valid(addr, &Protocol::Connect("service.test:443".into())));
    for port in [0, 53, 853, 5353, 5355] {
        assert!(!valid(SocketAddr::new(addr.ip(), port), &Protocol::Udp));
    }
    Ok(())
}
