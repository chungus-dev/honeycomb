use std::fs;
use std::io;
use std::net::{TcpStream, ToSocketAddrs};

use honeycomb_core::SandboxSession;
use windows_sys::Win32::Networking::WinSock::{WSAEACCES, WSAHOST_NOT_FOUND};

use super::super::{current_test, run_probe};
use super::{TIMEOUT, expect_blocked};
use crate::process;

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER=hostname:port"]
fn offline_blocks_external_tcp_and_name_resolution() -> io::Result<()> {
    if process::probe::is_child() {
        let address = fs::read_to_string("address")?
            .parse()
            .map_err(io::Error::other)?;
        expect_blocked(address)?;
        let server = fs::read_to_string("server")?;
        let error = server
            .to_socket_addrs()
            .err()
            .ok_or_else(|| io::Error::other("Client resolved the test server"))?;
        assert!(
            matches!(error.raw_os_error(), Some(WSAEACCES | WSAHOST_NOT_FOUND)),
            "{error}"
        );
        return fs::write("../data/checked", []);
    }

    let (server, address) = crate::fixtures::server()?;
    TcpStream::connect_timeout(&address, TIMEOUT)?;

    let client = current_test()?;
    let build = client.session.paths().read_only_build;
    fs::write(build.join("address"), address.to_string())?;
    fs::write(build.join("server"), &server)?;
    run_probe(client)?;

    assert!(server.to_socket_addrs()?.next().is_some());
    TcpStream::connect_timeout(&address, TIMEOUT)?;
    Ok(())
}
