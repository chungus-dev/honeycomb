mod client;
pub(crate) use client::{Client, MAX_PROCESSES};

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{from_ref, null, null_mut};

use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, IsProcessInJob, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_DESKTOP,
    JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicUIRestrictions, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::SystemServices::JOB_OBJECT_UILIMIT_IME;

use crate::{check, win32_size};

const LIMITS: u32 = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
    | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
    | JOB_OBJECT_LIMIT_JOB_MEMORY;
const CPU_FLAGS: u32 = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
const UI_LIMITS: u32 = JOB_OBJECT_UILIMIT_DESKTOP
    | JOB_OBJECT_UILIMIT_HANDLES
    | JOB_OBJECT_UILIMIT_READCLIPBOARD
    | JOB_OBJECT_UILIMIT_WRITECLIPBOARD
    | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
    | JOB_OBJECT_UILIMIT_EXITWINDOWS
    | JOB_OBJECT_UILIMIT_GLOBALATOMS;

const MIB: usize = 1024 * 1024;

// JOB_OBJECT_UILIMIT_INJECTION in winnt.h, missing from windows-sys 0.61.
const UI_LIMIT_INJECTION: u32 = 0x200;

fn empty_job() -> io::Result<OwnedHandle> {
    // SAFETY: The unnamed job uses default security and a non-inheritable handle.
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW transferred one new job handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn set_ui(job: &OwnedHandle, mask: u32) -> io::Result<()> {
    let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: mask,
    };
    // SAFETY: The job is live and the buffer matches the UI information class.
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicUIRestrictions,
            from_ref(&ui).cast(),
            win32_size(size_of_val(&ui))?,
        )
    })
}

fn ui_limits() -> io::Result<u32> {
    // Builds with the same version can accept different UI flags.
    let probe = empty_job()?;
    let mut mask = UI_LIMITS;
    set_ui(&probe, mask)?;
    for flag in [JOB_OBJECT_UILIMIT_IME, UI_LIMIT_INJECTION] {
        match set_ui(&probe, mask | flag) {
            Ok(()) => mask |= flag,
            Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER.cast_signed()) => (),
            Err(e) => return Err(e),
        }
    }
    Ok(mask)
}

/// Controls process creation in the client job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessPolicy {
    /// Block child creation and limit the job to the initial process.
    #[default]
    Single,
    /// Allow any executable accessible to the client. Descendants share the
    /// job limits and may use the session's channels. Windows does not
    /// propagate every mitigation applied to the initial process.
    Tree {
        /// Maximum concurrent application processes, including the root (2 to 256).
        max_processes: u32,
    },
}

impl ProcessPolicy {
    const fn limit(self) -> u32 {
        match self {
            Self::Single => 1,
            Self::Tree { max_processes } => max_processes,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    ui: u32,
    memory: usize,
    cpu_rate: u32,
    pub(crate) processes: ProcessPolicy,
}

impl Limits {
    pub(crate) fn for_host() -> io::Result<Self> {
        let mut status = MEMORYSTATUSEX {
            dwLength: win32_size(size_of::<MEMORYSTATUSEX>())?,
            ..Default::default()
        };
        // SAFETY: The buffer is writable and its length matches MEMORYSTATUSEX.
        check(unsafe { GlobalMemoryStatusEx(&raw mut status) })?;
        let half_ram_mib = u32::try_from(status.ullTotalPhys / 2 / MIB as u64)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        Self::new(ui_limits()?, half_ram_mib, 75, ProcessPolicy::Single)
    }

    pub(crate) const fn limits_input_injection(self) -> bool {
        self.ui & UI_LIMIT_INJECTION != 0
    }

    pub(crate) fn with_resources(self, memory_mib: u32, cpu_percent: u8) -> io::Result<Self> {
        Self::new(self.ui, memory_mib, cpu_percent, self.processes)
    }

    fn new(
        ui: u32,
        memory_mib: u32,
        cpu_percent: u8,
        processes: ProcessPolicy,
    ) -> io::Result<Self> {
        if memory_mib == 0 || !(1..=100).contains(&cpu_percent) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected nonzero memory in MiB and a CPU percentage from 1 to 100",
            ));
        }
        let memory = (memory_mib as usize)
            .checked_mul(MIB)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(Self {
            ui,
            memory,
            cpu_rate: u32::from(cpu_percent) * 100,
            processes,
        })
    }

    pub(crate) fn create(self) -> io::Result<OwnedHandle> {
        let job = empty_job()?;
        let raw = job.as_raw_handle();
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            JobMemoryLimit: self.memory,
            ..Default::default()
        };
        limits.BasicLimitInformation.ActiveProcessLimit = self.processes.limit();
        limits.BasicLimitInformation.LimitFlags = LIMITS;
        let cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
            ControlFlags: CPU_FLAGS,
            Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                CpuRate: self.cpu_rate,
            },
        };
        // SAFETY: Each information class matches its input. The job is still empty.
        unsafe {
            check(SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                from_ref(&limits).cast(),
                win32_size(size_of_val(&limits))?,
            ))?;
            check(SetInformationJobObject(
                raw,
                JobObjectCpuRateControlInformation,
                from_ref(&cpu).cast(),
                win32_size(size_of_val(&cpu))?,
            ))?;
        }
        set_ui(&job, self.ui)?;
        Ok(job)
    }

    pub(crate) fn verify(self, job: &OwnedHandle, process: &OwnedHandle) -> io::Result<()> {
        let job = job.as_raw_handle();
        let mut member = 0;
        // SAFETY: Both handles are live and the result points to writable storage.
        check(unsafe { IsProcessInJob(process.as_raw_handle(), job, &raw mut member) })?;
        if member == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Client is outside its job",
            ));
        }
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let mut cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
        let mut ui = JOBOBJECT_BASIC_UI_RESTRICTIONS::default();
        // SAFETY: Each output matches its information class. HARD_CAP selects CpuRate.
        unsafe {
            check(QueryInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw mut limits).cast(),
                win32_size(size_of_val(&limits))?,
                null_mut(),
            ))?;
            check(QueryInformationJobObject(
                job,
                JobObjectCpuRateControlInformation,
                (&raw mut cpu).cast(),
                win32_size(size_of_val(&cpu))?,
                null_mut(),
            ))?;
            check(QueryInformationJobObject(
                job,
                JobObjectBasicUIRestrictions,
                (&raw mut ui).cast(),
                win32_size(size_of_val(&ui))?,
                null_mut(),
            ))?;
            if cpu.ControlFlags != CPU_FLAGS || cpu.Anonymous.CpuRate != self.cpu_rate {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Unexpected job CPU limit",
                ));
            }
        }
        let basic = limits.BasicLimitInformation;
        if basic.LimitFlags != LIMITS
            || basic.ActiveProcessLimit != self.processes.limit()
            || limits.JobMemoryLimit != self.memory
            || ui.UIRestrictionsClass != self.ui
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Unexpected job limits",
            ));
        }
        Ok(())
    }
}
