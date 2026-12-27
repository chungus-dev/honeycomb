use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use honeycomb_core::{FileArea, StagedFile};

use super::{Files, path};
use crate::local_path;

impl Files {
    pub(crate) fn stage(
        &self,
        executable: &Path,
        files: &[StagedFile<'_>],
        mut budget: u64,
        disk: crate::disk::Limits,
    ) -> io::Result<(PathBuf, u64)> {
        local_path::destination(executable)?;
        if !files
            .iter()
            .any(|file| file.area == FileArea::Build && file.destination == executable)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Missing build entry point",
            ));
        }

        let mut data_left = disk.max_bytes();
        for file in files {
            local_path::destination(file.destination)?;
            let directory = match file.area {
                FileArea::Build => &self.build,
                FileArea::Input => &self.input,
                FileArea::Data => &self.data,
            };
            let target = directory.join(file.destination);
            let source = path::source(file.source)?;
            let size = source.metadata()?.len();
            budget = budget.checked_sub(size).ok_or_else(|| {
                io::Error::new(io::ErrorKind::FileTooLarge, "Session copy budget exceeded")
            })?;

            if file.area == FileArea::Data {
                data_left = data_left
                    .checked_sub(size)
                    .ok_or(io::ErrorKind::FileTooLarge)?;
            }
            disk.check_space(directory, size)?;
            // Only the host can populate these fresh directories before process creation.
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut output = File::create_new(target)?;
            disk.copy(directory, &source, &mut output, size)?;
            if source.metadata()?.len() != size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Source size changed",
                ));
            }
        }
        Ok((self.build.join(executable), budget))
    }
}
