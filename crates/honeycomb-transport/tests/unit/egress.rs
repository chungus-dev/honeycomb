use super::*;

#[test]
fn disconnected_interface_invalidates_an_existing_route() -> io::Result<()> {
    use windows_sys::Win32::NetworkManagement::Ndis::{
        IfOperStatusDown, MediaConnectStateConnected, NET_IF_ADMIN_STATUS_DOWN,
    };
    let active = MIB_IF_ROW2 {
        AdminStatus: NET_IF_ADMIN_STATUS_UP,
        OperStatus: IfOperStatusUp,
        MediaConnectState: MediaConnectStateConnected,
        ..Default::default()
    };
    check_interface(&active)?;
    for interface in [
        MIB_IF_ROW2 {
            AdminStatus: NET_IF_ADMIN_STATUS_DOWN,
            ..active
        },
        MIB_IF_ROW2 {
            OperStatus: IfOperStatusDown,
            ..active
        },
        MIB_IF_ROW2 {
            MediaConnectState: MediaConnectStateDisconnected,
            ..active
        },
    ] {
        assert!(matches!(
            check_interface(&interface),
            Err(err) if err.kind() == io::ErrorKind::NetworkDown
        ));
    }
    Ok(())
}

#[test]
fn route_changes_invalidate_the_original_path() -> io::Result<()> {
    let first = Egress {
        scope: RouteScope::Private,
        route_prefix: 32,
        on_link_prefix: Some(24),
        index: 4,
        luid: 7,
        source: [10, 0, 0, 2].into(),
        gateway: Ipv4Addr::UNSPECIFIED.into(),
    };
    let network = crate::network::Network::new();
    let state = network.subscribe();
    for other in [
        Egress { index: 5, ..first },
        Egress {
            route_prefix: 24,
            ..first
        },
        Egress {
            on_link_prefix: Some(16),
            ..first
        },
        Egress { luid: 8, ..first },
        Egress {
            source: [10, 0, 0, 3].into(),
            ..first
        },
        Egress {
            gateway: [10, 0, 0, 4].into(),
            ..first
        },
    ] {
        network.refresh(std::iter::once(first.require_same(other)))?;
        assert!(!*state.borrow());
        network.refresh(std::iter::once(first.require_same(first)))?;
        assert!(*state.borrow());
    }
    Ok(())
}

#[test]
fn only_missing_routes_are_treated_as_offline() {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER};

    for code in [
        ERROR_FILE_NOT_FOUND,
        ERROR_NOT_FOUND,
        ERROR_NETWORK_UNREACHABLE,
    ] {
        assert!(matches!(check_route(code), Err(e) if e.kind() == io::ErrorKind::NetworkDown));
    }
    for code in [ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER] {
        assert!(
            matches!(check_route(code), Err(e) if e.raw_os_error() == Some(code.cast_signed()))
        );
    }
}

#[test]
fn subnet_boundaries_depend_on_the_prefix() {
    for octet in [128, 255] {
        let ip = [192, 168, 0, octet].into();
        assert!(!unicast_v4(ip, 25));
        assert!(unicast_v4(ip, 23));
        assert!(unicast_v4(ip, 31));
        assert!(!unicast_v4(ip, 255));
    }
}
