use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use honeycomb_core::{FileArea, Protocol, Route, RouteScope, StagedFile, worker};

use crate::files::{cache::Cache, path};
use crate::{Blob, CachedBlob, WindowsSandbox, WindowsSession, manifest, process};

const WORKER: &str = "content.exe";

/// Cache capacity and per-operation limits for content workers.
#[derive(Clone, Copy, Debug)]
pub struct ContentLimits {
    /// Maximum total size of indexed objects.
    pub cache_bytes: u64,
    /// Maximum size of a single download.
    pub download_bytes: u64,
    /// Maximum expanded size, counting repeated entries.
    pub unpack_bytes: u64,
    /// Maximum number of entries in one archive.
    pub entries: u32,
    /// Per worker, starting after launch.
    pub timeout: Duration,
}

/// One HTTPS origin and request selected by the host. No cookies or credentials.
pub struct Download<'a> {
    /// Resolved address and port for the broker.
    pub target: SocketAddr,
    /// DNS name for CONNECT, TLS verification and the HTTP Host header.
    pub hostname: &'a str,
    /// Request path beginning with a slash.
    pub path: &'a str,
    /// A host-controlled DER root replaces the public roots for this request.
    pub private_root: Option<&'a Path>,
}

/// Exclusive writer to the application object cache.
pub struct ContentStore {
    host: WindowsSandbox,
    cache: Cache,
    worker: PathBuf,
    transport: PathBuf,
    limits: ContentLimits,
    timeout_ms: u32,
}

impl ContentStore {
    /// Both images must be verified and protected by the trusted host.
    ///
    /// # Errors
    /// Fails for invalid limits, unsafe paths or another writer.
    pub fn open(
        host: &WindowsSandbox,
        worker: &Path,
        transport: &Path,
        limits: ContentLimits,
    ) -> io::Result<Self> {
        let timeout_ms = process::finite_timeout(limits.timeout)?;
        if limits.entries == 0 || limits.cache_bytes == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        crate::local_path::parse(worker)?;
        crate::local_path::parse(transport)?;
        Ok(Self {
            host: host.for_worker(),
            cache: Cache::open(&host.home, limits.cache_bytes, host.disk)?,
            worker: worker.to_owned(),
            transport: transport.to_owned(),
            limits,
            timeout_ms,
        })
    }

    /// Logical bytes and object count in the current cache index.
    #[must_use]
    pub fn usage(&self) -> crate::CacheUsage {
        self.cache.index.usage()
    }

    /// Indexed sizes and digests. Use lookup to validate contents before use.
    pub fn objects(&self) -> impl ExactSizeIterator<Item = Blob> + '_ {
        self.cache.index.objects()
    }

    /// Remove unpinned objects outside the retained set and return the number deleted.
    /// An empty set selects every unpinned object.
    ///
    /// # Errors
    /// Stops at an unsafe object or filesystem error. Earlier deletions remain committed.
    pub fn prune(&mut self, keep: &[Blob]) -> io::Result<usize> {
        self.cache.prune(keep)
    }

    /// Verify the cached bytes against the manifest and pin a matching object.
    /// A missing file releases its indexed space immediately.
    ///
    /// # Errors
    /// Rejects unreadable, modified, redirected or multiply linked objects.
    pub fn lookup(&mut self, blob: Blob) -> io::Result<Option<CachedBlob>> {
        self.cache.lookup(blob)
    }

    /// Delete one object and release its cache space.
    ///
    /// # Errors
    /// Fails if missing, pinned or unsafe to remove.
    pub fn remove(&mut self, blob: Blob) -> io::Result<()> {
        self.cache.remove(blob)
    }

    fn image(&self) -> StagedFile<'_> {
        StagedFile {
            source: &self.worker,
            destination: Path::new(WORKER),
            area: FileArea::Build,
        }
    }

    // The staged image, worker output and pending cache objects coexist until import.
    fn worker_budget(
        &self,
        files: &[StagedFile<'_>],
        extra: Option<&Path>,
        pending: u64,
    ) -> io::Result<(u64, u64)> {
        self.cache.check_capacity(pending)?;
        let staged = copy_size(files, extra)?;
        let available = self
            .host
            .disk
            .available(&self.host.home)?
            .checked_sub(staged)
            .and_then(|left| left.checked_sub(pending))
            .filter(|&left| left >= pending)
            .ok_or(io::ErrorKind::StorageFull)?;
        if pending > self.host.disk.max_bytes() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok((staged, available.min(self.host.disk.max_bytes())))
    }

    fn start_worker(
        &self,
        files: &[StagedFile<'_>],
        arguments: &[&str],
        budget: u64,
        route: Option<&Route>,
    ) -> io::Result<WindowsSession> {
        let transport = route
            .map(|target| honeycomb_transport::Policy::download(target, self.host.rates))
            .transpose()?
            .map(|policy| (self.transport.as_path(), policy));
        self.host
            .stage(Path::new(WORKER), files, budget, arguments, transport)
            .and_then(crate::session::SuspendedClient::start)
            .map_err(io::Error::other)
    }

    /// Import an opaque local object without parsing its contents on the host.
    ///
    /// # Errors
    /// Fails for unsafe sources, a digest mismatch or cache exhaustion.
    pub fn import(&mut self, blob: Blob, source: &Path) -> io::Result<CachedBlob> {
        if let Some(hit) = self.lookup(blob)? {
            return Ok(hit);
        }
        self.cache.publish(source, blob)
    }

    /// Reuse a verified object or fetch it through one Restricted CONNECT route.
    ///
    /// # Errors
    /// Fails on policy, transfer, size, hash or storage errors.
    pub fn fetch(&mut self, blob: Blob, request: &Download<'_>) -> io::Result<CachedBlob> {
        if let Some(hit) = self.lookup(blob)? {
            return Ok(hit);
        }
        if blob.bytes > self.limits.download_bytes {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let host = request.hostname;
        let port = request.target.port().to_string();
        worker::validate_download(host, &port, request.path)?;

        let mut files = vec![self.image()];
        let trust = if let Some(source) = request.private_root {
            files.push(StagedFile {
                source,
                destination: Path::new(worker::ROOT_CERT),
                area: FileArea::Input,
            });
            worker::PRIVATE
        } else {
            worker::PUBLIC
        };
        let route = Route {
            scope: RouteScope::Public,
            target: request.target,
            protocol: Protocol::Connect(format!("{host}:{port}")),
            slots: 1,
        };
        let (budget, _) = self.worker_budget(&files, Some(&self.transport), blob.bytes)?;
        let session = self.start_worker(
            &files,
            &[
                worker::FETCH,
                host,
                &port,
                request.path,
                &blob.bytes.to_string(),
                trust,
            ],
            budget,
            Some(&route),
        )?;
        session.finish_output(self.timeout_ms, |root| {
            self.cache.publish(&root.join(worker::PAYLOAD), blob)
        })
    }

    /// Expand a ZIP offline. Only manifest digests can be promoted to the cache.
    /// Existing verified objects are returned in manifest order without unpacking.
    ///
    /// # Errors
    /// Fails if the manifest, archive, worker or resulting object is invalid.
    pub fn unpack(
        &mut self,
        package: &CachedBlob,
        expected: &[Blob],
    ) -> io::Result<Vec<CachedBlob>> {
        let unique = manifest::unique(expected, self.limits.entries, self.limits.unpack_bytes)?;
        let mut objects = BTreeMap::new();
        let mut missing = Vec::new();
        for blob in unique {
            if let Some(hit) = self.lookup(blob)? {
                objects.insert(blob.sha256, hit);
            } else {
                missing.push(blob);
            }
        }
        if !missing.is_empty() {
            let files = [self.image(), package.input(Path::new(worker::PACKAGE))];
            let (budget, available) =
                self.worker_budget(&files, None, missing.iter().map(|b| b.bytes).sum())?;
            let session = self.start_worker(
                &files,
                &[
                    worker::UNPACK,
                    &self.limits.entries.to_string(),
                    &self.limits.unpack_bytes.min(available).to_string(),
                ],
                budget,
                None,
            )?;
            session.finish_output(self.timeout_ms, |root| {
                self.cache.import_batch(root, &missing, &mut objects)
            })?;
        }
        expected
            .iter()
            .map(|blob| {
                objects
                    .get(&blob.sha256)
                    .cloned()
                    .ok_or_else(|| io::ErrorKind::NotFound.into())
            })
            .collect()
    }
}

fn copy_size(files: &[StagedFile<'_>], extra: Option<&Path>) -> io::Result<u64> {
    files
        .iter()
        .map(|f| f.source)
        .chain(extra)
        .try_fold(0u64, |sum, path| {
            let size = path::source(path)?.metadata()?.len();
            sum.checked_add(size)
                .ok_or_else(|| io::ErrorKind::FileTooLarge.into())
        })
}

#[cfg(test)]
#[path = "../tests/unit/content.rs"]
mod tests;
