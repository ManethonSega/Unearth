//! Robust, read-only disk imaging.
//!
//! The safest way to recover a failing drive is to copy it once, then work on
//! the copy — every later scan reads the image instead of stressing the dying
//! hardware again. This module does that copy:
//!
//! - **read-only** source access (same guarantee as the rest of the tool),
//! - **bad-sector tolerance**: a block that fails to read is retried at sector
//!   granularity; sectors that still fail are left as holes and recorded, so one
//!   unreadable spot does not abort the whole image,
//! - **sparse output**: runs of zero bytes are skipped, so an image of a
//!   mostly-empty drive stays small on a filesystem that supports holes,
//! - **resumable**: an optional map file records how far the copy got (and which
//!   regions were unreadable), persisted as it runs, so an interrupted copy of a
//!   multi-hour drive resumes instead of starting over.

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};

use crate::carver::ProgressSink;

mod checkpoint;
#[cfg(target_os = "linux")]
mod device;
#[cfg(windows)]
pub(crate) mod windows;
use crate::source::{
    check_distinct_paths, existing_file, file_stamp, reject_alias, replace_checkpoint, Source,
};
use checkpoint::{Pending, V3};
#[cfg(target_os = "linux")]
pub use device::image_device;
#[cfg(windows)]
pub use windows::image_device;

/// How much we attempt to read (and write) per iteration.
const IMAGE_CHUNK: usize = 4 * 1024 * 1024; // 4 MiB
/// Granularity at which a sparse run is detected and left as a hole. Small
/// enough to catch holes that do not align to the read chunk, large enough that
/// the zero check and the per-write overhead stay cheap.
const SPARSE_BLOCK: usize = 64 * 1024; // 64 KiB
/// Default bad-sector retry granularity.
pub const DEFAULT_SECTOR: u64 = 512;
/// Persist the map at least this often, so an abrupt kill loses little progress.
const MAP_FLUSH_INTERVAL: u64 = 64 * 1024 * 1024; // 64 MiB

/// Tunable knobs for an imaging run.
pub struct ImageOptions {
    /// Image file to create (overwritten if it exists).
    pub output: PathBuf,
    /// First source byte offset to copy.
    pub start: u64,
    /// Exclusive end offset; `None` means copy to the end of the device.
    pub end: Option<u64>,
    /// Skip runs of zero bytes, leaving holes in the output (a sparse image).
    pub sparse: bool,
    /// Granularity to fall back to when a larger read fails.
    pub sector_size: u64,
    /// Optional map/checkpoint file. When set, progress (high-water mark and
    /// unreadable regions) is written here as the copy runs, enabling `resume`.
    pub map: Option<PathBuf>,
    /// Resume from the map file if it exists: skip the bytes already copied and
    /// keep the previously-recorded unreadable regions. Requires the same
    /// `start`/`end` as the original run.
    pub resume: bool,
    /// Number of extra passes to re-read unreadable regions after the main copy.
    /// A failing drive sometimes returns data on a later attempt, so retrying
    /// salvages bytes the first pass had to zero-fill. `0` disables retrying.
    pub retries: u32,
}

impl Default for ImageOptions {
    fn default() -> Self {
        ImageOptions {
            output: PathBuf::new(),
            start: 0,
            end: None,
            sparse: true,
            sector_size: DEFAULT_SECTOR,
            map: None,
            resume: false,
            retries: 0,
        }
    }
}

/// A contiguous span of the source that could not be read.
pub struct BadRegion {
    /// Source offset where the unreadable span starts.
    pub offset: u64,
    /// Length of the unreadable span, in bytes.
    pub len: u64,
}

/// Outcome of an imaging run.
#[derive(Default)]
pub struct ImageStats {
    /// Total bytes in the copied range.
    pub bytes_total: u64,
    /// Bytes successfully read from the source and written to the image.
    pub bytes_copied: u64,
    /// Bytes left as holes because their sectors were unreadable.
    pub bytes_zeroed: u64,
    /// Bytes skipped as zero runs (only when `sparse`).
    pub bytes_sparse: u64,
    /// Unreadable spans, merged where contiguous.
    pub bad_regions: Vec<BadRegion>,
    /// Number of retry passes actually performed over unreadable regions.
    pub retry_passes: u32,
    /// Bytes salvaged by retry passes that the first pass had to zero-fill.
    pub bytes_recovered_retry: u64,
    /// Whether the run stopped early because cancellation was requested.
    pub cancelled: bool,
}

/// A positioned byte source. Abstracted so the bad-sector path can be tested
/// with an injected fault; [`Source`] is the production implementation.
pub trait BlockSource {
    #[cfg(windows)]
    fn backing_path(&self) -> Option<&std::path::Path> {
        None
    }
    fn size(&self) -> u64;
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize>;
    fn backing_file(&self) -> Option<&File> {
        None
    }
}

impl BlockSource for Source {
    #[cfg(windows)]
    fn backing_path(&self) -> Option<&std::path::Path> {
        Some(&self.path)
    }
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        Source::read_at(self, offset, buf).map_err(|e| std::io::Error::other(e.to_string()))
    }
    fn backing_file(&self) -> Option<&File> {
        Some(self.file())
    }
}

/// Copy `src` to `opts.output`, tolerating unreadable sectors.
pub fn image<S: BlockSource>(
    src: &S,
    opts: &ImageOptions,
    progress: &dyn ProgressSink,
) -> Result<ImageStats> {
    #[cfg(windows)]
    if src.backing_path().is_some_and(windows::device_path) {
        bail!("Windows disk imaging requires --guarded-device");
    }
    image_inner(src, opts, progress, None)
}

#[cfg(any(target_os = "linux", windows))]
fn media_samples(size: u64, read: impl Fn(u64, &mut [u8]) -> Result<()>) -> Result<String> {
    use crate::hash::{digest, to_hex, Sha256};
    const N: u64 = 64 * 1024;
    if size < 9 * N {
        bail!("insufficient media for fingerprints");
    }
    let mut buf = vec![0; N as usize];
    let mut h = Sha256::new();
    let mut informative = std::collections::BTreeSet::new();
    for i in 0..=8 {
        let offset = if i == 8 {
            size - N
        } else {
            ((size - N) / 8 * i) / N * N
        };
        read(offset, &mut buf).context("unreadable disk fingerprint")?;
        if buf.iter().any(|&v| v != buf[0]) {
            informative.insert(digest(&buf));
        }
        h.update(&offset.to_le_bytes());
        h.update(&buf);
    }
    if informative.len() < 2 {
        bail!("insufficient distinct media fingerprints");
    }
    Ok(to_hex(&h.finalize()))
}

struct Guard<'a> {
    stamp: String,
    check: &'a dyn Fn(bool) -> Result<()>,
    // Retain a lock across every atomic replacement, including compaction.
    owner: std::cell::RefCell<Option<File>>,
    output: &'a std::path::Path,
}

fn image_inner<S: BlockSource>(
    src: &S,
    opts: &ImageOptions,
    progress: &dyn ProgressSink,
    guard: Option<Guard<'_>>,
) -> Result<ImageStats> {
    let sector = opts.sector_size.clamp(1, IMAGE_CHUNK as u64);
    let end = opts.end.unwrap_or(src.size()).min(src.size());
    let start = opts.start.min(end);
    let total = end - start;
    #[cfg(windows)]
    {
        windows::ordinary_path(&opts.output)?;
        if let Some(path) = &opts.map {
            windows::ordinary_path(path)?;
        }
    }

    let source = src.backing_file();
    #[cfg(windows)]
    let source = source.filter(|_| guard.is_none());
    if let Some(parent) = opts.output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating image dir {}", parent.display()))?;
        }
    }
    if let Some(map) = &opts.map {
        check_distinct_paths(&opts.output, map)?;
        if let (Some(source), Some(sidecar)) = (source, existing_file(map)?) {
            reject_alias(source, &sidecar)?;
        }
    }
    if let (Some(source), Some(target)) = (source, existing_file(&opts.output)?) {
        reject_alias(source, &target)?;
    }
    #[cfg(windows)]
    let _claim = opts.map.as_deref().map(windows::claim).transpose()?;
    let source_stamp = match &guard {
        Some(g) => {
            (g.check)(false)?;
            Some(g.stamp.clone())
        }
        None => source.and_then(|file| file_stamp(file).ok()),
    };
    // Validate the actual opened handle before truncating or copying.
    let mut open = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    #[cfg(windows)]
    windows::protect_output(&mut open);
    let mut out = open
        .read(true)
        .write(true)
        .create_new(guard.is_some() && !opts.resume)
        .create(!opts.resume)
        .truncate(false)
        .open(&opts.output)
        .with_context(|| format!("opening image {}", opts.output.display()))?;
    if !out.metadata()?.is_file() {
        bail!("image destination must be a regular file");
    }
    out.try_lock()
        .context("locking image output for exclusive use")?;
    if let Some(source) = source {
        reject_alias(source, &out)?;
    }
    #[cfg(windows)]
    let saved_map = if opts.resume {
        Some(windows::load_map(
            opts.map.as_deref().context("resume requires a map")?,
        )?)
    } else {
        None
    };
    #[cfg(windows)]
    let windows_source = windows::protect_source(
        src,
        opts,
        &out,
        guard.is_some(),
        saved_map.as_ref().is_some_and(|saved| saved.id.is_none()),
    )?;
    #[cfg(windows)]
    if windows_source.is_some() && !opts.resume {
        let map = opts.map.as_deref().context("missing Windows map")?;
        match fs::symlink_metadata(map) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => bail!("use a new Windows map path or resume the existing image"),
        }
    }
    let checkpoint = Checkpoint {
        #[cfg(windows)]
        windows_map: std::cell::RefCell::new(saved_map.as_ref().and_then(|saved| saved.id.clone())),
        #[cfg(windows)]
        windows_source,
        #[cfg(windows)]
        windows_paths: Some((src.backing_path(), &opts.output)),
        guard: guard.as_ref(),
        map: opts.map.as_deref(),
        source,
        source_stamp: source_stamp.as_deref(),
        start,
        end,
    };
    if let Some(map) = checkpoint.map {
        if let Some(sidecar) = existing_file(map)? {
            reject_alias(&out, &sidecar)?;
        }
    }
    let mut v3 = None;
    let mut replayed = 0;
    let (resume_from, mut bad) = if opts.resume {
        let path = checkpoint.map.context("resume requires a map")?;
        if checkpoint.source_stamp.is_none() {
            bail!("safe resume requires an identifiable regular-file source");
        }
        #[cfg(not(windows))]
        if let Some(g) = &guard {
            let owned = File::open(path)?;
            owned.try_lock().context("locking guarded map")?;
            g.owner.replace(Some(owned));
            checkpoint.check(&out)?;
        }
        #[cfg(windows)]
        let bytes = saved_map
            .with_context(|| format!("missing map {}", path.display()))?
            .bytes;
        #[cfg(not(windows))]
        let bytes = fs::read(path)?;
        if !bytes.starts_with(MAP_HEADER.as_bytes()) {
            let mut saved = V3::decode(&bytes, start, end)?;
            // Perform every identity/content check before mutating image or map.
            saved.verify(&checkpoint, &out)?;
            if saved.pos < end {
                // Skipped zero runs and unreadable sectors must never retain
                // stale bytes from beyond the durable high-water mark.
                out.set_len(saved.pos - start)?;
                out.set_len(total)?;
            }
            if saved.has_pending() {
                replayed = saved.replay(&checkpoint, &mut out)?;
            }
            let result = (saved.pos, saved.bad.clone());
            v3 = Some(saved);
            result
        } else {
            if guard.is_some() {
                bail!("guarded device resume requires a verified v3 map");
            }
            // Existing v2 maps keep their original strict stamp semantics.
            let saved = parse_map(std::str::from_utf8(&bytes)?, start, end)?;
            if Some(saved.source.as_str()) != checkpoint.source_stamp
                || saved.output != file_stamp(&out)?
                || out.metadata()?.len() != total
            {
                bail!("image map does not match the source or the saved output");
            }
            #[cfg(windows)]
            {
                checkpoint::verify_source_bytes(&checkpoint, &out, saved.pos, &saved.bad, None)?;
                checkpoint.check(&out)?;
            }
            (saved.pos, saved.bad)
        }
    } else {
        let required = guard.is_some();
        #[cfg(windows)]
        let required = required || checkpoint.windows_source.is_some();
        if required {
            checkpoint.check(&out)?;
            v3 = Some(V3::new(&checkpoint, &out)?);
        } else if checkpoint.map.is_some() && checkpoint.source_stamp.is_some() {
            v3 = V3::new(&checkpoint, &out).ok();
        }
        out.set_len(0)?;
        out.set_len(total)
            .with_context(|| format!("sizing image {}", opts.output.display()))?;
        if let Some(state) = v3.as_mut() {
            // Make the destination directory entry durable too, even if
            // the map is on a different filesystem.
            #[cfg(unix)]
            File::open(
                opts.output
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new(".")),
            )?
            .sync_all()?;
            state.save_progress(&checkpoint, &out, start, &[])?;
        } else {
            checkpoint.save(&out, start, &[])?;
        }
        (start, Vec::new())
    };

    let mut stats = ImageStats {
        bytes_total: total,
        bytes_copied: replayed,
        bytes_recovered_retry: replayed,
        // Account for unreadable bytes carried over from a prior run.
        bytes_zeroed: bad.iter().map(|&(_, len)| len).sum(),
        ..Default::default()
    };
    let mut buf = vec![0u8; IMAGE_CHUNK];

    progress.begin(total);
    let mut abs = resume_from;
    // A cancelled v3 map can end inside a span. Realign once so later
    // healthy checkpoints can use the incremental journal again.
    let mut last_flush = if v3.is_some() {
        abs - (abs - start) % MAP_FLUSH_INTERVAL
    } else {
        abs
    };
    while abs < end {
        if progress.cancelled() {
            stats.cancelled = true;
            break;
        }
        let mut want = (end - abs).min(IMAGE_CHUNK as u64) as usize;
        if v3.is_some() {
            want = want.min((MAP_FLUSH_INTERVAL - (abs - last_flush)) as usize);
        }
        match src.read_at(abs, &mut buf[..want]) {
            Ok(0) => bail!("source ended before the requested imaging range"),
            Ok(n) => {
                write_region(&mut out, abs - start, &buf[..n], opts.sparse, &mut stats)?;
                abs += n as u64;
            }
            Err(_) => {
                if let Some(g) = &guard {
                    (g.check)(false)?;
                }
                // The block read failed; recover the good sectors around the
                // bad one by retrying at sector granularity.
                let block_end = abs + want as u64;
                let mut pos = abs;
                while pos < block_end {
                    let len = sector.min(block_end - pos) as usize;
                    match src.read_at(pos, &mut buf[..len]) {
                        Ok(n) if n > 0 => {
                            write_region(
                                &mut out,
                                pos - start,
                                &buf[..n],
                                opts.sparse,
                                &mut stats,
                            )?;
                            pos += n as u64;
                        }
                        _ => {
                            // Unreadable: leave a hole and record it.
                            bad.push((pos, len as u64));
                            stats.bytes_zeroed += len as u64;
                            pos += len as u64;
                        }
                    }
                }
                abs = block_end;
            }
        }
        progress.update(abs - start);

        // Checkpoint periodically so an abrupt kill loses little progress.
        if checkpoint.map.is_some() && abs - last_flush >= MAP_FLUSH_INTERVAL {
            save_progress(&checkpoint, &mut v3, &out, abs, &merge_regions(&bad))?;
            last_flush = abs;
        }
    }

    // Retry passes: re-read the regions that failed, in case the drive returns
    // data on a later attempt. Skipped if the main copy was cancelled.
    if !stats.cancelled && opts.retries > 0 && !bad.is_empty() {
        if let Some(state) = v3.as_mut() {
            // The complete first pass must be durable before any in-place
            // retry. Each retry transaction durably records its redo bytes.
            state.save_progress(&checkpoint, &out, abs, &merge_regions(&bad))?;
            retry_v3(
                src,
                opts,
                &mut out,
                sector,
                state,
                &mut stats,
                progress,
                &checkpoint,
            )?;
            bad = state.bad.clone();
        } else {
            retry_bad_regions(
                src,
                opts,
                &mut out,
                sector,
                start,
                &mut bad,
                &mut stats,
                progress,
                &checkpoint,
            )?;
        }
    }

    out.flush().context("flushing image")?;
    progress.finish(abs - start);

    stats.bad_regions = merge_regions(&bad);
    // Always leave an up-to-date map (covers completion and cancellation).
    save_progress(&checkpoint, &mut v3, &out, abs, &stats.bad_regions)?;
    Ok(stats)
}

fn save_progress(
    cp: &Checkpoint<'_>,
    v3: &mut Option<V3>,
    out: &File,
    pos: u64,
    bad: &[BadRegion],
) -> Result<()> {
    match v3 {
        Some(state) => state.save_progress(cp, out, pos, bad),
        None => cp.save(out, pos, bad),
    }
}

#[allow(clippy::too_many_arguments)]
fn retry_v3<S: BlockSource>(
    src: &S,
    opts: &ImageOptions,
    out: &mut File,
    sector: u64,
    state: &mut V3,
    stats: &mut ImageStats,
    progress: &dyn ProgressSink,
    cp: &Checkpoint<'_>,
) -> Result<()> {
    let mut buf = vec![0; IMAGE_CHUNK];
    for _ in 0..opts.retries {
        if state.bad.is_empty() {
            break;
        }
        let mut recovered = 0;
        let mut pending: Vec<Pending> = Vec::new();
        let mut pending_len = 0usize;
        let mut chunk_end = 0;
        'regions: for (off, len) in state.bad.clone() {
            let end = off + len;
            let mut pos = off;
            while pos < end {
                if progress.cancelled() {
                    stats.cancelled = true;
                    break 'regions;
                }
                // Coalesce scattered successful sectors within the same hash
                // span. Limit the redo payload to IMAGE_CHUNK bytes.
                if pos >= chunk_end || pending_len == IMAGE_CHUNK {
                    recovered += state.commit_retry(cp, out, std::mem::take(&mut pending))?;
                    pending_len = 0;
                    chunk_end = state.retry_span_end(pos);
                }
                let want = sector
                    .min(end - pos)
                    .min(chunk_end - pos)
                    .min((IMAGE_CHUNK - pending_len) as u64) as usize;
                match src.read_at(pos, &mut buf[..want]) {
                    Ok(n) if n > 0 && n <= want => {
                        if let Some(last) = pending
                            .last_mut()
                            .filter(|p| p.offset + p.bytes.len() as u64 == pos)
                        {
                            last.bytes.extend_from_slice(&buf[..n]);
                        } else {
                            pending.push(Pending {
                                offset: pos,
                                bytes: buf[..n].to_vec(),
                            });
                        }
                        pending_len += n;
                        pos += n as u64;
                    }
                    _ => pos += want as u64,
                }
            }
        }
        recovered += state.commit_retry(cp, out, pending)?;
        stats.bytes_copied += recovered;
        stats.bytes_recovered_retry += recovered;
        stats.bytes_zeroed = stats.bytes_zeroed.saturating_sub(recovered);
        if stats.cancelled {
            break;
        }
        stats.retry_passes += 1;
        if recovered == 0 {
            break;
        }
    }
    Ok(())
}

/// Re-read the currently-bad regions up to `opts.retries` times. Sectors that
/// now read are written and dropped from `bad`; sectors that still fail stay.
/// Stops early once nothing remains bad or a whole pass recovers nothing.
#[allow(clippy::too_many_arguments)]
fn retry_bad_regions<S: BlockSource>(
    src: &S,
    opts: &ImageOptions,
    out: &mut File,
    sector: u64,
    start: u64,
    bad: &mut Vec<(u64, u64)>,
    stats: &mut ImageStats,
    progress: &dyn ProgressSink,
    checkpoint: &Checkpoint<'_>,
) -> Result<()> {
    let end = opts.end.unwrap_or(src.size()).min(src.size());
    let mut buf = vec![0u8; IMAGE_CHUNK];
    'passes: for _ in 0..opts.retries {
        if bad.is_empty() {
            break;
        }
        let regions = merge_regions(bad);
        *bad = Vec::new();
        let mut recovered_any = false;
        for (ri, region) in regions.iter().enumerate() {
            let region_end = region.offset + region.len;
            let mut pos = region.offset;
            while pos < region_end {
                if progress.cancelled() {
                    stats.cancelled = true;
                    // Preserve this remainder and every region not yet retried.
                    bad.push((pos, region_end - pos));
                    for later in &regions[ri + 1..] {
                        bad.push((later.offset, later.len));
                    }
                    break 'passes;
                }
                let len = sector.min(region_end - pos) as usize;
                match src.read_at(pos, &mut buf[..len]) {
                    Ok(n) if n > 0 => {
                        // Retrying can overwrite bytes already present.
                        write_region(out, pos - start, &buf[..n], false, stats)?;
                        stats.bytes_zeroed = stats.bytes_zeroed.saturating_sub(n as u64);
                        stats.bytes_recovered_retry += n as u64;
                        recovered_any = true;
                        pos += n as u64;
                    }
                    _ => {
                        bad.push((pos, len as u64));
                        pos += len as u64;
                    }
                }
            }
        }
        stats.retry_passes += 1;
        // Persist progress after each pass so a later resume sees the smaller
        // set. The copy is complete, so the high-water mark is `end`.
        checkpoint.save(out, end, &merge_regions(bad))?;
        if !recovered_any {
            break; // no point trying again if a full pass salvaged nothing
        }
    }
    Ok(())
}

const MAP_HEADER: &str = "# unearth image map v2";

struct Checkpoint<'a> {
    #[cfg(windows)]
    windows_paths: Option<(Option<&'a std::path::Path>, &'a std::path::Path)>,
    #[cfg(windows)]
    windows_source: Option<File>,
    #[cfg(windows)]
    windows_map: std::cell::RefCell<Option<String>>,
    guard: Option<&'a Guard<'a>>,
    map: Option<&'a std::path::Path>,
    source: Option<&'a File>,
    source_stamp: Option<&'a str>,
    start: u64,
    end: u64,
}

impl Checkpoint<'_> {
    fn check(&self, out: &File) -> Result<()> {
        let Some(path) = self.map else { return Ok(()) };
        if let Some(g) = self.guard {
            (g.check)(false)?;
            if file_stamp(out)? != file_stamp(&File::open(g.output)?)? {
                bail!("guarded output was replaced");
            }
            #[cfg(not(windows))]
            if let Some(owned) = g.owner.borrow().as_ref() {
                if file_stamp(owned)? != file_stamp(&File::open(path)?)? {
                    bail!("guarded map was replaced");
                }
            } else if path.try_exists()? {
                bail!("guarded map already exists");
            }
        } else if let (Some(source), Some(stamp)) = (self.source, self.source_stamp) {
            if file_stamp(source)? != stamp {
                bail!("source changed during imaging");
            }
        }
        if let Some(sidecar) = existing_file(path)? {
            if let Some(source) = self.source {
                reject_alias(source, &sidecar)?;
            }
            reject_alias(out, &sidecar)?;
        }
        Ok(())
    }

    fn check_commit(&self, out: &File) -> Result<()> {
        self.check(out)?;
        if let Some(g) = self.guard {
            (g.check)(true)?;
        }
        Ok(())
    }

    fn save(&self, out: &File, pos: u64, bad: &[BadRegion]) -> Result<()> {
        let Some(path) = self.map else { return Ok(()) };
        self.check(out)?;
        out.sync_all()
            .context("persisting image before checkpoint")?;
        let mut text = format!(
            "{MAP_HEADER}\nsource {}\noutput {}\nstart {}\nend {}\npos {pos}\n",
            self.source_stamp.unwrap_or("-"),
            file_stamp(out)?,
            self.start,
            self.end
        );
        for region in bad {
            text.push_str(&format!("bad {} {}\n", region.offset, region.len));
        }
        replace_checkpoint(path, text.as_bytes())
            .with_context(|| format!("saving image map {}", path.display()))
    }
}

struct ImageMap {
    pos: u64,
    bad: Vec<(u64, u64)>,
    source: String,
    output: String,
}

fn parse_map(text: &str, start: u64, end: u64) -> Result<ImageMap> {
    let mut lines = text.lines();
    if lines.next() != Some(MAP_HEADER) {
        bail!("unsupported image map; use a new output and map for a fresh copy");
    }
    let mut field = |key| -> Result<&str> {
        let line = lines.next().context("incomplete image map")?;
        line.strip_prefix(key).context("invalid image map field")
    };
    let source = field("source ")?.to_owned();
    let output = field("output ")?.to_owned();
    let saved_start: u64 = field("start ")?.parse()?;
    let saved_end: u64 = field("end ")?.parse()?;
    let pos: u64 = field("pos ")?.parse()?;
    if (saved_start, saved_end) != (start, end) || !(start..=end).contains(&pos) {
        bail!("image map does not match the requested byte range");
    }
    let mut bad = Vec::new();
    let mut previous_end = start;
    for line in lines {
        let (off, len) = line
            .strip_prefix("bad ")
            .and_then(|record| record.split_once(' '))
            .context("invalid image map region")?;
        let off: u64 = off.parse()?;
        let len: u64 = len.parse()?;
        let region_end = off.checked_add(len).context("image map region overflow")?;
        if off < previous_end || region_end > pos || len == 0 {
            bail!("image map has an invalid unreadable region");
        }
        previous_end = region_end;
        bad.push((off, len));
    }
    Ok(ImageMap {
        pos,
        bad,
        source,
        output,
    })
}

/// Write one good span to the image at `out_off`. In sparse mode the span is
/// examined in [`SPARSE_BLOCK`] sub-blocks and any all-zero sub-block is left as
/// a hole, so holes that do not align to the read chunk are still found.
fn write_region(
    out: &mut File,
    out_off: u64,
    data: &[u8],
    sparse: bool,
    stats: &mut ImageStats,
) -> Result<()> {
    if !sparse {
        out.seek(SeekFrom::Start(out_off))
            .context("seeking image")?;
        out.write_all(data).context("writing image")?;
        stats.bytes_copied += data.len() as u64;
        return Ok(());
    }
    for (i, block) in data.chunks(SPARSE_BLOCK).enumerate() {
        if block.iter().all(|&b| b == 0) {
            stats.bytes_sparse += block.len() as u64;
            continue;
        }
        out.seek(SeekFrom::Start(out_off + (i * SPARSE_BLOCK) as u64))
            .context("seeking image")?;
        out.write_all(block).context("writing image")?;
        stats.bytes_copied += block.len() as u64;
    }
    Ok(())
}

/// Merge sectors that touch into single regions (they arrive in source order).
fn merge_regions(sectors: &[(u64, u64)]) -> Vec<BadRegion> {
    let mut out: Vec<BadRegion> = Vec::new();
    for &(off, len) in sectors {
        match out.last_mut() {
            Some(prev) if prev.offset + prev.len == off => prev.len += len,
            _ => out.push(BadRegion { offset: off, len }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::carver::NoProgress;
    use std::collections::HashSet;
    use std::sync::Mutex;

    /// An in-memory source that can be told to fail reads over a byte range, so
    /// the bad-sector path is exercised without real failing hardware.
    struct FaultySource {
        data: Vec<u8>,
        bad: std::ops::Range<u64>,
    }

    /// A source where each read overlapping `bad` fails the *first* time that
    /// exact offset is read and succeeds afterward — a flaky drive that returns
    /// data on a retry. Lets the retry-pass logic be tested deterministically.
    struct TransientSource {
        data: Vec<u8>,
        bad: std::ops::Range<u64>,
        attempted: Mutex<HashSet<u64>>,
    }

    impl BlockSource for TransientSource {
        fn size(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let len = buf.len() as u64;
            if offset < self.bad.end && offset + len > self.bad.start {
                // First attempt at this offset fails; later attempts succeed.
                if self.attempted.lock().unwrap().insert(offset) {
                    return Err(std::io::Error::other("EIO (transient)"));
                }
            }
            let start = offset as usize;
            let n = buf.len().min(self.data.len().saturating_sub(start));
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    impl BlockSource for FaultySource {
        fn size(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let len = buf.len() as u64;
            // Any overlap with the bad range fails the whole read, just like a
            // kernel EIO covering a request that spans an unreadable sector.
            if offset < self.bad.end && offset + len > self.bad.start {
                return Err(std::io::Error::other("EIO"));
            }
            let start = offset as usize;
            let n = (buf.len()).min(self.data.len().saturating_sub(start));
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    fn read_back(path: &std::path::Path) -> Vec<u8> {
        std::fs::read(path).unwrap()
    }

    #[test]
    fn images_a_file_byte_for_byte() {
        let tmp = tempfile::tempdir().unwrap();
        let src_path = tmp.path().join("src.bin");
        let out = tmp.path().join("out.img");
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src_path, &data).unwrap();

        let source = Source::open(&src_path).unwrap();
        let opts = ImageOptions {
            output: out.clone(),
            sparse: false,
            ..Default::default()
        };
        let stats = image(&source, &opts, &NoProgress).unwrap();

        assert_eq!(stats.bytes_total, data.len() as u64);
        assert_eq!(stats.bytes_copied, data.len() as u64);
        assert!(stats.bad_regions.is_empty());
        assert_eq!(read_back(&out), data);
    }

    #[test]
    fn sparse_skips_zero_runs_but_preserves_content() {
        let tmp = tempfile::tempdir().unwrap();
        let src_path = tmp.path().join("src.bin");
        let out = tmp.path().join("out.img");
        let mut data = vec![0xABu8; 1000];
        data.extend(std::iter::repeat_n(0u8, 5 * 1024 * 1024)); // a big hole
        data.extend(std::iter::repeat_n(0xCDu8, 1000));
        std::fs::write(&src_path, &data).unwrap();

        let source = Source::open(&src_path).unwrap();
        let opts = ImageOptions {
            output: out.clone(),
            sparse: true,
            ..Default::default()
        };
        let stats = image(&source, &opts, &NoProgress).unwrap();

        assert!(stats.bytes_sparse > 0, "a zero run should be skipped");
        assert_eq!(stats.bytes_total, data.len() as u64);
        // Content is identical regardless of how it was stored.
        assert_eq!(read_back(&out), data);
    }

    #[test]
    fn copies_only_the_requested_range() {
        let tmp = tempfile::tempdir().unwrap();
        let src_path = tmp.path().join("src.bin");
        let out = tmp.path().join("out.img");
        let data: Vec<u8> = (0..4096u32).map(|i| i as u8).collect();
        std::fs::write(&src_path, &data).unwrap();

        let source = Source::open(&src_path).unwrap();
        let opts = ImageOptions {
            output: out.clone(),
            start: 1000,
            end: Some(2000),
            sparse: false,
            ..Default::default()
        };
        let stats = image(&source, &opts, &NoProgress).unwrap();

        assert_eq!(stats.bytes_total, 1000);
        assert_eq!(read_back(&out), data[1000..2000]);
    }

    #[test]
    fn bad_sectors_are_zero_filled_and_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out.img");
        // 4096 bytes of 0xEE, with one unreadable 512-byte sector at offset 1024.
        let data = vec![0xEEu8; 4096];
        let source = FaultySource {
            data: data.clone(),
            bad: 1024..1536,
        };
        let opts = ImageOptions {
            output: out.clone(),
            sparse: false,
            sector_size: 512,
            ..Default::default()
        };
        let stats = image(&source, &opts, &NoProgress).unwrap();

        assert_eq!(stats.bytes_zeroed, 512);
        assert_eq!(stats.bad_regions.len(), 1);
        assert_eq!(stats.bad_regions[0].offset, 1024);
        assert_eq!(stats.bad_regions[0].len, 512);

        let got = read_back(&out);
        assert_eq!(got.len(), 4096);
        // Good sectors copied; the bad sector reads back as a zero-filled hole.
        assert_eq!(&got[..1024], &data[..1024]);
        assert!(got[1024..1536].iter().all(|&b| b == 0));
        assert_eq!(&got[1536..], &data[1536..]);
    }

    #[test]
    fn contiguous_bad_sectors_merge_into_one_region() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out.img");
        let source = FaultySource {
            data: vec![0x11u8; 8192],
            // Spans three 512-byte sectors (1024..2560).
            bad: 1100..2400,
        };
        let opts = ImageOptions {
            output: out,
            sparse: false,
            sector_size: 512,
            ..Default::default()
        };
        let stats = image(&source, &opts, &NoProgress).unwrap();

        assert_eq!(stats.bad_regions.len(), 1, "adjacent bad sectors merge");
        assert_eq!(stats.bad_regions[0].offset, 1024);
        assert_eq!(stats.bad_regions[0].len, 1536); // three sectors
        assert_eq!(stats.bytes_zeroed, 1536);
    }

    /// A progress sink that requests cancellation after the first chunk, to
    /// simulate an imaging run that is interrupted partway through.
    struct CancelAfterFirstChunk {
        updates: std::sync::atomic::AtomicU64,
    }

    impl ProgressSink for CancelAfterFirstChunk {
        fn update(&self, _scanned: u64) {
            self.updates
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        fn cancelled(&self) -> bool {
            self.updates.load(std::sync::atomic::Ordering::Relaxed) >= 1
        }
    }

    #[test]
    fn map_file_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("disk.map");
        let out = File::create(tmp.path().join("disk.img")).unwrap();
        let bad = vec![
            BadRegion {
                offset: 4096,
                len: 512,
            },
            BadRegion {
                offset: 8192,
                len: 1024,
            },
        ];
        let checkpoint = Checkpoint {
            #[cfg(windows)]
            windows_source: None,
            #[cfg(windows)]
            windows_paths: None,
            #[cfg(windows)]
            windows_map: Default::default(),
            guard: None,
            map: Some(&path),
            source: None,
            source_stamp: Some("example"),
            start: 0,
            end: 2_000_000,
        };
        checkpoint.save(&out, 1_234_567, &bad).unwrap();

        let parsed = parse_map(&std::fs::read_to_string(&path).unwrap(), 0, 2_000_000).unwrap();
        assert_eq!(parsed.pos, 1_234_567);
        assert_eq!(parsed.bad, vec![(4096, 512), (8192, 1024)]);
    }

    #[test]
    fn corrupt_or_legacy_map_is_rejected() {
        assert!(parse_map("garbage\npos notanumber\n# ok\n", 0, 42).is_err());
        assert!(parse_map("# unearth image map v1\npos 42\n", 0, 42).is_err());
    }

    #[test]
    fn resume_continues_an_interrupted_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let src_path = tmp.path().join("src.bin");
        let out = tmp.path().join("out.img");
        let map = tmp.path().join("out.map");
        // Larger than one chunk so the run is cancelled with work left to do.
        let data: Vec<u8> = (0..9_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src_path, &data).unwrap();

        // First run is interrupted after the first chunk; the map records how far
        // it got, and the image is only partially written.
        let source = Source::open(&src_path).unwrap();
        let opts = ImageOptions {
            output: out.clone(),
            sparse: false,
            map: Some(map.clone()),
            ..Default::default()
        };
        let sink = CancelAfterFirstChunk {
            updates: std::sync::atomic::AtomicU64::new(0),
        };
        let first = image(&source, &opts, &sink).unwrap();
        assert!(first.cancelled, "first run should be cancelled");
        assert!(
            first.bytes_copied < data.len() as u64,
            "first run should not finish"
        );
        let text = std::fs::read_to_string(&map).unwrap();
        let pos = if text.lines().next() == Some(checkpoint::HEADER) {
            V3::parse(&text, 0, data.len() as u64).unwrap().pos
        } else {
            parse_map(&text, 0, data.len() as u64).unwrap().pos
        };
        assert!(pos > 0 && pos < data.len() as u64);

        // Resume: only the remainder is copied, and the image ends up complete.
        let resume_opts = ImageOptions {
            output: out.clone(),
            sparse: false,
            map: Some(map.clone()),
            resume: true,
            ..Default::default()
        };
        let second = image(&source, &resume_opts, &NoProgress).unwrap();
        assert!(!second.cancelled);
        assert!(
            second.bytes_copied < data.len() as u64,
            "resume copies only the remainder, not the whole file"
        );
        assert_eq!(read_back(&out), data, "resumed image matches the source");
    }

    #[test]
    fn retry_salvages_a_transiently_bad_sector() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out.img");
        let data = vec![0xEEu8; 4096];
        let source = TransientSource {
            data: data.clone(),
            bad: 1024..1536, // one sector that fails once, then reads
            attempted: Mutex::new(HashSet::new()),
        };
        let opts = ImageOptions {
            output: out.clone(),
            sparse: false,
            sector_size: 512,
            retries: 1,
            ..Default::default()
        };
        let stats = image(&source, &opts, &NoProgress).unwrap();

        assert_eq!(stats.retry_passes, 1);
        assert_eq!(stats.bytes_recovered_retry, 512);
        assert_eq!(stats.bytes_zeroed, 0);
        assert!(stats.bad_regions.is_empty(), "the sector was salvaged");
        assert_eq!(read_back(&out), data, "image is complete after retry");
    }

    #[test]
    fn retry_gives_up_on_a_permanently_bad_sector() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out.img");
        let source = FaultySource {
            data: vec![0x22u8; 4096],
            bad: 2048..2560,
        };
        let opts = ImageOptions {
            output: out,
            sparse: false,
            sector_size: 512,
            retries: 3,
            ..Default::default()
        };
        let stats = image(&source, &opts, &NoProgress).unwrap();

        // A pass that recovers nothing stops the retry loop early (1 pass, not 3).
        assert_eq!(stats.retry_passes, 1);
        assert_eq!(stats.bytes_recovered_retry, 0);
        assert_eq!(stats.bad_regions.len(), 1);
        assert_eq!(stats.bytes_zeroed, 512);
    }
}
