use std::fs::File;
use std::io;
use std::mem::offset_of;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_INFORMATION, FILE_STREAM_INFORMATION, FileDirectoryInformation,
    FileStreamInformation, NtQueryDirectoryFile, NtQueryInformationFile,
};
use windows_sys::Win32::Foundation::{
    STATUS_BUFFER_OVERFLOW, STATUS_END_OF_FILE, STATUS_NO_MORE_FILES, STATUS_NO_SUCH_FILE,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::path;
use crate::{disk, local_path, win32_size};

pub(crate) struct Walk {
    root: File,
    remaining: usize,
}

impl Walk {
    pub(crate) fn new(root: &Path) -> io::Result<Self> {
        let root = path::output_root(root)?;
        check_streams(&root, true)?;
        Ok(Self {
            root,
            remaining: disk::MAX_ENTRIES,
        })
    }

    pub(crate) fn visit(
        &mut self,
        relative: &Path,
        depth: Option<usize>,
        check: impl FnMut() -> io::Result<()>,
        visit: impl FnMut(&Path, File, u64) -> io::Result<()>,
    ) -> io::Result<bool> {
        local_path::destination(relative)?;
        let relative = relative.to_str().ok_or(io::ErrorKind::InvalidInput)?;
        let available = local_path::output_depth(relative, depth.is_some())?;
        let mut scan = Scan {
            remaining: &mut self.remaining,
            relative: PathBuf::new(),
            check,
            visit,
        };
        let depth = depth.map(|n| n.min(available));
        scan.descend(&path::output_cursor(&self.root)?, relative, depth)
    }
}

struct Scan<'a, C, V> {
    remaining: &'a mut usize,
    relative: PathBuf,
    check: C,
    visit: V,
}

impl<C, V> Scan<'_, C, V>
where
    C: FnMut() -> io::Result<()>,
    V: FnMut(&Path, File, u64) -> io::Result<()>,
{
    fn descend(
        &mut self,
        parent: &File,
        requested: &str,
        depth: Option<usize>,
    ) -> io::Result<bool> {
        let (part, rest) = requested.split_once(['/', '\\']).unwrap_or((requested, ""));
        let mut filter: Vec<_> = part.encode_utf16().collect();
        loop {
            (self.check)()?;
            let Some((name, directory)) = next_entry(parent, &mut filter)? else {
                return Ok(requested.is_empty());
            };
            if name == "." || name == ".." {
                continue;
            }
            *self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or(io::ErrorKind::FileTooLarge)?;

            // Match explicit components by long name. NTFS also resolves short DOS aliases.
            let mut next_depth = depth;
            if !requested.is_empty() {
                if name != part {
                    continue;
                }
                if directory != (!rest.is_empty() || depth.is_some()) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            } else if directory {
                let Some(next) = depth.and_then(|n| n.checked_sub(1)) else {
                    continue;
                };
                next_depth = Some(next);
            }

            let file = path::output_child(parent, &name, directory)?;
            check_streams(&file, directory)?;
            self.relative.push(name);
            let found = if directory {
                self.descend(&file, rest, next_depth)?
            } else {
                let len = file.metadata()?.len();
                (self.visit)(&self.relative, file, len)?;
                true
            };
            self.relative.pop();
            if !requested.is_empty() {
                return Ok(found);
            }
        }
    }
}

fn next_entry(parent: &File, filter: &mut [u16]) -> io::Result<Option<(String, bool)>> {
    let mut status = IO_STATUS_BLOCK::default();
    let mut record = Record([0; 512]);
    let pattern = path::unicode(filter)?;
    // SAFETY: The directory, optional search pattern and record outlive this synchronous call.
    let result = unsafe {
        NtQueryDirectoryFile(
            parent.as_raw_handle(),
            null_mut(),
            None,
            null(),
            &raw mut status,
            (&raw mut record).cast(),
            win32_size(size_of_val(&record))?,
            FileDirectoryInformation,
            true,
            if filter.is_empty() {
                null()
            } else {
                &raw const pattern
            },
            false,
        )
    };
    if matches!(result, STATUS_NO_MORE_FILES | STATUS_NO_SUCH_FILE) {
        return Ok(None);
    }
    path::check_status(result)?;
    // SAFETY: Record is aligned, initialized, and larger than the fixed header.
    let info = unsafe { &*(&raw const record).cast::<FILE_DIRECTORY_INFORMATION>() };
    let units = record.name(
        offset_of!(FILE_DIRECTORY_INFORMATION, FileName),
        info.FileNameLength,
        status.Information,
    )?;
    let name = String::from_utf16(units).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(Some((
        name,
        info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
    )))
}

// Both native records end in a variable-length UTF-16 name.
#[repr(C, align(8))]
struct Record([u16; 512]);

impl Record {
    fn name(&self, start: usize, length: u32, returned: usize) -> io::Result<&[u16]> {
        let end = start
            .checked_add(length as usize)
            .ok_or(io::ErrorKind::InvalidData)?;
        if !end.is_multiple_of(2) || end > returned || returned > size_of_val(self) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(&self.0[start / 2..end / 2])
    }
}

fn check_streams(file: &File, directory: bool) -> io::Result<()> {
    let mut record = Record([0; 512]);
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: The handle is synchronous and the output buffers live through the call.
    let result = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            &raw mut status,
            (&raw mut record).cast(),
            win32_size(size_of_val(&record))?,
            FileStreamInformation,
        )
    };
    if result == STATUS_BUFFER_OVERFLOW {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if directory && (result == STATUS_END_OF_FILE || (result == 0 && status.Information == 0)) {
        return Ok(());
    }
    path::check_status(result)?;
    // SAFETY: Record has the alignment and size of at least one stream header.
    let info = unsafe { &*(&raw const record).cast::<FILE_STREAM_INFORMATION>() };
    let stream = record.name(
        offset_of!(FILE_STREAM_INFORMATION, StreamName),
        info.StreamNameLength,
        status.Information,
    )?;
    if info.NextEntryOffset != 0 || !stream.iter().copied().eq("::$DATA".encode_utf16()) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}
