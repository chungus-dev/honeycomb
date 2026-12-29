mod changes;
mod helper;
mod ipc;

use std::fs::{self, File};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use honeycomb_core::ENDPOINTS_FILE;
use honeycomb_transport::{HostEndpoint, Policy, bootstrap};
use tokio::io::AsyncReadExt;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::{MissedTickBehavior, interval, timeout};

use changes::Changes;
use helper::Helper;
pub(super) use helper::stage;

use super::{ExitReason, WindowsSession};
use crate::process::watchdog::{self, Watchdog};
use crate::{network, process, profile::ProfileSid};

const STARTUP: Duration = Duration::from_secs(8);
type Channels = JoinSet<io::Result<()>>;

struct Connected {
    addresses: Vec<SocketAddr>,
    host: Vec<Option<HostEndpoint>>,
}

struct Bound {
    runtime: Option<Runtime>,
    connection: Option<(Channels, Connected)>,
}

impl Drop for Bound {
    fn drop(&mut self) {
        // Preparation can be cancelled from inside the caller's Tokio runtime.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

fn runtime() -> io::Result<Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

pub(super) struct Prepared {
    bound: Option<Box<Bound>>,
    helper: Helper,
    build: PathBuf,
    policy: Policy,
    #[cfg(test)]
    pub(super) on_check: Option<fn() -> io::Result<()>>,
}

impl Prepared {
    pub(super) fn new(
        files: &crate::files::Files,
        sid: &ProfileSid,
        limits: crate::job::Limits,
        policy: Policy,
        local_data: &Path,
    ) -> io::Result<Self> {
        let build = files.paths().read_only_build.to_owned();
        let helper = Helper::prepare(&build, local_data, sid, limits)?;
        network::verify_offline(sid)?;
        Ok(Self {
            bound: None,
            helper,
            build,
            policy,
            #[cfg(test)]
            on_check: None,
        })
    }

    pub(super) fn bind(&mut self) -> io::Result<&[SocketAddr]> {
        // Keep the original listeners and their Tokio I/O driver through launch.
        let bound = thread::scope(|scope| {
            thread::Builder::new()
                .name("Honeycomb bind".into())
                .spawn_scoped(scope, || {
                    let runtime = runtime()?;
                    let connection =
                        runtime.block_on(async { timeout(STARTUP, self.connect()).await })??;
                    Ok::<_, io::Error>(Box::new(Bound {
                        runtime: Some(runtime),
                        connection: Some(connection),
                    }))
                })?
                .join()
                .map_err(|_| io::Error::other("Transport setup panicked"))?
        })?;
        let (_, endpoints) = self
            .bound
            .insert(bound)
            .connection
            .as_ref()
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(&endpoints.addresses)
    }

    pub(super) fn start(self, session: &mut WindowsSession, sid: ProfileSid) -> io::Result<()> {
        self.start_until(session, sid, Instant::now() + STARTUP + watchdog::GRACE)
    }

    fn start_until(
        mut self,
        session: &mut WindowsSession,
        sid: ProfileSid,
        deadline: Instant,
    ) -> io::Result<()> {
        self.helper.verify(&sid)?;
        let online = self.policy.connectivity();
        let proxy = self.policy.take_proxy();
        let signals = session.signals.clone();
        if let Some(control) = self.policy.proxy_control() {
            signals
                .proxy
                .set(control)
                .map_err(|_| io::ErrorKind::AlreadyExists)?;
        }
        if let Some(control) = self.policy.udp_control() {
            signals
                .udp
                .set(control)
                .map_err(|_| io::ErrorKind::AlreadyExists)?;
        }
        let (ready, result) = mpsc::sync_channel(0);
        let (stop, cancelled) = oneshot::channel();
        let client = session.process.try_clone()?;
        #[cfg(test)]
        let peer = self.helper.process.try_clone()?;
        let job = signals
            .tree
            .upgrade()
            .or_else(|| session.job.take())
            .ok_or(io::ErrorKind::NotFound)?;
        let helper_job = self.helper.job.take().ok_or(io::ErrorKind::NotFound)?;
        let worker = thread::Builder::new()
            .name("Honeycomb".into())
            .spawn(move || {
                let runtime = match &mut self.bound {
                    Some(bound) => bound.runtime.take().ok_or(io::ErrorKind::InvalidData)?,
                    None => runtime()?,
                };
                let expired = signals.clone();
                let guard = Watchdog::start(job, helper_job, deadline, move || {
                    expired.finish(ExitReason::Infrastructure);
                })?;
                let outcome = runtime.block_on(self.run(&sid, &client, ready, cancelled, &guard));
                if let Err(error) = &outcome {
                    signals.finish(failure(error));
                } else {
                    signals.revoke_network();
                }
                let watched = guard.finish();
                drop(runtime);
                let cleanup = crate::cleanup::finish(self.helper.stop(), watched);
                crate::cleanup::finish(outcome, cleanup)
            })?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        let endpoints = match result.recv_timeout(remaining) {
            Ok(endpoints) if Instant::now() < deadline => endpoints,
            Err(mpsc::RecvTimeoutError::Disconnected) if Instant::now() < deadline => {
                join(worker)?;
                return Err(io::Error::other("Transport stopped during startup"));
            }
            _ => {
                drop(result);
                drop(stop);
                let error = io::Error::new(io::ErrorKind::TimedOut, "Transport startup expired");
                return Err(crate::cleanup::report(error, join(worker)));
            }
        };
        if let Some(online) = online {
            session
                .signals
                .online
                .set(online)
                .map_err(|_| io::ErrorKind::AlreadyExists)?;
        }
        session.broker = Some(Broker {
            proxy,
            stop,
            worker,
            endpoints,
            #[cfg(test)]
            peer,
        });
        Ok(())
    }

    async fn run(
        &mut self,
        sid: &ProfileSid,
        client: &OwnedHandle,
        ready: SyncSender<Connected>,
        mut cancelled: oneshot::Receiver<()>,
        guard: &Watchdog,
    ) -> io::Result<()> {
        let changes = self
            .policy
            .udp_control()
            .map(Changes::subscribe)
            .transpose()?;
        let (mut channels, endpoints) = match self.bound.take() {
            Some(mut bound) => bound.connection.take().ok_or(io::ErrorKind::InvalidData)?,
            None => timeout(STARTUP, self.connect()).await??,
        };
        network::verify_offline(sid)?;
        self.policy.check_routes()?;
        if process::exited(&self.helper.process, 0)? || channels.try_join_next().is_some() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        guard.verified()?;
        ready
            .send(endpoints)
            .map_err(|_| io::ErrorKind::Interrupted)?;
        drop(ready);

        let mut exit = interval(Duration::from_millis(25));
        let mut verify = interval(Duration::from_secs(1));
        exit.set_missed_tick_behavior(MissedTickBehavior::Skip);
        verify.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = &mut cancelled => return Ok(()),
                ended = channels.join_next() => {
                    ended.ok_or(io::ErrorKind::BrokenPipe)?.map_err(io::Error::other)??;
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                _ = exit.tick() => {
                    if process::exited(client, 0)? {
                        return Ok(());
                    }
                    if process::exited(&self.helper.process, 0)? {
                        return Err(io::ErrorKind::BrokenPipe.into());
                    }
                }
                _ = verify.tick() => {
                    #[cfg(test)]
                    if let Some(check) = self.on_check { check()?; }
                    network::verify_offline(sid)?;
                    self.policy.refresh_routes()?;
                    guard.verified()?;
                }
                () = Changes::wait(changes.as_ref()) => self.policy.refresh_routes()?,
            }
        }
    }

    async fn connect(&self) -> io::Result<(Channels, Connected)> {
        let (slots, host) = self.policy.channels().await?;
        let (mut control, remote) = ipc::pair(&self.helper.process).await?;
        let mut handles = Vec::new();
        let mut pipes = Vec::new();
        for slot in slots {
            let (pipe, value) = ipc::pair(&self.helper.process).await?;
            handles.push(value);
            pipes.push((slot, pipe));
        }
        let spec = bootstrap::encode(remote, self.policy.layout(), &handles)?;
        let bootstrap = self
            .build
            .join(helper::DIRECTORY)
            .join(bootstrap::FILE_NAME);
        File::create_new(&bootstrap)?.write_all(&spec)?;
        process::resume(&self.helper.thread)?;
        let endpoints = bootstrap::read_endpoints(&mut control, self.policy.layout()).await?;
        fs::remove_file(bootstrap)?;
        let mut file = File::create_new(self.build.join(ENDPOINTS_FILE))?;
        for addr in &endpoints {
            writeln!(file, "{addr}")?;
        }
        let mut channels = JoinSet::new();
        channels.spawn(async move {
            control.read_u8().await?;
            Err(io::Error::other("Unexpected control byte"))
        });
        for (slot, pipe) in pipes {
            channels.spawn(slot.serve(pipe));
        }
        Ok((
            channels,
            Connected {
                addresses: endpoints,
                host: host.into_iter().map(Some).collect(),
            },
        ))
    }
}

pub(super) struct Broker {
    pub(super) proxy: Option<crate::ConnectProxy>,
    stop: oneshot::Sender<()>,
    worker: thread::JoinHandle<io::Result<()>>,
    endpoints: Connected,
    #[cfg(test)]
    pub(super) peer: OwnedHandle,
}

impl Broker {
    pub(super) fn endpoints(&self) -> &[SocketAddr] {
        &self.endpoints.addresses
    }

    pub(super) fn host(&mut self, index: usize) -> io::Result<&mut Option<HostEndpoint>> {
        self.endpoints
            .host
            .get_mut(index)
            .ok_or(io::ErrorKind::InvalidInput.into())
    }

    pub(super) fn stop(self) -> io::Result<()> {
        let _ = self.stop.send(());
        join(self.worker)
    }
}

pub(super) fn failure(error: &io::Error) -> ExitReason {
    if let Some(cause) = error.get_ref()
        && cause.is::<honeycomb_transport::RateLimitExceeded>()
    {
        return ExitReason::NetworkLimit;
    }
    match error.kind() {
        io::ErrorKind::BrokenPipe
        | io::ErrorKind::UnexpectedEof
        | io::ErrorKind::ConnectionReset => ExitReason::TransportLost,
        io::ErrorKind::PermissionDenied => ExitReason::PolicyDenied,
        io::ErrorKind::NetworkDown => ExitReason::RouteLost,
        _ => ExitReason::Infrastructure,
    }
}

fn join(worker: thread::JoinHandle<io::Result<()>>) -> io::Result<()> {
    if !process::exited(&worker, process::STOP_TIMEOUT_MS)? {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Transport did not shut down",
        ));
    }
    worker
        .join()
        .map_err(|_| io::Error::other("Transport worker panicked"))?
}

#[cfg(test)]
#[path = "../../tests/unit/session/broker.rs"]
mod tests;
