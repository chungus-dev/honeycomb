mod external;
mod inbound;

use std::fmt::Write;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::time::Duration;

use honeycomb_core::SandboxSession;

use crate::process;

const TIMEOUT: Duration = Duration::from_secs(2);

struct Endpoint {
    tcp: TcpListener,
    udp: UdpSocket,
}

impl Endpoint {
    fn bind(ip: IpAddr) -> io::Result<Self> {
        let tcp = TcpListener::bind((ip, 0))?;
        let udp = UdpSocket::bind((ip, 0))?;
        tcp.set_nonblocking(true)?;
        udp.set_read_timeout(Some(TIMEOUT))?;
        Ok(Self { tcp, udp })
    }

    fn control(&self) -> io::Result<()> {
        let stream = TcpStream::connect_timeout(&self.tcp.local_addr()?, TIMEOUT)?;
        let (_, peer) = self.tcp.accept()?;
        assert_eq!(peer, stream.local_addr()?);

        let address = self.udp.local_addr()?;
        let sender = UdpSocket::bind((address.ip(), 0))?;
        sender.send_to(b"ok", address)?;
        let mut data = [0; 2];
        let (length, source) = self.udp.recv_from(&mut data)?;
        assert_eq!(source, sender.local_addr()?);
        assert_eq!(&data[..length], b"ok");
        Ok(())
    }

    fn verify_isolation(&self) -> io::Result<()> {
        assert!(matches!(self.tcp.accept(), Err(err) if err.kind() == io::ErrorKind::WouldBlock));
        // A successful UDP send only confirms local enqueue. A delivered probe
        // would precede or follow the control datagram on the receiving socket.
        self.control()?;
        self.udp.set_nonblocking(true)?;
        assert!(matches!(
            self.udp.recv_from(&mut [0; 1]),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock
        ));
        Ok(())
    }
}

pub(super) fn expect_blocked(tcp: SocketAddr) -> io::Result<()> {
    match TcpStream::connect_timeout(&tcp, TIMEOUT) {
        Ok(_) => panic!("Unexpected connection to {tcp}"),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::TimedOut
            ) =>
        {
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn attempt_connections() -> io::Result<()> {
    let addresses = fs::read_to_string("endpoints")?;
    assert_ne!(addresses, "");
    for line in addresses.lines() {
        let (tcp, udp) = line.split_once(' ').ok_or(io::ErrorKind::InvalidData)?;
        let tcp: SocketAddr = tcp.parse().map_err(io::Error::other)?;
        let udp: SocketAddr = udp.parse().map_err(io::Error::other)?;

        expect_blocked(tcp)?;
        let result = UdpSocket::bind((udp.ip(), 0)).and_then(|socket| socket.send_to(b"x", udp));
        match result {
            Ok(sent) => assert_eq!(sent, 1),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => (),
            Err(err) => return Err(err),
        }
    }
    fs::write("../data/checked", [])
}

#[test]
fn offline_blocks_local_connections() -> io::Result<()> {
    if process::probe::is_child() {
        return attempt_connections();
    }

    // Select the local interface by route lookup only. All traffic stays on this machine.
    let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    route.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
    let local = route.local_addr()?.ip();
    assert!(!local.is_loopback() && !local.is_unspecified());
    let endpoints = [
        Endpoint::bind(Ipv4Addr::LOCALHOST.into())?,
        Endpoint::bind(Ipv6Addr::LOCALHOST.into())?,
        Endpoint::bind(local)?,
    ];
    let mut targets = String::new();
    for endpoint in &endpoints {
        endpoint.control()?;
        writeln!(
            targets,
            "{} {}",
            endpoint.tcp.local_addr()?,
            endpoint.udp.local_addr()?
        )
        .map_err(io::Error::other)?;
    }

    let client = super::current_test()?;
    fs::write(
        client.session.paths().read_only_build.join("endpoints"),
        &targets,
    )?;
    super::run_probe(client)?;
    for endpoint in endpoints {
        endpoint.verify_isolation()?;
    }
    Ok(())
}
