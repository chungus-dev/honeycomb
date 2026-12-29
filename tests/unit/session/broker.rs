use honeycomb_core::{Protocol, Route, RouteScope, SandboxError, SandboxSession};

use super::super::SuspendedClient;
use super::*;

struct Fixture {
    owner: crate::WindowsSandbox,
    helper: PathBuf,
    target: SocketAddr,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        Ok(Self {
            owner: crate::session::tests::sandbox()?,
            helper: crate::fixtures::helper()?,
            target: crate::fixtures::server()?.1,
        })
    }

    fn prepare(
        &self,
        command: impl FnOnce(&crate::files::Files) -> io::Result<process::Command>,
    ) -> io::Result<(SuspendedClient, Prepared)> {
        let policy = Policy::with_limits(
            &[Route {
                scope: RouteScope::Public,
                target: self.target,
                protocol: Protocol::Tcp,
                slots: 1,
            }],
            self.owner.rates,
        )?;
        let client = self
            .owner
            .suspend(|files| {
                stage(
                    files,
                    &self.helper,
                    self.helper.metadata()?.len(),
                    self.owner.disk,
                )?;
                command(files)
            })
            .map_err(io::Error::other)?;
        let transport = Prepared::new(
            &client.session.files,
            &client.sid,
            client.limits,
            policy,
            &self.owner.local_data,
        )?;
        Ok((client, transport))
    }
}

fn prepared() -> io::Result<(SuspendedClient, Prepared)> {
    Fixture::new()?.prepare(|_| process::Command::new(&process::probe::path()?))
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
fn changed_helper_limits_prevent_client_start() -> io::Result<()> {
    let (mut client, transport) = prepared()?;
    let peer = transport.helper.process.try_clone()?;
    let process = client.session.process.try_clone()?;
    let job = transport
        .helper
        .job
        .as_ref()
        .ok_or(io::ErrorKind::NotFound)?;
    crate::session::tests::disable_cpu_limit(job)?;
    client.transport = Some(transport);
    let Err(SandboxError::Start(error)) = client.start() else {
        panic!("Expected a transport startup failure");
    };
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(process::exited(&process, 0)?);
    assert!(process::exited(&peer, 0)?);
    Ok(())
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
fn expired_startup_releases_both_jobs() -> io::Result<()> {
    let (mut client, transport) = prepared()?;
    let helper = transport.helper.process.try_clone()?;
    let build = transport.build.clone();
    let error = transport
        .start_until(&mut client.session, client.sid, Instant::now())
        .err()
        .ok_or(io::ErrorKind::InvalidData)?;
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(client.session.broker.is_none());
    assert!(client.session.job.is_none());
    assert!(process::exited(&helper, 0)?);
    // The launcher waits for the client after the broker releases both jobs.
    client.session.stop()?;
    assert!(process::exited(&client.session.process, 0)?);
    assert!(!build.try_exists()?);
    Ok(())
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
fn incompatible_helper_cannot_resume_client() -> io::Result<()> {
    let (mut client, transport) = prepared()?;
    let path = transport
        .build
        .join(helper::DIRECTORY)
        .join(bootstrap::FILE_NAME);
    fs::write(&path, "Honeycomb/unsupported")?;
    process::resume(&transport.helper.thread)?;
    let status = process::wait_status(&transport.helper.process, process::STOP_TIMEOUT_MS)?
        .ok_or(io::ErrorKind::TimedOut)?;
    assert!(!status.success());
    fs::remove_file(path)?;
    let process = client.session.process.try_clone()?;
    let build = transport.build.clone();
    client.transport = Some(transport);
    assert!(matches!(client.start(), Err(SandboxError::Start(_))));
    assert!(process::exited(&process, 0)?);
    assert!(!build.try_exists()?);
    Ok(())
}

#[test]
#[ignore = "requires HONEYCOMB_TEST_SERVER and HONEYCOMB_TEST_HELPER"]
fn failed_checks_and_stalls_revoke_only_their_own_jobs() -> io::Result<()> {
    use windows_sys::Win32::System::Services::{SERVICE_RUNNING, SERVICE_STOPPED};
    if process::probe::is_child() {
        thread::sleep(Duration::from_secs(60));
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let start = |check| -> io::Result<WindowsSession> {
        let (mut client, mut transport) = fixture.prepare(process::probe::stage)?;
        transport.on_check = check;
        client.transport = Some(transport);
        client.start().map_err(io::Error::other)
    };
    let mut healthy = start(None)?;
    let mut stalled = start(Some(|| {
        thread::sleep(watchdog::GRACE + Duration::from_secs(2));
        Ok(())
    }))?;
    let tests: [fn() -> io::Result<()>; 3] = [
        || network::require_services(|_| Ok(SERVICE_STOPPED)),
        || {
            let mut replies = [SERVICE_RUNNING, SERVICE_STOPPED].into_iter();
            network::require_services(|_| {
                replies
                    .next()
                    .ok_or_else(|| io::ErrorKind::InvalidData.into())
            })
        },
        || network::require_services(|_| Err(io::ErrorKind::PermissionDenied.into())),
    ];
    for fault in tests {
        let mut interrupted = start(Some(fault))?;
        assert!(process::exited(&interrupted.process, 5000)?);
        assert_eq!(interrupted.exit_reason()?, Some(ExitReason::PolicyDenied));
        assert!(
            matches!(interrupted.try_wait(), Err(e) if e.kind() == io::ErrorKind::PermissionDenied)
        );
    }
    assert!(process::exited(&stalled.process, 6000)?);
    assert_eq!(stalled.exit_reason()?, Some(ExitReason::Infrastructure));
    assert!(process::exited(
        &stalled.broker.as_ref().ok_or(io::ErrorKind::NotFound)?.peer,
        500
    )?);
    assert!(matches!(stalled.try_wait(), Err(e) if e.kind() == io::ErrorKind::TimedOut));
    assert!(healthy.try_wait()?.is_none());
    healthy.stop()
}
