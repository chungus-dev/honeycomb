mod local;

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::Duration;

use honeycomb_core::{ENDPOINTS_FILE, FileArea, Launch, Protocol, Route, RouteScope, StagedFile};
use windows_sys::Win32::System::Threading::TerminateProcess;

use super::network::expect_blocked;
use super::tree;
use super::{
    Sandbox, SandboxError, SandboxPolicy, SandboxSession, WindowsSandbox, WindowsSession, process,
};
use crate::ProcessPolicy;
use crate::fixtures::{self, isolated_sandbox, remove_empty_sandbox};

const TIMEOUT: Duration = Duration::from_secs(5);
const ECHO_TARGETS: [&str; 2] = ["192.0.2.10:41018", "[2001:db8:2::a]:41018"];

struct Fixture {
    image: PathBuf,
    helper: PathBuf,
    routes: Vec<Route>,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        let (server, target) = fixtures::server()?;
        let mut routes = vec![Route {
            scope: RouteScope::Public,
            target,
            protocol: Protocol::Connect(server),
            slots: 2,
        }];
        if env::var_os("HONEYCOMB_TEST_ECHO").is_some() {
            for addr in ECHO_TARGETS {
                for protocol in [Protocol::Tcp, Protocol::Udp] {
                    routes.push(Route {
                        scope: RouteScope::Public,
                        target: addr.parse().map_err(io::Error::other)?,
                        protocol,
                        slots: 1,
                    });
                }
            }
        }
        Self::with_routes(routes)
    }

    fn with_routes(routes: Vec<Route>) -> io::Result<Self> {
        Ok(Self {
            image: env::current_exe()?,
            helper: fixtures::helper()?,
            routes,
        })
    }

    fn file(&self) -> StagedFile<'_> {
        StagedFile {
            source: &self.image,
            destination: Path::new(process::probe::IMAGE),
            area: FileArea::Build,
        }
    }

    fn policy<'a>(&'a self, args: &'a [&'a str], files: &'a [StagedFile<'a>]) -> SandboxPolicy<'a> {
        SandboxPolicy::Restricted {
            executable: self.file().destination,
            arguments: args,
            files,
            max_bytes: 128 * 1024 * 1024,
            helper: &self.helper,
            routes: &self.routes,
        }
    }

    fn start(
        &self,
        sandbox: &WindowsSandbox,
        files: &[StagedFile<'_>],
    ) -> io::Result<WindowsSession> {
        let name = fixtures::test_name()?;
        let args = process::probe::arguments(&name);
        Launch::default()
            .start(sandbox, &self.policy(&args, files))
            .map_err(io::Error::other)
    }
}

pub(super) fn endpoints(build: &Path) -> io::Result<Vec<SocketAddr>> {
    fs::read_to_string(build.join(ENDPOINTS_FILE))?
        .lines()
        .map(|line| line.parse().map_err(io::Error::other))
        .collect()
}

pub(super) fn connect(addr: SocketAddr) -> io::Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&addr, TIMEOUT)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    Ok(stream)
}

fn proxy(addr: SocketAddr, name: &str, status: &str) -> io::Result<()> {
    let mut stream = connect(addr)?;
    write!(stream, "CONNECT {name} HTTP/1.1\r\nHost: {name}\r\n\r\n")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    assert!(line.starts_with(status), "{line}");
    Ok(())
}

fn check_direct_udp(target: SocketAddr, control: bool) -> io::Result<()> {
    let source = if target.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(source)?;
    if control {
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.send_to(b"control", target)?;
        let mut reply = [0; 16];
        let (n, addr) = socket.recv_from(&mut reply)?;
        assert_eq!(addr, target);
        assert_eq!(&reply[..n], b"control");
    } else {
        socket.set_read_timeout(Some(Duration::from_millis(300)))?;
        match socket.send_to(b"forbidden", target) {
            Ok(_) => assert!(matches!(
                socket.recv_from(&mut [0; 16]),
                Err(err) if matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)
            )),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => (),
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn echo(addr: SocketAddr, udp: bool) -> io::Result<()> {
    let data = if udp { b"udp-test" } else { b"tcp-test" };
    let mut response = [0; 8];
    if udp {
        let socket = UdpSocket::bind((addr.ip(), 0))?;
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.connect(addr)?;
        socket.send(data)?;
        assert_eq!(socket.recv(&mut response)?, data.len());
    } else {
        let mut stream = connect(addr)?;
        stream.write_all(data)?;
        stream.read_exact(&mut response)?;
    }
    assert_eq!(&response, data);
    Ok(())
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
fn explicit_routes_only() -> io::Result<()> {
    check_routes(ProcessPolicy::Single)
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
fn descendants_use_only_explicit_routes() -> io::Result<()> {
    if process::probe::is_child() && env::var_os(tree::ROLE).is_none() {
        assert!(tree::spawn("network")?.wait()?.success());
        return Ok(());
    }
    check_routes(ProcessPolicy::Tree { max_processes: 2 })
}

fn check_routes(policy: ProcessPolicy) -> io::Result<()> {
    if process::probe::is_child() {
        let addresses = endpoints(Path::new("."))?;
        let input = fs::read_to_string("../input/control")?;
        let (server, target) = input.split_once(' ').ok_or(io::ErrorKind::InvalidData)?;
        let target = target.parse().map_err(io::Error::other)?;
        expect_blocked(target)?;
        assert!(server.to_socket_addrs().is_err());
        if addresses.len() > 1 {
            assert!(
                "client-denied.honeycomb.test.:443"
                    .to_socket_addrs()
                    .is_err()
            );
            for target in ECHO_TARGETS {
                let target = target.parse().map_err(io::Error::other)?;
                expect_blocked(target)?;
                check_direct_udp(target, false)?;
            }
        }
        assert!(addresses.iter().all(|addr| addr.ip().is_loopback()));
        proxy(addresses[0], "denied.test:443", "HTTP/1.1 403 ")?;
        proxy(addresses[0], server, "HTTP/1.1 200 ")?;
        for (index, addr) in addresses.into_iter().skip(1).enumerate() {
            echo(addr, index % 2 == 1)?;
        }
        return fs::write("../data/checked", []);
    }
    let sandbox = isolated_sandbox()?.with_process_policy(policy)?;
    let fixture = Fixture::new()?;
    for route in &fixture.routes {
        if route.protocol == Protocol::Udp {
            check_direct_udp(route.target, true)?;
        }
    }
    let input = sandbox.home.with_extension("txt");
    let Protocol::Connect(server) = &fixture.routes[0].protocol else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    fs::write(&input, format!("{server} {}", fixture.routes[0].target))?;
    let files = [
        fixture.file(),
        StagedFile {
            source: &input,
            destination: Path::new("control"),
            area: FileArea::Input,
        },
    ];
    let mut session = fixture.start(&sandbox, &files)?;
    fs::remove_file(input)?;
    let reason = session.wait_for_exit(Duration::from_secs(30))?;
    assert!(
        matches!(reason, Some(crate::ExitReason::Exited(s)) if s.success()),
        "{reason:?}"
    );
    assert_eq!(session.endpoints()?, []);
    let checked = session.paths().writable_session.join("checked").is_file();
    let status = session.try_wait()?.ok_or(io::ErrorKind::TimedOut)?;
    assert!(status.success() && checked, "Probe exited with {status}");
    assert_eq!(session.try_wait()?, Some(status));
    session.stop()?;
    remove_empty_sandbox(sandbox)
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
fn helper_loss_revokes_client_without_polling() -> io::Result<()> {
    if process::probe::is_child() {
        return tree::idle_child();
    }
    let sandbox =
        isolated_sandbox()?.with_process_policy(ProcessPolicy::Tree { max_processes: 2 })?;
    let fixture = Fixture::new()?;
    let files = [fixture.file()];
    let start = || fixture.start(&sandbox, &files);
    let mut session = start()?;
    tree::wait_ready(&session)?;
    let child = tree::descendant(&session, "child")?;
    assert_eq!(session.network_state()?, crate::NetworkState::Online);
    assert_eq!(session.endpoints()?.len(), fixture.routes.len());
    assert_eq!(
        endpoints(session.paths().read_only_build)?,
        session.endpoints()?
    );
    let helper = &session.broker.as_ref().ok_or(io::ErrorKind::NotFound)?.peer;
    // SAFETY: This test exclusively controls the helper started for this session.
    crate::check(unsafe { TerminateProcess(helper.as_raw_handle(), 1) })?;
    assert!(process::exited(&session.process, process::STOP_TIMEOUT_MS)?);
    assert!(process::exited(&child, process::STOP_TIMEOUT_MS)?);
    assert_eq!(
        session.exit_reason()?,
        Some(crate::ExitReason::TransportLost)
    );
    assert_eq!(session.endpoints()?, []);
    assert!(session.try_wait().is_err());
    session.stop()?;
    let live = start()?;
    let client = live.process.try_clone()?;
    let peer = live
        .broker
        .as_ref()
        .ok_or(io::ErrorKind::NotFound)?
        .peer
        .try_clone()?;
    drop(live);
    assert!(process::exited(&client, 0)?);
    assert!(process::exited(&peer, 0)?);
    remove_empty_sandbox(sandbox)
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
fn cancelled_or_invalid_staging_releases_resources() -> io::Result<()> {
    let sandbox = isolated_sandbox()?;
    let fixture = Fixture::new()?;
    let empty = || -> io::Result<()> {
        assert!(
            fs::read_dir(sandbox.home.join("Sessions"))?
                .next()
                .is_none()
        );
        Ok(())
    };
    {
        let files = [fixture.file()];
        let policy = fixture.policy(&[], &files);
        drop(sandbox.prepare(&policy).map_err(io::Error::other)?);
        empty()?;
    }
    {
        let files = [
            fixture.file(),
            StagedFile {
                source: &fixture.image,
                destination: Path::new(".Honeycomb/shadow.dll"),
                area: FileArea::Build,
            },
        ];
        let policy = fixture.policy(&[], &files);
        assert!(matches!(
            sandbox.prepare(&policy),
            Err(SandboxError::Prepare(e)) if e.kind() == io::ErrorKind::AlreadyExists
        ));
        empty()?;
        let mut limited = fixture.policy(&[], &files[..1]);
        if let SandboxPolicy::Restricted { max_bytes, .. } = &mut limited {
            *max_bytes = fixture.image.metadata()?.len();
        }
        assert!(matches!(
            sandbox.prepare(&limited),
            Err(SandboxError::Prepare(e)) if e.kind() == io::ErrorKind::FileTooLarge
        ));
        empty()?;
    }
    remove_empty_sandbox(sandbox)
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
fn exceeding_connection_budget_revokes_the_client() -> io::Result<()> {
    if process::probe::is_child() {
        let addr = endpoints(Path::new("."))?[0];
        proxy(addr, "denied.test:443", "HTTP/1.1 403 ")?;
        let mut stream = connect(addr)?;
        stream.write_all(b"CONNECT denied.test:443 HTTP/1.1\r\nHost: denied.test:443\r\n\r\n")?;
        std::thread::sleep(Duration::from_secs(30));
        return Ok(());
    }
    let sandbox = isolated_sandbox()?.with_network_limits(crate::NetworkLimits {
        opens_per_second: 1,
        ..crate::NetworkLimits::default()
    })?;
    let fixture = Fixture::new()?;
    let mut session = fixture.start(&sandbox, &[fixture.file()])?;
    let control = session.control()?;
    assert!(process::exited(&session.process, process::STOP_TIMEOUT_MS)?);
    assert_eq!(
        control.exit_reason()?,
        Some(crate::ExitReason::NetworkLimit)
    );
    assert!(session.try_wait().is_err());
    session.stop()?;
    remove_empty_sandbox(sandbox)
}
