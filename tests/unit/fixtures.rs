use std::env;
use std::fs;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;

use crate::{WindowsSandbox, profile};

pub(crate) fn temp_home(id: u128) -> PathBuf {
    env::temp_dir().join(format!("Honeycomb-{id:032x}"))
}

pub(crate) fn new_home() -> io::Result<PathBuf> {
    Ok(temp_home(profile::new_id()?))
}

pub(crate) fn test_name() -> io::Result<String> {
    std::thread::current()
        .name()
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("Missing test name"))
}

pub(crate) fn isolated_sandbox() -> io::Result<WindowsSandbox> {
    let mut sandbox = WindowsSandbox::new("tests", crate::DesktopMode::Shared)?;
    sandbox.home = new_home()?;
    Ok(sandbox)
}

pub(crate) fn remove_empty_sandbox(sandbox: WindowsSandbox) -> io::Result<()> {
    fs::remove_dir(sandbox.home.join("Sessions"))?;
    fs::remove_dir(sandbox.home)
}

pub(crate) fn server() -> io::Result<(String, SocketAddr)> {
    let server = env::var("HONEYCOMB_TEST_SERVER").map_err(io::Error::other)?;
    let address = server
        .to_socket_addrs()?
        .find(SocketAddr::is_ipv4)
        .ok_or_else(|| io::Error::other("No IPv4 address for test server"))?;
    assert!(!address.ip().is_loopback() && !address.ip().is_unspecified());
    Ok((server, address))
}

pub(crate) fn helper() -> io::Result<PathBuf> {
    env::var_os("HONEYCOMB_TEST_HELPER")
        .map(PathBuf::from)
        .ok_or_else(|| io::ErrorKind::NotFound.into())
}
