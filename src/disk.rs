use std::fs;
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::{Arc, OnceLock};
use std::thread;

use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDiskFreeSpaceExW};
use windows_sys::Win32::System::Threading::TerminateProcess;

use crate::{ExitReason, check, cleanup, files::path, process, profile};

const INTERVAL_MS: u32 = 500;
const MAX_DEPTH: usize = 64;
const MAX_ENTRIES: usize = 100_000;

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    max_bytes: u64,
    reserve: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 4 * 1024 * 1024 * 1024,
            reserve: 256 * 1024 * 1024,
        }
    }
}

impl Limits {
    pub(crate) fn new(max_bytes: u64, reserve: u64) -> io::Result<Self> {
        if max_bytes == 0 || reserve == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self { max_bytes, reserve })
    }

    pub(crate) const fn max_bytes(self) -> u64 {
        self.max_bytes
    }

    pub(crate) fn available(self, root: &Path) -> io::Result<u64> {
        let directory: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
        let mut available = 0;
        // SAFETY: The directory is terminated and the output is writable.
        check(unsafe {
            GetDiskFreeSpaceExW(
                directory.as_ptr(),
                &raw mut available,
                null_mut(),
                null_mut(),
            )
        })?;
        available
            .checked_sub(self.reserve)
            .ok_or_else(|| io::ErrorKind::StorageFull.into())
    }

    pub(crate) fn check_space(self, root: &Path, bytes: u64) -> io::Result<()> {
        if self.available(root)? < bytes {
            return Err(io::ErrorKind::StorageFull.into());
        }
        Ok(())
    }

    pub(crate) fn copy(
        self,
        root: &Path,
        input: &fs::File,
        output: &mut fs::File,
        mut remaining: u64,
    ) -> io::Result<()> {
        const CHUNK: u64 = 8 * 1024 * 1024;
        while remaining != 0 {
            self.check_space(root, remaining)?;
            let n = remaining.min(CHUNK);
            if io::copy(&mut input.take(n), output)? != n {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            remaining -= n;
        }
        self.check_space(root, 0)
    }
}

pub(crate) struct Monitor(thread::JoinHandle<io::Result<()>>);

impl Monitor {
    pub(crate) fn start(
        client: &OwnedHandle,
        data: &Path,
        sid: &profile::ProfileSid,
        limits: Limits,
        reason: Arc<OnceLock<ExitReason>>,
    ) -> io::Result<Self> {
        let roots = [data.to_owned(), profile::folder(sid)?];
        inspect(&roots, limits)?;
        let process = client.try_clone()?;
        let worker = thread::Builder::new()
            .name("Honeycomb disk".into())
            .spawn(move || {
                loop {
                    let exited = process::exited(&process, INTERVAL_MS);
                    match exited.and_then(|done| inspect(&roots, limits).map(|()| done)) {
                        Ok(false) => (),
                        Ok(true) => return Ok(()),
                        Err(error) => {
                            // Do not duplicate the job handles held by the network watchdog.
                            if !process::exited(&process, 0).unwrap_or(false) {
                                reason.get_or_init(|| match error.kind() {
                                    io::ErrorKind::StorageFull | io::ErrorKind::FileTooLarge => {
                                        ExitReason::DiskLimit
                                    }
                                    io::ErrorKind::PermissionDenied => ExitReason::PolicyDenied,
                                    _ => ExitReason::Infrastructure,
                                });
                                let stop =
                                    // SAFETY: The process handle remains live through termination.
                                    check(unsafe { TerminateProcess(process.as_raw_handle(), 1) });
                                return Err(cleanup::report(error, stop));
                            }
                            return Err(error);
                        }
                    }
                }
            })?;
        Ok(Self(worker))
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        self.0
            .join()
            .map_err(|_| io::Error::other("Disk monitor panicked"))?
    }
}

fn inspect(roots: &[PathBuf], limits: Limits) -> io::Result<()> {
    let mut bytes = limits.max_bytes;
    let mut entries = MAX_ENTRIES;
    for root in roots {
        let _guard = path::directory(root)?;
        limits.check_space(root, 0)?;
        measure(root, &mut bytes, &mut entries, MAX_DEPTH)?;
    }
    Ok(())
}

// Keep every ancestor locked against renames while walking client-owned paths.
fn measure(root: &Path, bytes: &mut u64, entries: &mut usize, depth: usize) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        *entries = entries.checked_sub(1).ok_or(io::ErrorKind::FileTooLarge)?;
        let info = entry.metadata()?;
        if info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if info.is_dir() {
            let next = depth.checked_sub(1).ok_or(io::ErrorKind::FileTooLarge)?;
            let child = entry.path();
            let _guard = match path::directory(&child) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            measure(&child, bytes, entries, next)?;
        } else {
            *bytes = bytes
                .checked_sub(info.len())
                .ok_or(io::ErrorKind::FileTooLarge)?;
        }
    }
    Ok(())
}
