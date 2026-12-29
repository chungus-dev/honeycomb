use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;
use std::{env, fs};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

use super::restricted::{connect, endpoints};
use super::tree;
use crate::{
    ConnectProxyPolicy, FileArea, HostChannel, Launch, LaunchArgument, ProcessPolicy, Protocol,
    Route, RouteScope, Sandbox, SandboxPolicy, StagedFile, WindowsSandbox, WindowsSession,
    fixtures, process,
};

fn start(
    sandbox: &WindowsSandbox,
    arguments: &[LaunchArgument<'_>],
    channels: &[HostChannel],
    routes: &[Route],
    proxy: ConnectProxyPolicy,
) -> io::Result<WindowsSession> {
    let source = env::current_exe()?;
    let helper = fixtures::helper()?;
    let executable = Path::new(process::probe::IMAGE);
    let policy = SandboxPolicy::Network {
        executable,
        arguments,
        files: &[StagedFile {
            source: &source,
            destination: executable,
            area: FileArea::Build,
        }],
        max_bytes: source.metadata()?.len() + helper.metadata()?.len(),
        helper: &helper,
        channels,
        routes,
        proxy: Some(proxy),
    };
    drop(sandbox.prepare(&policy).map_err(io::Error::other)?);
    assert!(
        fs::read_dir(sandbox.home.join("Sessions"))?
            .next()
            .is_none()
    );
    Launch::default()
        .start(sandbox, &policy)
        .map_err(io::Error::other)
}

fn request(addr: SocketAddr, authority: &str) -> io::Result<TcpStream> {
    let mut socket = connect(addr)?;
    write!(
        socket,
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n"
    )?;
    Ok(socket)
}

fn response(socket: TcpStream, status: u16) -> io::Result<BufReader<TcpStream>> {
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    assert!(line.starts_with(&format!("HTTP/1.1 {status} ")), "{line}");
    while line != "\r\n" {
        line.clear();
        assert_ne!(reader.read_line(&mut line)?, 0);
    }
    Ok(reader)
}

fn client() -> io::Result<()> {
    let [host, fixed, proxy]: [SocketAddr; 3] = endpoints(Path::new("."))?
        .try_into()
        .map_err(|_| io::ErrorKind::InvalidData)?;
    assert_eq!(env::args().next_back(), Some(format!("http://{proxy}/")));
    let mut control = BufReader::new(connect(host)?);
    let mut line = String::new();
    control.read_line(&mut line)?;
    drop(response(request(fixed, line.trim_end())?, 200)?);

    loop {
        line.clear();
        if control.read_line(&mut line)? == 0 {
            return fs::write("../data/checked", []);
        }
        let authority = line.trim_end();
        let first = request(proxy, authority)?;
        let second = request(proxy, authority)?;
        control.get_mut().write_all(&[2])?;
        drop(response(first, 200)?);
        drop(response(second, 200)?);
        let mut active = response(request(proxy, authority)?, 200)?;
        if authority.starts_with("echo.") {
            active.get_mut().write_all(b"tcp-test")?;
            let mut reply = [0; 8];
            active.read_exact(&mut reply)?;
            assert_eq!(&reply, b"tcp-test");
        }
        control.get_mut().write_all(&[3])?;
        control.read_exact(&mut [0])?;
        let closed = active.read(&mut [0]).map_err(|error| error.kind());
        assert!(
            matches!(
                closed,
                Ok(0) | Err(io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted)
            ),
            "{closed:?}"
        );
        drop(response(request(proxy, authority)?, 403)?);
    }
}

#[tokio::test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
async fn descendants_use_only_live_connect_grants() -> io::Result<()> {
    if process::probe::is_child() {
        if env::var_os(tree::ROLE).is_some() {
            return client();
        }
        assert!(tree::spawn("proxy")?.wait()?.success());
        return Ok(());
    }

    let sandbox = fixtures::isolated_sandbox()?
        .with_process_policy(ProcessPolicy::Tree { max_processes: 2 })?;
    let (server, target) = fixtures::server()?;
    let name = fixtures::test_name()?;
    let mut arguments = process::probe::arguments(&name)
        .map(LaunchArgument::Literal)
        .to_vec();
    // libtest accepts a value after --skip without changing the exact test selection.
    arguments.push(LaunchArgument::Literal("--skip"));
    arguments.push(LaunchArgument::Endpoint {
        index: 2,
        prefix: "http://",
        suffix: "/",
    });
    let mut session = start(
        &sandbox,
        &arguments,
        &[HostChannel::Stream],
        &[Route {
            target,
            scope: RouteScope::Public,
            protocol: Protocol::Connect(server.clone()),
            slots: 1,
        }],
        ConnectProxyPolicy {
            max_connections: 2,
            max_pending: 2,
            ..Default::default()
        },
    )?;
    let mut proxy = session.connect_proxy()?;
    assert!(session.connect_proxy().is_err());
    let local = SocketAddr::from((Ipv4Addr::LOCALHOST, target.port()));
    assert!(
        matches!(proxy.grant(&server, local), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
    );
    let mut control = session.host_stream(0)?;
    let (host, targets) = if env::var_os("HONEYCOMB_TEST_ECHO").is_some() {
        (
            "echo.test",
            vec![
                "192.0.2.10:41018".parse().map_err(io::Error::other)?,
                "[2001:db8:2::a]:41018".parse().map_err(io::Error::other)?,
            ],
        )
    } else {
        ("dynamic.test", vec![target])
    };

    timeout(Duration::from_secs(30), async {
        control.write_all(format!("{server}\n").as_bytes()).await?;
        for address in targets {
            let authority = format!("{host}:{}", address.port());
            control
                .write_all(format!("{authority}\n").as_bytes())
                .await?;
            assert_eq!(control.read_u8().await?, 2);
            let request = proxy
                .next_request()
                .await
                .ok_or(io::ErrorKind::BrokenPipe)?;
            assert_eq!(request.authority(), authority);
            request.allow(address)?;
            tokio::select! {
                biased;
                _ = proxy.next_request() => panic!("Expected a single approval for {authority}"),
                opened = control.read_u8() => assert_eq!(opened?, 3),
            }
            assert!(proxy.revoke(&authority)?);
            control.write_u8(1).await?;
            let retry = proxy
                .next_request()
                .await
                .ok_or(io::ErrorKind::BrokenPipe)?;
            assert_eq!(retry.authority(), authority);
            retry.deny()?;
        }
        control.shutdown().await?;
        assert!(proxy.next_request().await.is_none());
        Ok::<_, io::Error>(())
    })
    .await??;
    assert!(
        matches!(proxy.grant(&server, target), Err(e) if e.kind() == io::ErrorKind::BrokenPipe)
    );
    super::finish_probe(session)?;
    fixtures::remove_empty_sandbox(sandbox)
}

#[tokio::test]
#[ignore = "requires HONEYCOMB_TEST_HELPER"]
async fn single_slot_survives_expiry_and_controller_shutdown() -> io::Result<()> {
    if process::probe::is_child() {
        let [proxy]: [SocketAddr; 1] = endpoints(Path::new("."))?
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidData)?;
        for authority in [
            "localhost:80",
            "wait.test:443",
            "drop.test:443",
            "closed.test:443",
        ] {
            drop(response(request(proxy, authority)?, 403)?);
        }
        return fs::write("../data/checked", []);
    }
    let sandbox = fixtures::isolated_sandbox()?;
    let name = fixtures::test_name()?;
    let mut session = start(
        &sandbox,
        &process::probe::arguments(&name).map(LaunchArgument::Literal),
        &[],
        &[],
        ConnectProxyPolicy {
            max_connections: 1,
            max_pending: 1,
            decision_timeout: Duration::from_secs(1),
            ..Default::default()
        },
    )?;
    let mut proxy = session.connect_proxy()?;
    let expired = proxy
        .next_request()
        .await
        .ok_or(io::ErrorKind::BrokenPipe)?;
    assert_eq!(expired.authority(), "wait.test:443");
    let pending = timeout(Duration::from_secs(4), proxy.next_request())
        .await?
        .ok_or(io::ErrorKind::BrokenPipe)?;
    assert_eq!(pending.authority(), "drop.test:443");
    assert!(expired.deny().is_err());
    drop(proxy);
    assert!(pending.deny().is_err());
    super::finish_probe(session)?;
    fixtures::remove_empty_sandbox(sandbox)
}
