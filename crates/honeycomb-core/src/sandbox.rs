use std::fmt;
use std::io;
use std::path::Path;
use std::process::ExitStatus;

/// Destination for a fresh copy. The source keeps its original permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileArea {
    /// Trusted program image and dependencies, readable and executable.
    Build,
    /// Read-only inputs, outside the application directory.
    Input,
    /// Private working copies, discarded with the session.
    Data,
}

/// One file to copy before the client starts.
#[derive(Clone, Copy, Debug)]
pub struct StagedFile<'a> {
    /// Absolute local source selected by the trusted host.
    pub source: &'a Path,
    /// Relative file name within the chosen area.
    pub destination: &'a Path,
    /// Determines the destination root and client permissions.
    pub area: FileArea,
}

/// One argument for a networked client. Substitution happens before quoting.
#[derive(Clone, Copy, Debug)]
pub enum LaunchArgument<'a> {
    /// Pass this value unchanged.
    Literal(&'a str),
    /// Insert the assigned loopback address and port into a single argument.
    Endpoint {
        /// Zero-based listener index in the session endpoint list.
        index: usize,
        /// Text before the address.
        prefix: &'a str,
        /// Text after the port.
        suffix: &'a str,
    },
}

/// Executable, arguments and resources for one launch.
pub enum SandboxPolicy<'a> {
    /// Run a verified, host-protected executable in place.
    Offline {
        /// Absolute local path accessible to the client.
        executable: &'a Path,
        arguments: &'a [&'a str],
    },
    /// Copy an explicit manifest into a fresh session before creating the process.
    OfflineStaged {
        /// Relative path of one of the files in the build area.
        executable: &'a Path,
        arguments: &'a [&'a str],
        files: &'a [StagedFile<'a>],
        /// Total logical bytes copied during preparation. Runtime writes are separate.
        max_bytes: u64,
    },
    /// Expose session-bound channels to the client. Only the host can use a remote peer.
    Host {
        /// Relative path of the executable in the build area.
        executable: &'a Path,
        arguments: &'a [&'a str],
        files: &'a [StagedFile<'a>],
        /// Includes the transport image.
        max_bytes: u64,
        /// Absolute path to the host's verified honeycomb-transport binary.
        helper: &'a Path,
        /// Each entry reserves one listener in this order.
        channels: &'a [crate::HostChannel],
    },
    /// A staged client with fixed destinations reached through a trusted broker.
    Restricted {
        /// Relative path of the executable in the build area.
        executable: &'a Path,
        arguments: &'a [&'a str],
        files: &'a [StagedFile<'a>],
        /// Includes the transport image. Runtime writes are separate.
        max_bytes: u64,
        /// Absolute path to the host's verified honeycomb-transport binary.
        helper: &'a Path,
        /// Listeners are assigned in this order.
        routes: &'a [crate::Route],
    },
    /// Combine host channels, fixed routes and an optional CONNECT proxy.
    /// Listeners appear in that order. All share the session's limits.
    Network {
        /// Relative path of the executable in the build area.
        executable: &'a Path,
        /// Arguments may refer to a listener by index.
        arguments: &'a [LaunchArgument<'a>],
        /// Files to stage in the private workspace.
        files: &'a [StagedFile<'a>],
        /// Includes the transport image.
        max_bytes: u64,
        /// Absolute path to the host's verified honeycomb-transport binary.
        helper: &'a Path,
        /// Local channels in host handle order.
        channels: &'a [crate::HostChannel],
        /// Fixed destinations selected by the host.
        routes: &'a [crate::Route],
        /// Dynamic public CONNECT listener. Omit to disable it.
        proxy: Option<crate::ConnectProxyPolicy>,
    },
}

/// Temporary directories owned by one session.
#[derive(Clone, Copy, Debug)]
pub struct SessionPaths<'a> {
    /// Client working directory and staged executable files.
    pub read_only_build: &'a Path,
    /// Read-only copies of input files.
    pub read_only_input: &'a Path,
    /// Working data to collect before cleanup.
    pub writable_session: &'a Path,
}

/// Backend that prepares a process under the requested policy.
pub trait Sandbox {
    /// Owner returned by a successful launch.
    type Session: SandboxSession;

    /// Apply and verify every restriction before returning the one-shot start operation.
    /// Dropping it must release all resources without running client code.
    ///
    /// # Errors
    /// Fails if setup or policy verification fails. The returned operation can
    /// still fail if the policy changes or the client cannot be started.
    fn prepare(
        &self,
        policy: &SandboxPolicy<'_>,
    ) -> Result<impl FnOnce() -> Result<Self::Session, SandboxError>, SandboxError>;
}

/// The session owns the process tree. Dropping it must terminate any remaining processes.
pub trait SandboxSession: Send {
    /// Session directories are removed by `stop` or when `try_wait` returns `Some`.
    fn paths(&self) -> SessionPaths<'_>;

    /// Repeated calls after exit must return the same status.
    ///
    /// # Errors
    /// Returns process query or session cleanup errors.
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;

    /// Stop the whole tree and wait for exit. Already stopped is a success.
    ///
    /// # Errors
    /// Returns wait or cleanup errors. The caller may retry.
    fn stop(&mut self) -> io::Result<()>;
}

/// The launch phase that failed.
#[derive(Debug)]
pub enum SandboxError {
    /// Cancellation won before the client started.
    Cancelled,
    /// The requested policy could not be enforced.
    PolicyDenied(io::Error),
    /// Setup failed before the launch decision.
    Prepare(io::Error),
    /// The prepared client could not be started.
    Start(io::Error),
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("Launch cancelled"),
            Self::PolicyDenied(reason) => write!(f, "Sandbox policy rejected: {reason}"),
            Self::Prepare(err) => write!(f, "Failed to prepare sandbox: {err}"),
            Self::Start(err) => write!(f, "Failed to start client: {err}"),
        }
    }
}

impl std::error::Error for SandboxError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PolicyDenied(err) | Self::Prepare(err) | Self::Start(err) => Some(err),
            Self::Cancelled => None,
        }
    }
}
