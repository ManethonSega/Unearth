//! Read-only access to the device or image we are recovering from.
//!
//! The source is **never** written to. We open it read-only and only ever
//! issue positioned reads, so running the tool against a live device cannot
//! modify it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{bail, Context, Result};

/// A read-only handle to a block device or disk image.
pub struct Source {
    #[cfg(windows)]
    pub(crate) path: std::path::PathBuf,
    #[cfg(windows)]
    pub(crate) disk: Option<crate::image::windows::Disk>,
    #[cfg(target_os = "linux")]
    pub(crate) protected: bool,
    file: File,
    #[cfg(target_os = "linux")]
    broker: Option<std::sync::Mutex<BrokerPage>>,
    /// Total readable size in bytes.
    pub size: u64,
}

// A single private page of supervisor-verified bytes, relative to the selected
// slice. The supervisor independently checks the grant even on cache hits and
// refuses results on revocation or source identity changes.
#[cfg(target_os = "linux")]
const BROKER_PAGE: usize = 64 * 1024;
#[cfg(target_os = "linux")]
#[derive(Default)]
struct BrokerPage {
    start: u64,
    bytes: Vec<u8>,
}
#[cfg(target_os = "linux")]
impl BrokerPage {
    fn read(
        &mut self,
        size: u64,
        offset: u64,
        buf: &mut [u8],
        mut fetch: impl FnMut(u64, &mut [u8]) -> Result<()>,
    ) -> Result<usize> {
        let n = usize::try_from(size.saturating_sub(offset))
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let mut done = 0;
        while done < n {
            let at = offset + done as u64;
            let left = n - done;
            if left >= BROKER_PAGE {
                let take = left.min(1024 * 1024);
                if let Err(e) = fetch(at, &mut buf[done..done + take]) {
                    self.bytes.clear();
                    return Err(e);
                }
                done += take;
            } else {
                let base = at / BROKER_PAGE as u64 * BROKER_PAGE as u64;
                if self.bytes.is_empty() || self.start != base {
                    let mut page = vec![0; (size - base).min(BROKER_PAGE as u64) as usize];
                    if let Err(e) = fetch(base, &mut page) {
                        self.bytes.clear();
                        return Err(e);
                    }
                    self.start = base;
                    self.bytes = page;
                }
                let within = (at - base) as usize;
                let take = left.min(self.bytes.len() - within);
                buf[done..done + take].copy_from_slice(&self.bytes[within..within + take]);
                done += take;
            }
        }
        Ok(n)
    }
}

impl Source {
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    #[cfg(windows)]
    pub(crate) fn lock_scan_input(&self) -> Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        let guard = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&self.path)?;
        if same_file::Handle::from_file(guard.try_clone()?)?
            != same_file::Handle::from_file(self.file.try_clone()?)?
        {
            bail!("scan input was replaced");
        }
        Ok(guard)
    }

    /// Scan keys must distinguish independent files even when Windows copies
    /// retain timestamps. Do not change legacy v2 imaging stamp serialization.
    pub(crate) fn scan_stamp(&self) -> Result<String> {
        let stamp = file_stamp(&self.file)?;
        #[cfg(windows)]
        {
            let info = winapi_util::file::information(&self.file)?;
            let volume = info.volume_serial_number();
            let index = info.file_index();
            if volume == 0 || index == 0 || !winapi_util::file::typ(&self.file)?.is_disk() {
                bail!("scan checkpoint requires an identifiable Windows disk file");
            }
            let path = fs::canonicalize(&self.path)?;
            Ok(format!("win:{volume}:{index}:{stamp}:{path:?}"))
        }
        #[cfg(not(windows))]
        Ok(stamp)
    }

    /// Reject a destination that resolves to the already-open source.
    pub fn check_output_path(&self, path: &Path) -> Result<()> {
        #[cfg(windows)]
        if self.disk.is_some() {
            crate::image::windows::ordinary_path(path)?;
            existing_file(path)?;
            return Ok(());
        }
        if let Some(target) = existing_file(path)? {
            reject_alias(&self.file, &target)?;
        }
        Ok(())
    }

    /// Publish output metadata without truncating any existing file.
    pub fn write_sidecar(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.check_output_path(path)?;
        #[cfg(target_os = "linux")]
        let guarded = self.protected;
        #[cfg(windows)]
        let guarded = self.disk.is_some();
        #[cfg(any(target_os = "linux", windows))]
        if guarded {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
            tmp.write_all(bytes)?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(path).map_err(|e| e.error)?;
            #[cfg(unix)]
            File::open(parent)?.sync_all()?;
            return Ok(());
        }
        replace_checkpoint(path, bytes)
    }

    /// Open `path` read-only and determine its size.
    ///
    /// Works for both regular image files and block devices. Block devices
    /// report a length of `0` through `metadata()`, so we fall back to seeking
    /// to the end to discover the real size.
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .open(path)
            .with_context(|| format!("opening source {} (read-only)", path.display()))?;

        let meta_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let size = if meta_len > 0 {
            meta_len
        } else {
            // Block devices: discover size by seeking to the end.
            file.seek(SeekFrom::End(0))
                .with_context(|| format!("determining size of {}", path.display()))?
        };

        if size == 0 {
            anyhow::bail!(
                "{} reports a size of 0 bytes; nothing to scan",
                path.display()
            );
        }

        Ok(Source {
            #[cfg(windows)]
            path: path.to_owned(),
            #[cfg(windows)]
            disk: None,
            #[cfg(target_os = "linux")]
            protected: false,
            file,
            size,
            #[cfg(target_os = "linux")]
            broker: None,
        })
    }

    /// Open an already read-only Windows whole disk with a verified identity.
    #[cfg(windows)]
    pub fn open_protected(path: &Path) -> Result<Self> {
        let (file, disk) = crate::image::windows::open_disk(path)?;
        Ok(Self {
            path: path.to_owned(),
            size: disk.size,
            file,
            disk: Some(disk),
        })
    }

    /// Claim a whole Linux disk without granting write access. Kernel
    /// exclusivity rejects mounted/busy media. Imaging also checks sysfs.
    #[cfg(target_os = "linux")]
    pub fn open_protected(path: &Path) -> Result<Self> {
        use rustix::fs::{open, Mode, OFlags};
        use std::os::unix::fs::FileTypeExt;
        if !fs::metadata(path)?.file_type().is_block_device() {
            bail!("--guarded-device requires a Linux block device");
        }
        let mut file = File::from(
            open(
                path,
                OFlags::RDONLY | OFlags::EXCL | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .context("claiming the unmounted source exclusively, read-only")?,
        );
        if !file.metadata()?.file_type().is_block_device() {
            bail!("source changed while opening");
        }
        let size = file.seek(SeekFrom::End(0))?;
        Ok(Source {
            file,
            size,
            broker: None,
            protected: true,
        })
    }

    /// Adopt a duplicate of the dedicated Linux socket provided as stdin.
    /// No raw descriptor ownership or unsafe code; the image stays in the supervisor.
    #[cfg(target_os = "linux")]
    pub fn from_broker(size: u64) -> Result<Self> {
        use std::os::fd::AsFd;
        use std::os::unix::fs::FileTypeExt;
        if !(512..=4 * 1024u64.pow(4)).contains(&size) || !size.is_multiple_of(512) {
            bail!("invalid broker size");
        }
        let file = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        if !file.metadata()?.file_type().is_socket() {
            bail!("broker stdin must be a socket");
        }
        Ok(Source {
            #[cfg(target_os = "linux")]
            protected: false,
            file,
            size,
            broker: Some(std::sync::Mutex::new(BrokerPage::default())),
        })
    }

    /// Read up to `buf.len()` bytes starting at absolute `offset`.
    ///
    /// Returns the number of bytes actually read, which may be short at the end
    /// of the device. Uses positioned reads so it does not disturb (or depend
    /// on) the file's seek cursor.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        #[cfg(target_os = "linux")]
        if let Some(lock) = &self.broker {
            use std::io::Read;
            let mut page = lock
                .lock()
                .map_err(|_| anyhow::anyhow!("broker lock poisoned"))?;
            let mut socket = &self.file;
            return page.read(self.size, offset, buf, |at, chunk| {
                socket
                    .write_all(&at.to_ne_bytes())
                    .context("broker offset")?;
                socket
                    .write_all(&(chunk.len() as u64).to_ne_bytes())
                    .context("broker length")?;
                socket
                    .read_exact(chunk)
                    .context("broker response truncated")
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let mut total = 0;
            while total < buf.len() {
                match self.file.read_at(&mut buf[total..], offset + total as u64) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e).context("reading from source"),
                }
            }
            Ok(total)
        }
        #[cfg(not(unix))]
        {
            use std::io::Read;
            // Fall back to seek + read on non-unix platforms. This needs &mut,
            // so clone a handle to keep `read_at` taking &self.
            let mut f = self.file.try_clone().context("cloning source handle")?;
            f.seek(SeekFrom::Start(offset)).context("seeking source")?;
            let mut total = 0;
            while total < buf.len() {
                match f.read(&mut buf[total..]) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e).context("reading from source"),
                }
            }
            Ok(total)
        }
    }
}

pub(crate) fn existing_file(path: &Path) -> Result<Option<File>> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(
            File::open(path).with_context(|| format!("checking {}", path.display()))?,
        )),
        Ok(_) => bail!(
            "output path must refer to a regular file: {}",
            path.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("checking {}", path.display())),
    }
}

pub(crate) fn reject_alias(first: &File, second: &File) -> Result<()> {
    let a = first.metadata()?;
    let b = second.metadata()?;
    // Alternate Unix device nodes for the same underlying disk can have
    // different filesystem inode numbers.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if a.file_type().is_block_device()
            && b.file_type().is_block_device()
            && a.rdev() == b.rdev()
        {
            bail!("source and destination identify the same device");
        }
    }
    if b.is_file()
        && a.is_file()
        && same_file::Handle::from_file(first.try_clone()?)?
            == same_file::Handle::from_file(second.try_clone()?)?
    {
        bail!("source and destination identify the same file");
    }
    Ok(())
}

/// Reject duplicate destinations, including two spellings of a new path.
pub fn check_distinct_paths(first: &Path, second: &Path) -> Result<()> {
    if first == second {
        bail!("output paths identify the same file");
    }
    let normalized = |path: &Path| {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        Some(
            fs::canonicalize(parent.unwrap_or_else(|| Path::new(".")))
                .ok()?
                .join(path.file_name()?),
        )
    };
    if let (Some(a), Some(b)) = (normalized(first), normalized(second)) {
        #[cfg(windows)]
        if a.to_string_lossy().to_uppercase() == b.to_string_lossy().to_uppercase() {
            bail!("output paths identify the same Windows file");
        }
        if a == b {
            bail!("output paths identify the same file");
        }
    }
    if let (Some(a), Some(b)) = (existing_file(first)?, existing_file(second)?) {
        reject_alias(&a, &b)?;
    }
    Ok(())
}

/// A persistent filesystem stamp for automatic resume. Device nodes cannot
/// establish media identity and are deliberately ineligible.
pub(crate) fn file_stamp(file: &File) -> Result<String> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        bail!("safe resume requires a regular file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!(
            "{}:{}:{}:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec()
        ))
    }
    #[cfg(not(unix))]
    {
        use std::time::UNIX_EPOCH;
        let created = meta.created()?.duration_since(UNIX_EPOCH)?.as_nanos();
        let modified = meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos();
        Ok(format!("{}:{}:{}", meta.len(), created, modified))
    }
}

/// Replace a checkpoint atomically after its contents are durable.
pub(crate) fn replace_checkpoint(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod broker_tests {
    use super::*;
    #[test]
    fn broker_page_bounds_cache_and_failed_refill() {
        let size = (BROKER_PAGE * 2 + 512) as u64;
        let mut page = BrokerPage::default();
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let mut calls = Vec::new();
        let mut fetch = |offset: u64, buf: &mut [u8]| {
            assert!(offset + buf.len() as u64 <= size && buf.len() <= 1024 * 1024);
            calls.push((offset, buf.len()));
            buf.copy_from_slice(&data[offset as usize..offset as usize + buf.len()]);
            Ok(())
        };
        let mut out = [0; 32];
        assert_eq!(page.read(size, 3, &mut out, &mut fetch).unwrap(), 32);
        assert_eq!(out, &data[3..35]);
        assert_eq!(page.read(size, 7, &mut out, &mut fetch).unwrap(), 32);
        assert_eq!(out, &data[7..39]);
        assert_eq!(
            page.read(size, (BROKER_PAGE - 16) as u64, &mut out, &mut fetch)
                .unwrap(),
            32
        );
        assert_eq!(out, &data[BROKER_PAGE - 16..BROKER_PAGE + 16]);
        assert_eq!(page.read(size, size - 3, &mut out, &mut fetch).unwrap(), 3);
        assert_eq!(&out[..3], &data[size as usize - 3..]);
        assert_eq!(page.read(size, size, &mut out, &mut fetch).unwrap(), 0);
        let mut direct = vec![0; BROKER_PAGE];
        assert_eq!(
            page.read(size, 512, &mut direct, &mut fetch).unwrap(),
            BROKER_PAGE
        );
        assert_eq!(direct, &data[512..512 + BROKER_PAGE]);
        assert_eq!(
            calls,
            vec![
                (0, BROKER_PAGE),
                (BROKER_PAGE as u64, BROKER_PAGE),
                (2 * BROKER_PAGE as u64, 512),
                (512, BROKER_PAGE)
            ]
        );
        let failed = page.read(size, 0, &mut out, |_, _| bail!("short response"));
        assert!(failed.is_err() && page.bytes.is_empty());
    }
}
