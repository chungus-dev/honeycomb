use std::fs;
use std::io;
use std::os::windows::io::OwnedHandle;
use std::path::Path;

use honeycomb_core::{FileArea, StagedFile};

use crate::{desktop::DesktopMode, files::Files, job, process, profile::ProfileSid};

pub(super) const DIRECTORY: &str = ".honeycomb";
const IMAGE: &str = "peer.exe";
const MEMORY_MIB: u32 = 128;
const CPU_PERCENT: u8 = 25;

pub(in crate::session) fn stage(
    files: &Files,
    source: &Path,
    budget: u64,
    disk: crate::disk::Limits,
) -> io::Result<()> {
    // Reserve the entire DLL search directory after staging the caller's manifest.
    fs::create_dir(files.paths().read_only_build.join(DIRECTORY))?;
    let destination = &Path::new(DIRECTORY).join(IMAGE);
    let helper = StagedFile {
        source,
        destination,
        area: FileArea::Build,
    };
    files.stage(destination, &[helper], budget, disk)?;
    Ok(())
}

pub(super) struct Helper {
    pub(super) job: Option<OwnedHandle>,
    pub(super) process: OwnedHandle,
    pub(super) thread: OwnedHandle,
    limits: job::Limits,
}

impl Helper {
    pub(super) fn prepare(
        build: &Path,
        local_data: &Path,
        sid: &ProfileSid,
        limits: job::Limits,
    ) -> io::Result<Self> {
        let mut limits = limits.with_resources(MEMORY_MIB, CPU_PERCENT)?;
        limits.processes = crate::ProcessPolicy::Single;
        let job = limits.create()?;
        let directory = build.join(DIRECTORY);
        let command = process::Command::new(&directory.join(IMAGE))?;
        let (process, thread, _) = command.spawn(
            sid,
            &job,
            &directory,
            local_data,
            &DesktopMode::Headless,
            limits.processes,
        )?;
        let helper = Self {
            job: Some(job),
            process,
            thread,
            limits,
        };
        helper.verify(sid)?;
        Ok(helper)
    }

    pub(super) fn verify(&self, sid: &ProfileSid) -> io::Result<()> {
        let job = self.job.as_ref().ok_or(io::ErrorKind::NotFound)?;
        process::verify(&self.process, job, self.limits, sid, true)
    }

    pub(super) fn stop(&mut self) -> io::Result<()> {
        drop(self.job.take());
        if !process::exited(&self.process, process::STOP_TIMEOUT_MS)? {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if self.job.is_some() {
            let _ = self.stop();
        }
    }
}
