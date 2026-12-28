#[cfg(windows)]
mod guard;
#[cfg(windows)]
mod shortcut;

#[cfg(windows)]
fn main() -> std::io::Result<std::process::ExitCode> {
    use honeycomb_core::guard as protocol;
    use windows_sys::Win32::Foundation::ERROR_HOTKEY_ALREADY_REGISTERED;

    let code = match guard::run() {
        Ok(result) => protocol::exit_code(result),
        Err(e) if e.raw_os_error() == Some(ERROR_HOTKEY_ALREADY_REGISTERED.cast_signed()) => {
            protocol::SHORTCUT_BUSY
        }
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => protocol::UNSUPPORTED,
        Err(e) => return Err(e),
    };
    Ok(code.into())
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::FAILURE
}
