use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::null_mut;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::DuplicateHandle;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, FILE_READ_DATA, FILE_WRITE_DATA, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT, SYNCHRONIZE,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::{check, profile};

pub(super) async fn pair(process: &OwnedHandle) -> io::Result<(NamedPipeServer, usize)> {
    let name = format!(r"\\.\pipe\LOCAL\Honeycomb.{:032x}", profile::new_id()?);
    let server = ServerOptions::new()
        .first_pipe_instance(true)
        .max_instances(1)
        .in_buffer_size(32 * 1024)
        .out_buffer_size(32 * 1024)
        .reject_remote_clients(true)
        .create(&name)?;
    // Open both ends here. Only the server belongs to this process's I/O completion port.
    let client = File::options()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
        .open(name)?;
    server.connect().await?;
    let mut pid = 0;
    // SAFETY: The server handle is live and pid is a writable DWORD.
    check(unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &raw mut pid) })?;
    if pid != std::process::id() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut remote = null_mut();
    // SAFETY: These handles are live. The suspended peer owns the duplicate.
    check(unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            client.as_raw_handle(),
            process.as_raw_handle(),
            &raw mut remote,
            FILE_READ_DATA | FILE_WRITE_DATA | SYNCHRONIZE,
            0,
            0,
        )
    })?;
    Ok((server, remote as usize))
}
