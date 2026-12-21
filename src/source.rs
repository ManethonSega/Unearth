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
    file: File,
    #[cfg(target_os = "linux")]
    broker: Option<std::sync::Mutex<()>>,
    /// Total readable size in bytes.
    pub size: u64,
}

impl Source {
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    /// Reject a destination that resolves to the already-open source.
    pub fn check_output_path(&self, path: &Path) -> Result<()> {
        if let Some(target) = existing_file(path)? {
            reject_alias(&self.file, &target)?;
        }
        Ok(())
    }

    /// Publish output metadata without truncating any existing file.
    pub fn write_sidecar(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.check_output_path(path)?;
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
            file,
            size,
            #[cfg(target_os = "linux")]
            broker: None,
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
            file,
            size,
            broker: Some(std::sync::Mutex::new(())),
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
            let _guard = lock
                .lock()
                .map_err(|_| anyhow::anyhow!("broker lock poisoned"))?;
            let n = usize::try_from(self.size.saturating_sub(offset))
                .unwrap_or(usize::MAX)
                .min(buf.len());
            let mut socket = &self.file;
            for (i, chunk) in buf[..n].chunks_mut(1024 * 1024).enumerate() {
                let at = offset + i as u64 * 1024 * 1024;
                socket
                    .write_all(&at.to_ne_bytes())
                    .context("broker offset")?;
                socket
                    .write_all(&(chunk.len() as u64).to_ne_bytes())
                    .context("broker length")?;
                socket
                    .read_exact(chunk)
                    .context("broker response truncated")?;
            }
            return Ok(n);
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
