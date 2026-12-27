use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::time::Instant;

use honeycomb_core::SandboxSession;

use super::{Endpoint, TIMEOUT, expect_blocked};
use crate::process;

fn receive(ip: IpAddr) -> io::Result<()> {
    let endpoint = Endpoint::bind(ip)?;
    let ports = format!(
        "{} {}",
        endpoint.tcp.local_addr()?.port(),
        endpoint.udp.local_addr()?.port()
    );
    fs::write("../data/ports", ports)?;
    fs::create_dir("../data/ready")?;

    let deadline = Instant::now() + TIMEOUT * 3;
    while !Path::new("sent").try_exists()? {
        assert!(Instant::now() < deadline, "Host did not finish sending");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(matches!(endpoint.tcp.accept(), Err(err) if err.kind() == io::ErrorKind::WouldBlock));
    assert!(matches!(
        endpoint.udp.recv_from(&mut [0; 1]),
        Err(err) if err.kind() == io::ErrorKind::TimedOut
    ));
    fs::write("../data/checked", [])
}

fn check_inbound(ip: IpAddr) -> io::Result<()> {
    if process::probe::is_child() {
        return receive(ip);
    }

    let control = Endpoint::bind(ip)?;
    control.control()?;
    let session = super::super::current_test()?
        .start()
        .map_err(io::Error::other)?;
    let paths = session.paths();
    let ready = paths.writable_session.join("ready");
    let deadline = Instant::now() + TIMEOUT * 3;
    while !ready.try_exists()? {
        assert!(
            !process::exited(&session.process, 10)?,
            "Client exited before binding"
        );
        assert!(Instant::now() < deadline, "Client did not bind");
    }

    let ports = fs::read_to_string(paths.writable_session.join("ports"))?;
    let (tcp, udp) = ports.split_once(' ').ok_or(io::ErrorKind::InvalidData)?;
    let address = |port: &str| -> io::Result<SocketAddr> {
        Ok(SocketAddr::new(ip, port.parse().map_err(io::Error::other)?))
    };
    let sender = UdpSocket::bind((ip, 0))?;
    assert_eq!(sender.send_to(b"x", address(udp)?)?, 1);
    expect_blocked(address(tcp)?)?;
    fs::create_dir(paths.read_only_build.join("sent"))?;
    super::super::finish_probe(session)?;
    control.control()
}

#[test]
fn offline_blocks_inbound_loopback_v4() -> io::Result<()> {
    check_inbound(Ipv4Addr::LOCALHOST.into())
}

#[test]
fn offline_blocks_inbound_loopback_v6() -> io::Result<()> {
    check_inbound(Ipv6Addr::LOCALHOST.into())
}
