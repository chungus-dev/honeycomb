use honeycomb_core::RouteScope;

use super::*;

fn mixed_routes() -> io::Result<[Route; 3]> {
    Ok([
        Route {
            scope: RouteScope::Public,
            target: "192.0.2.1:443".parse().map_err(io::Error::other)?,
            protocol: Protocol::Connect("origin.test:443".into()),
            slots: 2,
        },
        Route {
            scope: RouteScope::Loopback,
            target: "127.0.0.1:4000".parse().map_err(io::Error::other)?,
            protocol: Protocol::Udp,
            slots: 1,
        },
        Route {
            scope: RouteScope::Private,
            target: "[fd12::1]:4000".parse().map_err(io::Error::other)?,
            protocol: Protocol::Tcp,
            slots: 1,
        },
    ])
}

#[test]
fn handoff_preserves_route_order_and_keeps_targets_private() -> io::Result<()> {
    let routes = mixed_routes()?;
    for invalid in [
        &[8, 12, 16][..],
        &[8, 12, 16, 20, 24],
        &[8, 12, 16, 4],
        &[8, 12, 0, 20],
    ] {
        assert!(encode(4, &Layout::routes(&routes)?, invalid).is_err());
    }
    let data = encode(4, &Layout::routes(&routes)?, &[8, 12, 16, 20])?;
    assert_eq!(data, b"Honeycomb/1\n4\n4 connect 8 12\n4 udp 16\n6 tcp 20");
    let (control, listeners) = read(data.as_slice())?;
    assert_eq!(control, 4);
    assert_eq!(
        listeners,
        [
            Listener::Tcp {
                ip: Ipv4Addr::LOCALHOST.into(),
                proxy: true,
                pipes: vec![8, 12]
            },
            Listener::Udp {
                ip: Ipv4Addr::LOCALHOST.into(),
                pipe: 16
            },
            Listener::Tcp {
                ip: Ipv6Addr::LOCALHOST.into(),
                proxy: false,
                pipes: vec![20]
            },
        ]
    );
    Ok(())
}

#[test]
fn handoff_rejects_duplicate_handles_and_invalid_channels() -> io::Result<()> {
    for spec in [
        "Honeycomb/0\n1\n4 tcp 2",
        "Honeycomb/1\n1",
        "Honeycomb/1\n0\n4 tcp 2",
        "Honeycomb/1\n1\n4 tcp 1",
        "Honeycomb/1\n+1\n4 tcp 2",
        "Honeycomb/1\n1\n4 tcp 02",
        "Honeycomb/1\n1\n4 tcp 2\n6 udp 2",
        "Honeycomb/1\n1\n4 udp 2 3",
        "Honeycomb/1\n1\n4 connect",
        "Honeycomb/1\n1\n5 tcp 2",
        "Honeycomb/1\n1\n4 other 2",
    ] {
        assert!(
            matches!(read(spec.as_bytes()), Err(e) if e.kind() == io::ErrorKind::InvalidData),
            "{spec}"
        );
    }
    let pipes: Vec<_> = (1..=MAX_SLOTS).collect();
    let routes = [Route {
        scope: RouteScope::Public,
        target: "192.0.2.1:443".parse().map_err(io::Error::other)?,
        protocol: Protocol::Tcp,
        slots: MAX_SLOTS,
    }];
    let mut data = encode(usize::MAX - 1, &Layout::routes(&routes)?, &pipes)?;
    read(data.as_slice())?;
    data.extend_from_slice(b" 100");
    assert!(read(data.as_slice()).is_err());
    Ok(())
}

#[tokio::test]
async fn reply_binds_ports_to_the_expected_family_and_protocol() -> io::Result<()> {
    let mut routes = mixed_routes()?;
    let bytes = encode_ports(&[0x1234; 3])?;
    assert_eq!(bytes, b"Honeycomb/1\x12\x34\x12\x34\x12\x34");
    let endpoints = read_endpoints(&mut bytes.as_slice(), &Layout::routes(&routes)?).await?;
    let v4 = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0x1234);
    let v6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 0x1234);
    assert_eq!(endpoints, [v4, v4, v6]);

    routes[1].protocol = Protocol::Tcp;
    let conflict = read_endpoints(&mut bytes.as_slice(), &Layout::routes(&routes)?).await;
    assert!(matches!(conflict, Err(e) if e.kind() == io::ErrorKind::InvalidData));
    for mut bad in [
        &b"Honeycomb/0\x12\x34"[..],
        &b"Honeycomb/1\x12"[..],
        &b"Honeycomb/1\x00\x00"[..],
    ] {
        assert!(
            read_endpoints(&mut bad, &Layout::routes(&routes[..1])?)
                .await
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn host_peer_is_invisible_to_the_helper() -> io::Result<()> {
    let peer = HostChannel::DatagramWithPeer {
        target: "[fdab::1]:4000".parse().map_err(io::Error::other)?,
        scope: RouteScope::Private,
    };
    assert_eq!(
        encode(4, &Layout::host(&[HostChannel::Datagram])?, &[8])?,
        encode(4, &Layout::host(&[peer])?, &[8])?
    );
    Ok(())
}

#[test]
fn proxy_reserves_one_listener_and_shares_the_slot_limit() -> io::Result<()> {
    let host = [HostChannel::Stream];
    let routes = mixed_routes()?;
    let layout = Layout::combined(&host, &routes, 2)?;
    let spec = encode(1, &layout, &[2, 3, 4, 5, 6, 7, 8])?;
    let (_, listeners) = read(spec.as_slice())?;
    assert_eq!(listeners.len(), 5);
    assert_eq!(listeners[4], Listener::Proxy { pipes: vec![7, 8] });
    assert!(Layout::combined(&[], &[], 0).is_err());
    assert!(Layout::combined(&host, &routes, MAX_SLOTS - 4).is_err());
    assert!(Layout::combined(&host, &routes, MAX_SLOTS - 5).is_ok());
    Ok(())
}
