use std::io;
use std::path::PathBuf;

use crate::{DesktopMode, ProcessPolicy, disk, job};

/// Launches an executable in place or from an isolated copy.
/// The caller is responsible for verifying the image and its location.
#[derive(Clone)]
pub struct WindowsSandbox {
    pub(crate) home: PathBuf,
    pub(super) local_data: PathBuf,
    pub(super) limits: job::Limits,
    pub(super) desktop: DesktopMode,
    pub(crate) disk: disk::Limits,
    pub(crate) rates: crate::NetworkLimits,
}

impl WindowsSandbox {
    /// Select per-application storage with a stable, case-insensitive ASCII ID.
    /// Dot-separated components accept letters, digits, hyphens and underscores.
    /// Defaults to half of physical RAM and 75% CPU per session.
    ///
    /// # Errors
    /// Rejects invalid IDs, storage or guard paths and unknown system limits.
    pub fn new(application_id: &str, desktop: DesktopMode) -> io::Result<Self> {
        let directory = crate::local_path::application_directory(application_id)?;
        if let DesktopMode::Guarded(image) = &desktop {
            crate::local_path::parse(image)?;
        }
        let local_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Missing LOCALAPPDATA"))?;
        crate::local_path::parse(&local_data)?;
        Ok(Self {
            home: local_data.join(directory),
            local_data,
            limits: job::Limits::for_host()?,
            desktop,
            disk: disk::Limits::default(),
            rates: crate::NetworkLimits::default(),
        })
    }

    /// Choose whether the client may start other executables. Defaults to `Single`.
    /// The root's exit ends the session and stops remaining descendants.
    /// Helpers and download workers always use `Single`.
    ///
    /// # Errors
    /// Rejects limits outside `2..=256` and trees on a headless desktop.
    /// `Win32k` restrictions cannot be guaranteed for child processes.
    pub fn with_process_policy(mut self, policy: ProcessPolicy) -> io::Result<Self> {
        if let ProcessPolicy::Tree { max_processes } = policy
            && (!(2..=job::MAX_PROCESSES).contains(&max_processes)
                || matches!(self.desktop, DesktopMode::Headless))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.limits.processes = policy;
        Ok(self)
    }

    /// Set per-session committed memory and CPU caps. CPU is relative to any parent job.
    ///
    /// # Errors
    /// Rejects zero or unrepresentable memory, or CPU outside 1..=100.
    pub fn with_resource_limits(mut self, memory_mib: u32, cpu_percent: u8) -> io::Result<Self> {
        self.limits = self.limits.with_resources(memory_mib, cpu_percent)?;
        Ok(self)
    }

    /// Set per-session network rates. Downloads wait for credit, clients stop on excess.
    ///
    /// # Errors
    /// Rejects zero rates and byte rates below 64 KiB/s.
    pub fn with_network_limits(mut self, rates: crate::NetworkLimits) -> io::Result<Self> {
        rates.validate()?;
        self.rates = rates;
        Ok(self)
    }

    /// Monitor logical file sizes in data and the `AppContainer` profile, including staged data.
    /// The free-space reserve also applies to staging and cache writes.
    /// Defaults to 4 GiB total and 256 MiB free. Sampling can overshoot between checks.
    /// Scans are bounded to 100,000 entries and 64 nested directories.
    ///
    /// # Errors
    /// Rejects a zero budget or free-space reserve.
    pub fn with_disk_limits(mut self, max_bytes: u64, min_free_bytes: u64) -> io::Result<Self> {
        self.disk = disk::Limits::new(max_bytes, min_free_bytes)?;
        Ok(self)
    }

    /// Whether this host accepts the job restriction on synthetic input.
    /// Starting a session requires every selected restriction to be present.
    #[must_use]
    pub const fn limits_input_injection(&self) -> bool {
        self.limits.limits_input_injection()
    }

    pub(crate) fn for_worker(&self) -> Self {
        let mut worker = self.clone();
        worker.desktop = DesktopMode::Headless;
        worker.limits.processes = ProcessPolicy::Single;
        worker
    }
}
