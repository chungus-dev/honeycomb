#[cfg(windows)]
mod peer;

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(peer::run())
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("Honeycomb transport requires Windows.");
    std::process::ExitCode::FAILURE
}
