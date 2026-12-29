use std::io;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::sync::Arc;

use honeycomb_core::{Sandbox, SandboxError, SandboxPolicy, SandboxSession, StagedFile};

use super::{WindowsSandbox, WindowsSession, broker};
use crate::{desktop::DesktopMode, disk, files::Files, job, network, process, profile::ProfileSid};

impl WindowsSandbox {
    pub(super) fn suspend(
        &self,
        command: impl FnOnce(&Files) -> io::Result<process::Command>,
    ) -> Result<SuspendedClient, SandboxError> {
        let mut client = SuspendedClient::create(command, self).map_err(SandboxError::Prepare)?;
        client.verify_or_stop()?;
        Ok(client)
    }

    pub(crate) fn stage(
        &self,
        executable: &Path,
        files: &[StagedFile<'_>],
        budget: u64,
        arguments: &[&str],
        transport: Option<(&Path, honeycomb_transport::Policy)>,
    ) -> Result<SuspendedClient, SandboxError> {
        let mut client = self.suspend(|workspace| {
            let (image, remaining) = workspace.stage(executable, files, budget, self.disk)?;
            if let Some((helper, _)) = &transport {
                broker::stage(workspace, helper, remaining, self.disk)?;
            }
            process::Command::new(&image)?.arguments(arguments)
        })?;
        if let Some((_, policy)) = transport {
            client.transport = Some(
                broker::Prepared::new(&client, policy, &self.local_data).map_err(|error| {
                    SandboxError::Prepare(crate::cleanup::report(error, client.session.stop()))
                })?,
            );
        }
        Ok(client)
    }
}

impl Sandbox for WindowsSandbox {
    type Session = WindowsSession;

    fn prepare(
        &self,
        policy: &SandboxPolicy<'_>,
    ) -> Result<impl FnOnce() -> Result<Self::Session, SandboxError>, SandboxError> {
        let client = match policy {
            SandboxPolicy::Offline {
                executable,
                arguments,
            } => {
                let command = process::Command::new(executable)
                    .and_then(|cmd| cmd.arguments(arguments))
                    .map_err(SandboxError::Prepare)?;
                self.suspend(|_| Ok(command))?
            }
            SandboxPolicy::OfflineStaged {
                executable,
                arguments,
                files,
                max_bytes,
            } => self.stage(executable, files, *max_bytes, arguments, None)?,
            SandboxPolicy::Host {
                executable,
                arguments,
                files,
                max_bytes,
                channels,
                helper,
            } => self.stage(
                executable,
                files,
                *max_bytes,
                arguments,
                Some((
                    helper,
                    honeycomb_transport::Policy::host(channels, self.rates)
                        .map_err(SandboxError::PolicyDenied)?,
                )),
            )?,
            SandboxPolicy::Restricted {
                executable,
                arguments,
                files,
                max_bytes,
                routes,
                helper,
            } => self.stage(
                executable,
                files,
                *max_bytes,
                arguments,
                Some((
                    helper,
                    honeycomb_transport::Policy::with_limits(routes, self.rates)
                        .map_err(SandboxError::PolicyDenied)?,
                )),
            )?,
        };
        Ok(move || client.start())
    }
}

pub(crate) struct SuspendedClient {
    pub(super) thread: OwnedHandle,
    pub(super) sid: ProfileSid,
    pub(super) limits: job::Limits,
    disk: disk::Limits,
    pub(super) headless: bool,
    pub(super) transport: Option<broker::Prepared>,
    pub(super) session: WindowsSession,
}

impl SuspendedClient {
    fn create(
        command: impl FnOnce(&Files) -> io::Result<process::Command>,
        sandbox: &WindowsSandbox,
    ) -> io::Result<Self> {
        let job = sandbox.limits.create()?;
        let (mut files, sid) = Files::prepare(&sandbox.home)?;
        let paths = files.paths();
        let (process, thread, desktop) = command(&files)
            .and_then(|cmd| {
                cmd.spawn(
                    &sid,
                    &job,
                    paths.read_only_build,
                    &sandbox.local_data,
                    &sandbox.desktop,
                    sandbox.limits.processes,
                )
            })
            .map_err(|err| crate::cleanup::report(err, files.cleanup()))?;
        let job = Arc::new(job::Client::new(job, sandbox.limits.processes));
        let mut signals = super::Signals::default();
        if matches!(sandbox.limits.processes, crate::ProcessPolicy::Tree { .. }) {
            signals.tree = Arc::downgrade(&job);
        }
        let mut session = WindowsSession {
            signals: Arc::new(signals),
            process,
            job: Some(job),
            broker: None,
            monitor: None,
            desktop,
            files,
        };
        session
            .files
            .bind(&session.process)
            .map_err(|error| crate::cleanup::report(error, session.stop()))?;
        Ok(Self {
            thread,
            sid,
            limits: sandbox.limits,
            disk: sandbox.disk,
            headless: matches!(sandbox.desktop, DesktopMode::Headless),
            transport: None,
            session,
        })
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        let job = self
            .session
            .job
            .as_ref()
            .ok_or_else(|| io::Error::other("Missing job"))?;
        process::verify(
            &self.session.process,
            &job.handle,
            self.limits,
            &self.sid,
            self.headless,
        )?;
        network::verify_offline(&self.sid)
    }

    fn verify_or_stop(&mut self) -> Result<(), SandboxError> {
        self.verify().map_err(|error| {
            // The suspended helper holds its image open in the session directory.
            drop(self.transport.take());
            SandboxError::PolicyDenied(crate::cleanup::report(error, self.session.stop()))
        })
    }

    pub(crate) fn start(mut self) -> Result<WindowsSession, SandboxError> {
        self.verify_or_stop()?;
        let monitor = disk::Monitor::start(
            &self.session.process,
            self.session.paths().writable_session,
            &self.sid,
            self.disk,
            self.session.signals.clone(),
        )
        .map_err(|error| {
            drop(self.transport.take());
            SandboxError::Start(crate::cleanup::report(error, self.session.stop()))
        })?;
        self.session.monitor = Some(monitor);
        let result = match self.transport {
            Some(transport) => transport.start(&mut self.session, self.sid),
            None => Ok(()),
        };
        // Only the launching thread may resume a client after the broker reports ready.
        if let Err(err) = result.and_then(|()| process::resume(&self.thread)) {
            return Err(SandboxError::Start(crate::cleanup::report(
                err,
                self.session.stop(),
            )));
        }
        Ok(self.session)
    }
}
