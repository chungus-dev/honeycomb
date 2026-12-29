use std::fs::File;
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT, NtOpenFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_DELETE_PENDING, NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError,
    STATUS_DELETE_PENDING, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TRAVERSE, FileDispositionInfoEx, GetDriveTypeW, GetFileInformationByHandle, READ_CONTROL,
    SYNCHRONIZE, SetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED};

use crate::{check, win32_size};

pub(crate) fn directory(path: &Path) -> io::Result<File> {
    open(
        path,
        FILE_DIRECTORY_FILE,
        FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
    )
}

pub(super) fn lease(path: &Path) -> io::Result<File> {
    open(
        path,
        FILE_NON_DIRECTORY_FILE,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
        0,
    )
}

pub(super) fn unlink(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    // SAFETY: Unlink the exact file locked by the caller, without reopening its name.
    check(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const disposition).cast(),
            win32_size(size_of_val(&disposition))?,
        )
    })
}

pub(crate) fn source(path: &Path) -> io::Result<File> {
    let file = open(
        path,
        FILE_NON_DIRECTORY_FILE,
        FILE_GENERIC_READ,
        FILE_SHARE_READ,
    )?;
    require_single_link(&file)?;
    Ok(file)
}

pub(super) fn require_single_link(file: &File) -> io::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The handle is live and the output has the required size.
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) })?;
    if info.nNumberOfLinks != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Expected a single file link",
        ));
    }
    Ok(())
}

pub(super) fn output_root(path: &Path) -> io::Result<File> {
    open(
        path,
        FILE_DIRECTORY_FILE,
        FILE_GENERIC_READ | FILE_TRAVERSE,
        FILE_SHARE_READ,
    )
}

pub(super) fn output_cursor(root: &File) -> io::Result<File> {
    // NtQueryDirectoryFile retains its first search pattern on the file object.
    open_at(
        root,
        "",
        FILE_DIRECTORY_FILE,
        FILE_GENERIC_READ | FILE_TRAVERSE,
        FILE_SHARE_READ,
        0,
    )
}

pub(super) fn output_child(parent: &File, name: &str, directory: bool) -> io::Result<File> {
    if name.contains(['/', '\\']) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    crate::local_path::destination(Path::new(name))?;
    let (kind, access) = if directory {
        (FILE_DIRECTORY_FILE, FILE_GENERIC_READ | FILE_TRAVERSE)
    } else {
        (FILE_NON_DIRECTORY_FILE, FILE_GENERIC_READ)
    };
    let file = open_at(parent, name, kind, access, FILE_SHARE_READ, 0)?;
    if !directory {
        require_single_link(&file)?;
    }
    Ok(file)
}

fn open(path: &Path, kind: u32, access: u32, sharing: u32) -> io::Result<File> {
    let path = crate::local_path::parse(path)?;
    let root = [
        u16::from(path.drive.as_bytes()[0]),
        u16::from(b':'),
        u16::from(b'\\'),
        0,
    ];
    // SAFETY: The drive root is a terminated UTF-16 string.
    let drive_type = unsafe { GetDriveTypeW(root.as_ptr()) };
    if !matches!(drive_type, DRIVE_FIXED | DRIVE_CDROM) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a local drive",
        ));
    }
    let volume = File::options()
        .access_mode(FILE_TRAVERSE | SYNCHRONIZE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path.drive)?;
    open_at(
        &volume,
        &path.tail.replace('/', "\\"),
        kind,
        access,
        sharing,
        OBJ_CASE_INSENSITIVE,
    )
}

pub(super) fn unicode(name: &mut [u16]) -> io::Result<UNICODE_STRING> {
    let len = u16::try_from(size_of_val(name)).map_err(|_| io::ErrorKind::InvalidInput)?;
    Ok(UNICODE_STRING {
        Length: len,
        MaximumLength: len,
        Buffer: name.as_mut_ptr(),
    })
}

fn open_at(
    parent: &File,
    relative: &str,
    kind: u32,
    access: u32,
    sharing: u32,
    flags: u32,
) -> io::Result<File> {
    let mut name: Vec<_> = relative.encode_utf16().collect();
    let relative = unicode(&mut name)?;
    let attributes = OBJECT_ATTRIBUTES {
        Length: win32_size(size_of::<OBJECT_ATTRIBUTES>())?,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &raw const relative,
        Attributes: OBJ_DONT_REPARSE | flags,
        ..Default::default()
    };
    let mut handle = null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: The root and relative name remain live throughout this synchronous open.
    let result = unsafe {
        NtOpenFile(
            &raw mut handle,
            access,
            &raw const attributes,
            &raw mut status,
            sharing,
            kind | FILE_SYNCHRONOUS_IO_NONALERT,
        )
    };
    check_status(result)?;
    if handle.is_null() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: NtOpenFile transferred a synchronous handle to a file or directory.
    let file = unsafe { File::from_raw_handle(handle) };
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

pub(super) fn check_status(result: NTSTATUS) -> io::Result<()> {
    // The usual Win32 conversion conflates a pending unlink with an ACL denial.
    if result == STATUS_DELETE_PENDING {
        return Err(io::Error::from_raw_os_error(
            ERROR_DELETE_PENDING.cast_signed(),
        ));
    }
    if result < 0 {
        // SAFETY: Translate the NTSTATUS returned by the synchronous file operation.
        let code = unsafe { RtlNtStatusToDosError(result) };
        return Err(io::Error::from_raw_os_error(code.cast_signed()));
    }
    if result != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}
