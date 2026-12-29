use std::io::{self, Read};
use std::path::Path;
use std::process::ExitStatus;

use super::{Deadline, OutputPolicy};
use crate::{ExitReason, files::walk::Walk};

/// Outcome of a streaming export. Check both the export and cleanup results.
#[derive(Debug)]
#[must_use]
pub struct OutputReport {
    /// Original termination decision, if known.
    pub reason: Option<ExitReason>,
    /// Native process status, including forced termination, if available.
    pub status: Option<ExitStatus>,
    /// Number of complete files accepted by the host.
    pub files: usize,
    /// Bytes in completed files.
    pub bytes: u64,
    /// Indices of requested files or directory roots that were absent.
    pub missing: Vec<usize>,
    /// First error waiting for processes, validating files or streaming. Earlier callbacks may have completed.
    pub export: io::Result<()>,
    /// Result of the final stop and workspace cleanup attempt.
    pub cleanup: io::Result<()>,
}

impl OutputReport {
    pub(crate) fn new() -> Self {
        Self {
            reason: None,
            status: None,
            files: 0,
            bytes: 0,
            missing: Vec::new(),
            export: Ok(()),
            cleanup: Ok(()),
        }
    }

    pub(crate) fn collect(
        &mut self,
        root: &Path,
        policy: &OutputPolicy<'_>,
        deadline: &Deadline<'_>,
        mut consume: impl FnMut(&Path, u64, &mut dyn Read) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(ExitReason::Exited(status)) = self.reason else {
            return Err(io::ErrorKind::PermissionDenied.into());
        };
        let mut walk = Walk::new(root)?;
        for (index, rule) in policy.rules.iter().enumerate() {
            if !status.success() && !rule.diagnostics {
                continue;
            }
            let depth = rule.extensions.map(|_| policy.max_depth);
            let found = walk.visit(
                rule.path,
                depth,
                || deadline.check(),
                |name, mut file, size| {
                    if !rule.matches(name) {
                        return Ok(());
                    }
                    if self.files >= policy.max_files
                        || size > policy.max_file_bytes
                        || size > policy.max_total_bytes - self.bytes
                    {
                        return Err(io::ErrorKind::FileTooLarge.into());
                    }
                    deadline.stream(&mut file, size, |reader| consume(name, size, reader))?;
                    self.files += 1;
                    self.bytes += size;
                    Ok(())
                },
            )?;
            if !found {
                self.missing.push(index);
            }
        }
        deadline.check()
    }
}
