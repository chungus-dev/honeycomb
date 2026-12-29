use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
use windows_sys::Win32::System::JobObjects::{
    IsProcessInJob, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, QueryInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

use crate::{ProcessPolicy, check, process, win32_size};

pub(crate) const MAX_PROCESSES: u32 = 256;

// JOBOBJECT_BASIC_PROCESS_ID_LIST has a trailing array. Allow space for console hosts.
#[repr(C)]
struct Members {
    assigned: u32,
    returned: u32,
    ids: [usize; 2 * MAX_PROCESSES as usize],
}

struct Snapshot {
    total: u32,
    handles: Vec<OwnedHandle>,
}

pub(crate) struct Client {
    pub(crate) handle: OwnedHandle,
    members: Option<OnceLock<io::Result<Snapshot>>>,
}

impl Client {
    pub(crate) fn new(handle: OwnedHandle, policy: ProcessPolicy) -> Self {
        Self {
            handle,
            members: (policy != ProcessPolicy::Single).then(OnceLock::new),
        }
    }

    fn snapshot(&self) -> io::Result<Snapshot> {
        let total = self.accounting()?.TotalProcesses;
        let job = self.handle.as_raw_handle();
        let mut list = Members {
            assigned: 0,
            returned: 0,
            ids: [0; 2 * MAX_PROCESSES as usize],
        };
        // SAFETY: Members has the required header, alignment and bounded PID storage.
        check(unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicProcessIdList,
                (&raw mut list).cast(),
                win32_size(size_of_val(&list))?,
                null_mut(),
            )
        })?;
        if list.assigned != list.returned {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let ids = list
            .ids
            .get(..list.returned as usize)
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut handles = Vec::with_capacity(ids.len());
        for &id in ids {
            let pid = u32::try_from(id).map_err(|_| io::ErrorKind::InvalidData)?;
            // SAFETY: Only query and synchronize. A PID may have been reused.
            let raw = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            };
            if raw.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER.cast_signed()) {
                    continue;
                }
                return Err(error);
            }
            // SAFETY: OpenProcess returned an owned handle.
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            let mut member = 0;
            // SAFETY: Both handles are live and member is writable.
            check(unsafe { IsProcessInJob(raw, job, &raw mut member) })?;
            if member != 0 {
                handles.push(handle);
            }
        }
        Ok(Snapshot { total, handles })
    }

    pub(crate) fn capture_members(&self) {
        // Windows can report zero active processes before pending I/O has drained.
        // Capture the handles before any caller initiates job termination.
        if let Some(members) = &self.members
            && members.get().is_none()
        {
            let _ = members.set(self.snapshot());
        }
    }

    pub(crate) fn terminate(&self) -> io::Result<()> {
        self.capture_members();
        // SAFETY: Only the host holds the job. Terminate even if enumeration failed.
        check(unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) })
    }

    fn captured(&self) -> io::Result<&Snapshot> {
        self.members
            .as_ref()
            .and_then(OnceLock::get)
            .ok_or(io::ErrorKind::InvalidData)?
            .as_ref()
            .map_err(|error| {
                error
                    .raw_os_error()
                    .map_or_else(|| error.kind().into(), io::Error::from_raw_os_error)
            })
    }

    pub(crate) fn stop_tree(&self) -> io::Result<()> {
        self.terminate()?;
        let deadline = Instant::now() + Duration::from_millis(u64::from(process::STOP_TIMEOUT_MS));
        for member in &self.captured()?.handles {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout = u32::try_from(remaining.as_millis()).unwrap_or(process::STOP_TIMEOUT_MS);
            if !process::exited(member, timeout)? {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
        // A process may have joined between enumeration and termination.
        while self.accounting()?.ActiveProcesses != 0 {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    pub(crate) fn verify_export(&self) -> io::Result<()> {
        // TotalProcesses also counts processes created and killed between the two queries.
        let info = self.accounting()?;
        if info.ActiveProcesses != 0 || info.TotalProcesses != self.captured()?.total {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Client job changed during shutdown",
            ));
        }
        Ok(())
    }

    fn accounting(&self) -> io::Result<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: The writable buffer matches the accounting information class.
        check(unsafe {
            QueryInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                win32_size(size_of_val(&info))?,
                null_mut(),
            )
        })?;
        Ok(info)
    }
}
