use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{ERROR_DELETE_PENDING, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
};

use super::identity;

pub(super) struct Lease {
    path: PathBuf,
    file: File,
}

const MAX_RECORD_LEN: usize = size_of::<u128>() + size_of::<identity::Record>();

fn lease_name(id: u128) -> String {
    format!("{id:032x}.lease")
}

fn lease_id(path: &Path) -> Option<u128> {
    let name = path.file_name()?.to_str()?;
    let id = u128::from_str_radix(name.strip_suffix(".lease")?, 16).ok()?;
    (name == lease_name(id)).then_some(id)
}

fn decode(bytes: &[u8]) -> Option<(u128, Option<identity::Record>)> {
    let (header, tail) = bytes.split_first_chunk()?;
    let process = if tail.is_empty() {
        None
    } else {
        Some(tail.try_into().ok()?)
    };
    Some((u128::from_le_bytes(*header), process))
}

impl Lease {
    pub(super) fn create(base: &Path, id: u128) -> io::Result<Self> {
        let path = base.join(lease_name(id));
        let file = File::options()
            .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .create_new(true)
            .open(&path)?;
        Self { path, file }.initialize(id)
    }

    fn initialize(mut self, id: u128) -> io::Result<Self> {
        if let Err(err) = self
            .file
            .write_all(&id.to_le_bytes())
            .and_then(|()| self.file.sync_all())
        {
            return Err(crate::cleanup::report(err, self.remove()));
        }
        Ok(self)
    }

    pub(super) fn bind(&mut self, process: &OwnedHandle) -> io::Result<()> {
        self.append(&identity::record(process)?)
    }

    fn append(&mut self, record: &identity::Record) -> io::Result<()> {
        if let Err(err) = self.file.write_all(record) {
            // A partial identity would make the lease unreadable on the next pass.
            let rollback = self
                .file
                .set_len(size_of::<u128>() as u64)
                .and_then(|()| self.file.sync_all());
            return Err(crate::cleanup::report(err, rollback));
        }
        self.file.sync_all()
    }

    pub(super) fn abandoned(path: PathBuf) -> io::Result<Option<(u128, Self)>> {
        let Some(id) = lease_id(&path) else {
            return Ok(None);
        };
        let mut file = match super::path::lease(&path) {
            Ok(file) => file,
            Err(err)
                if err.kind() == io::ErrorKind::NotFound
                    || err.raw_os_error() == Some(ERROR_DELETE_PENDING.cast_signed())
                    || err.raw_os_error() == Some(ERROR_SHARING_VIOLATION.cast_signed()) =>
            {
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        let info = file.metadata()?;
        super::path::require_single_link(&file)?;
        let mut buffer = [0; MAX_RECORD_LEN];
        let Some(bytes) = usize::try_from(info.len())
            .ok()
            .and_then(|len| buffer.get_mut(..len))
        else {
            return Ok(None);
        };
        file.read_exact(bytes)?;
        let Some((saved_id, process)) = decode(bytes) else {
            return Ok(None);
        };
        if saved_id != id {
            return Ok(None);
        }
        if let Some(record) = process
            && !identity::can_recover(&record)?
        {
            return Ok(None);
        }
        Ok(Some((id, Self { path, file })))
    }

    pub(super) fn root(&self) -> PathBuf {
        self.path.with_extension("")
    }

    pub(super) fn remove(&self) -> io::Result<()> {
        super::path::unlink(&self.file)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/files/lease.rs"]
mod tests;
