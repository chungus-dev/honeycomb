#[cfg(windows)]
mod guard;

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    guard::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::FAILURE
}
