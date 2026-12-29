use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;
use std::{env, fs, io};

use honeycomb_core::{FileArea, Protocol, Route, RouteScope, SandboxSession, StagedFile};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

use super::{Fixture, TIMEOUT, check_direct_udp, echo, endpoints, expect_blocked};
use crate::{NetworkState, fixtures, process};

struct Server {
    tcp: TcpListener,
    udp: UdpSocket,
}

impl Server {
    async fn bind(ip: IpAddr) -> io::Result<Self> {
        Ok(Self {
            tcp: TcpListener::bind((ip, 0)).await?,
            udp: UdpSocket::bind((ip, 0)).await?,
        })
    }

    async fn reply(&self) -> io::Result<()> {
        let (mut stream, _) = self.tcp.accept().await?;
        let mut data = [0; 8];
        stream.read_exact(&mut data).await?;
        assert_eq!(&data, b"tcp-test");
        stream.write_all(&data).await?;
        let (n, peer) = self.udp.recv_from(&mut data).await?;
        assert_eq!(&data[..n], b"udp-test");
        self.udp.send_to(&data, peer).await?;
        Ok(())
    }
}

fn probe() -> io::Result<()> {
    let local = endpoints(Path::new("."))?;
    let targets = fs::read_to_string("../input/targets")?;
    for (index, address) in local.iter().enumerate() {
        echo(*address, index % 2 == 1)?;
    }
    for line in targets.lines() {
        let (tcp, udp) = line.split_once(' ').ok_or(io::ErrorKind::InvalidData)?;
        expect_blocked(tcp.parse().map_err(io::Error::other)?)?;
        check_direct_udp(udp.parse().map_err(io::Error::other)?, false)?;
    }
    fs::write("../data/checked", [])
}

#[tokio::test]
#[ignore = "requires HONEYCOMB_TEST_HELPER"]
async fn local_routes_only_reach_the_selected_services_through_the_broker() -> io::Result<()> {
    if process::probe::is_child() {
        return probe();
    }
    let servers = [
        Server::bind(Ipv4Addr::LOCALHOST.into()).await?,
        Server::bind(Ipv6Addr::LOCALHOST.into()).await?,
    ];
    let blocked = Server::bind(Ipv4Addr::LOCALHOST.into()).await?;
    let mut routes = Vec::new();
    let mut targets = Vec::new();
    let mut add = |tcp, udp, scope| {
        targets.push(format!("{tcp} {udp}"));
        for (target, protocol) in [(tcp, Protocol::Tcp), (udp, Protocol::Udp)] {
            routes.push(Route {
                target,
                protocol,
                scope,
                slots: 1,
            });
        }
    };
    for server in &servers {
        add(
            server.tcp.local_addr()?,
            server.udp.local_addr()?,
            RouteScope::Loopback,
        );
    }
    if let Ok(list) = env::var("HONEYCOMB_TEST_PRIVATE_ECHO") {
        for addr in list.split_whitespace() {
            let target: SocketAddr = addr.parse().map_err(io::Error::other)?;
            check_direct_udp(target, true)?;
            add(target, target, RouteScope::Private);
        }
    }
    targets.push(format!(
        "{} {}",
        blocked.tcp.local_addr()?,
        blocked.udp.local_addr()?
    ));
    let sandbox = fixtures::isolated_sandbox()?;
    let fixture = Fixture::with_routes(routes)?;
    let input = sandbox.home.with_extension("txt");
    fs::write(&input, targets.join("\n"))?;
    let files = [
        fixture.file(),
        StagedFile {
            source: &input,
            destination: Path::new("targets"),
            area: FileArea::Input,
        },
    ];
    let mut session = fixture.start(&sandbox, &files)?;
    fs::remove_file(input)?;
    assert_eq!(session.endpoints()?.len(), fixture.routes.len());
    let control = session.control()?;
    for server in &servers {
        tokio::time::timeout(TIMEOUT, server.reply()).await??;
    }
    let status = session.wait_for_exit(Duration::from_secs(30))?;
    assert!(
        matches!(status, Some(crate::ExitReason::Exited(s)) if s.success()),
        "{status:?}"
    );
    assert!(session.paths().writable_session.join("checked").is_file());
    for server in servers.into_iter().chain([blocked]) {
        assert!(
            matches!(server.udp.into_std()?.recv_from(&mut [0; 16]), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
        );
        assert!(
            matches!(server.tcp.into_std()?.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
        );
    }
    session.stop()?;
    assert_eq!(control.network_state()?, NetworkState::Stopped);
    fixtures::remove_empty_sandbox(sandbox)
}
