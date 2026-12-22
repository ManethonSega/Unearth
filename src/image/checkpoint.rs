//! Version 3 imaging checkpoints. The map is trusted local state, not an
//! authenticated manifest. Its checksum detects accidental map corruption.
use super::*;
mod journal;
use crate::hash::{digest, to_hex, Sha256};
use std::io::Read;

pub(super) const HEADER: &str = "# unearth image map v3";
const HASH_SPAN: u64 = MAP_FLUSH_INTERVAL;
const MAX_PENDING: usize = IMAGE_CHUNK;

#[derive(Debug)]
pub(super) struct Pending {
    pub offset: u64,
    pub bytes: Vec<u8>,
}

pub(super) struct V3 {
    source: String,
    output: String,
    start: u64,
    end: u64,
    pub pos: u64,
    pub bad: Vec<(u64, u64)>,
    hashes: Vec<String>,
    journal: Option<journal::Journal>,
    pending: Vec<Pending>,
}

// File identity must survive legitimate writes. The source continues to use
// the stronger v2 stamp including size and modification/change timestamps.
pub(super) fn output_identity(_cp: &Checkpoint<'_>, file: &File) -> Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        if !m.is_file() {
            bail!("image destination must be a regular file");
        }
        // Inode numbers can be reused after unlink. Without a birth time
        // keep the older strict v2 behavior, including the modification stamp.
        let birth = m.created()?.duration_since(std::time::UNIX_EPOCH)?;
        #[cfg(target_os = "linux")]
        if _cp.guard.is_some() {
            if let Some(id) = super::device::zfs::persistent_identity(file)? {
                return Ok(format!("{id}:{}:{}", m.ino(), birth.as_nanos()));
            }
        }
        Ok(format!("{}:{}:{}", m.dev(), m.ino(), birth.as_nanos()))
    }
    #[cfg(windows)]
    {
        windows::identity_at(file, _cp.windows_paths.map(|p| p.1))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        bail!("v3 image identity is unavailable on this platform")
    }
}

fn hex_bytes(s: &str) -> Result<Vec<u8>> {
    if s.is_empty()
        || !s.len().is_multiple_of(2)
        || s.len() > MAX_PENDING * 2
        || !s.bytes().all(|b| b.is_ascii_hexdigit())
    {
        bail!("invalid retry payload length");
    }
    s.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| {
            let text = std::str::from_utf8(p)?;
            Ok(u8::from_str_radix(text, 16)?)
        })
        .collect()
}

fn is_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn hash_span(out: &File, offset: u64, len: u64, start: u64, pending: &[Pending]) -> Result<String> {
    let mut reader = out;
    reader.seek(SeekFrom::Start(offset))?;
    let mut h = Sha256::new();
    let mut buf = vec![0; len.min(IMAGE_CHUNK as u64) as usize];
    let mut pos = offset;
    let end = offset + len;
    while pos < end {
        let n = (end - pos).min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..n])?;
        // A pending write may be torn. Restore its *old logical zeros* in
        // memory when verifying the previous checkpoint, never on disk.
        for p in pending {
            let from = p.offset - start;
            let to = from + p.bytes.len() as u64;
            let lo = pos.max(from);
            let hi = (pos + n as u64).min(to);
            if lo < hi {
                buf[(lo - pos) as usize..(hi - pos) as usize].fill(0);
            }
        }
        h.update(&buf[..n]);
        pos += n as u64;
    }
    Ok(to_hex(&h.finalize()))
}

fn source_identity(cp: &Checkpoint<'_>) -> Result<String> {
    let stamp = cp.source_stamp.context("missing source identity")?;
    #[cfg(windows)]
    {
        let file = cp
            .windows_source
            .as_ref()
            .context("missing Windows v3 source")?;
        if cp.guard.is_some() {
            return Ok(stamp.to_owned());
        }
        Ok(format!(
            "{}:{stamp}",
            windows::identity_at(file, cp.windows_paths.and_then(|p| p.0))?
        ))
    }
    #[cfg(not(windows))]
    Ok(stamp.to_owned())
}

#[cfg(windows)]
fn verify_map_owner(cp: &Checkpoint<'_>) -> Result<()> {
    let path = cp.map.context("missing map path")?;
    if *cp.windows_map.borrow() != windows::map_identity(path)? {
        bail!("Windows map changed during imaging");
    }
    Ok(())
}

// FAT timestamps can collide and Windows last-write times can be restored.
// Both formats must match every committed readable byte. V2 has no hashes
// covering unreadable sectors or redo journal. Check its zero fills and
// uncopied tail before trusting sparse writes to leave them untouched.
#[cfg(windows)]
pub(super) fn verify_source_bytes(
    cp: &Checkpoint<'_>,
    mut out: &File,
    pos: u64,
    bad: &[(u64, u64)],
    pending: Option<&[Pending]>,
) -> Result<()> {
    let mut source = cp
        .windows_source
        .as_ref()
        .context("missing protected source")?;
    let mut expected = vec![0; IMAGE_CHUNK];
    let mut actual = vec![0; IMAGE_CHUNK];
    let mut cursor = cp.start;
    for &(stop, bad_len) in bad.iter().chain(std::iter::once(&(pos, cp.end - pos))) {
        if cursor < stop {
            source.seek(SeekFrom::Start(cursor))?;
            out.seek(SeekFrom::Start(cursor - cp.start))?;
        }
        while cursor < stop {
            let n = (stop - cursor).min(IMAGE_CHUNK as u64) as usize;
            source.read_exact(&mut expected[..n])?;
            out.read_exact(&mut actual[..n])?;
            if actual[..n] != expected[..n] {
                bail!("Windows source differs from the committed image");
            }
            cursor += n as u64;
        }
        if pending.is_none() && bad_len > 0 {
            out.seek(SeekFrom::Start(stop - cp.start))?;
            let mut remaining = bad_len;
            while remaining > 0 {
                let n = remaining.min(IMAGE_CHUNK as u64) as usize;
                out.read_exact(&mut actual[..n])?;
                if actual[..n].iter().any(|&byte| byte != 0) {
                    bail!("saved v2 image has unexpected data in an unreadable or uncopied range");
                }
                remaining -= n as u64;
            }
        }
        cursor = stop + bad_len;
    }
    for redo in pending.unwrap_or_default() {
        source.seek(SeekFrom::Start(redo.offset))?;
        source.read_exact(&mut actual[..redo.bytes.len()])?;
        if actual[..redo.bytes.len()] != redo.bytes {
            bail!("Windows source differs from pending retry data");
        }
    }
    Ok(())
}

impl V3 {
    pub fn new(cp: &Checkpoint<'_>, out: &File) -> Result<Self> {
        Ok(Self {
            source: source_identity(cp)?,
            output: output_identity(cp, out)?,
            start: cp.start,
            end: cp.end,
            pos: cp.start,
            bad: Vec::new(),
            hashes: Vec::new(),
            journal: None,
            pending: Vec::new(),
        })
    }

    pub fn decode(bytes: &[u8], start: u64, end: u64) -> Result<Self> {
        if bytes.starts_with(HEADER.as_bytes()) {
            Self::parse_snapshot(std::str::from_utf8(bytes)?, start, end)
        } else {
            journal::load(bytes, start, end)
        }
    }

    #[cfg(test)]
    pub fn parse(text: &str, start: u64, end: u64) -> Result<Self> {
        Self::decode(text.as_bytes(), start, end)
    }

    fn parse_snapshot(text: &str, start: u64, end: u64) -> Result<Self> {
        let (body, checksum) = text
            .rsplit_once("\nchecksum ")
            .context("missing v3 map checksum")?;
        let body = format!("{body}\n");
        if checksum.strip_suffix('\n') != Some(to_hex(&digest(body.as_bytes())).as_str()) {
            bail!("image map checksum mismatch");
        }
        let mut lines = body.lines();
        if lines.next() != Some(HEADER) {
            bail!("invalid v3 header");
        }
        let mut field = |key| -> Result<&str> {
            lines
                .next()
                .context("incomplete v3 map")?
                .strip_prefix(key)
                .context("invalid v3 field")
        };
        let source = field("source ")?.to_owned();
        let output = field("output ")?.to_owned();
        let saved_start: u64 = field("start ")?.parse()?;
        let saved_end: u64 = field("end ")?.parse()?;
        let pos: u64 = field("pos ")?.parse()?;
        if (saved_start, saved_end) != (start, end) || !(start..=end).contains(&pos) {
            bail!("image map does not match the requested byte range");
        }
        let mut state = Self {
            source,
            output,
            start,
            end,
            pos,
            bad: Vec::new(),
            hashes: Vec::new(),
            journal: None,
            pending: Vec::new(),
        };
        let mut previous_end = start;
        let mut pending_total = 0usize;
        for line in lines {
            if let Some(h) = line.strip_prefix("hash ") {
                if !is_hash(h) || state.hashes.len() as u64 >= (pos - start).div_ceil(HASH_SPAN) {
                    bail!("invalid image map hash");
                }
                state.hashes.push(h.into());
            } else if let Some(b) = line.strip_prefix("bad ") {
                let (off, len) = b.split_once(' ').context("invalid bad range")?;
                let off: u64 = off.parse()?;
                let len: u64 = len.parse()?;
                let stop = off.checked_add(len).context("bad range overflow")?;
                if off < previous_end || len == 0 || stop > pos {
                    bail!("invalid bad range");
                }
                previous_end = stop;
                state.bad.push((off, len));
            } else if let Some(p) = line.strip_prefix("pending ") {
                let (off, data) = p.split_once(' ').context("invalid pending record")?;
                let offset = off.parse()?;
                pending_total = pending_total
                    .checked_add(data.len() / 2)
                    .context("pending overflow")?;
                if pending_total > MAX_PENDING {
                    bail!("retry payload too large");
                }
                state.pending.push(Pending {
                    offset,
                    bytes: hex_bytes(data)?,
                });
            } else {
                bail!("unknown v3 map record");
            }
        }
        if state.hashes.len() as u64 != (pos - start).div_ceil(HASH_SPAN) {
            bail!("incomplete image map hashes");
        }
        state.validate_pending()?;
        Ok(state)
    }

    fn validate_pending(&self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        if self.pos != self.end {
            bail!("retry before copy completion");
        }
        let mut previous = self.start;
        let mut chunk = None;
        let mut total = 0usize;
        for p in &self.pending {
            let len = p.bytes.len() as u64;
            let stop = p
                .offset
                .checked_add(len)
                .context("pending range overflow")?;
            if len == 0 || p.offset < previous || stop > self.pos {
                bail!("invalid pending range");
            }
            total = total
                .checked_add(p.bytes.len())
                .context("pending size overflow")?;
            if total > MAX_PENDING {
                bail!("retry payload too large");
            }
            let idx = (p.offset - self.start) / HASH_SPAN;
            if (stop - 1 - self.start) / HASH_SPAN != idx || chunk.is_some_and(|c| c != idx) {
                bail!("pending writes cross hash spans");
            }
            chunk = Some(idx);
            let i = self.bad.partition_point(|&(off, _)| off <= p.offset);
            if i == 0 || self.bad[i - 1].0 + self.bad[i - 1].1 < stop {
                bail!("pending write overlaps committed readable data");
            }
            previous = stop;
        }
        Ok(())
    }

    fn chunk_hash(&self, out: &File, idx: u64, pending: &[Pending]) -> Result<String> {
        let off = idx * HASH_SPAN;
        let len = (self.pos - self.start - off).min(HASH_SPAN);
        hash_span(out, off, len, self.start, pending)
    }

    pub fn verify(&self, cp: &Checkpoint<'_>, out: &File) -> Result<()> {
        let len = out.metadata()?.len();
        if self.source != source_identity(cp)?
            || self.output != output_identity(cp, out)?
            || len < self.pos - self.start
            || len > self.end - self.start
        {
            bail!("image map does not match the source or the saved output");
        }
        let stamp = file_stamp(out)?;
        for (i, expected) in self.hashes.iter().enumerate() {
            // Only the hash span containing the pending transaction can differ.
            let masked = if self
                .pending
                .first()
                .is_some_and(|p| (p.offset - self.start) / HASH_SPAN == i as u64)
            {
                &self.pending[..]
            } else {
                &[]
            };
            if self.chunk_hash(out, i as u64, masked)? != *expected {
                bail!("committed image content changed");
            }
        }
        if file_stamp(out)? != stamp {
            bail!("image changed during resume verification");
        }
        #[cfg(windows)]
        {
            verify_source_bytes(cp, out, self.pos, &self.bad, Some(&self.pending))?;
            verify_map_owner(cp)?;
        }
        cp.check_commit(out)?;
        Ok(())
    }

    fn snapshot(&self) -> String {
        let mut text = format!(
            "{HEADER}\nsource {}\noutput {}\nstart {}\nend {}\npos {}\n",
            self.source, self.output, self.start, self.end, self.pos
        );
        for h in &self.hashes {
            text.push_str(&format!("hash {h}\n"));
        }
        for (off, len) in &self.bad {
            text.push_str(&format!("bad {off} {len}\n"));
        }
        for p in &self.pending {
            text.push_str(&format!("pending {} {}\n", p.offset, to_hex(&p.bytes)));
        }
        let sum = to_hex(&digest(text.as_bytes()));
        text.push_str(&format!("checksum {sum}\n"));
        text
    }

    fn persist(&mut self, cp: &Checkpoint<'_>, out: &File) -> Result<()> {
        cp.check(out)?;
        if self.output != output_identity(cp, out)? {
            bail!("image destination identity changed");
        }
        out.sync_all()?;
        let text = self.snapshot();
        cp.check_commit(out)?;
        let path = cp.map.context("missing v3 map path")?;
        #[cfg(windows)]
        verify_map_owner(cp)?;
        self.journal = None;
        if self.pos < self.end
            && (self.pos - self.start).is_multiple_of(HASH_SPAN)
            && !self.has_pending()
        {
            let journal = journal::Journal::create(path, &text, cp.guard)?;
            #[cfg(windows)]
            cp.windows_map
                .replace(Some(windows::identity_at(&journal.file, Some(path))?));
            self.journal = Some(journal);
            Ok(())
        } else if cp.guard.is_some() || cfg!(windows) {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(std::path::Path::new("."));
            let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
            tmp.write_all(text.as_bytes())?;
            let _file = journal::publish(tmp, path, cp.guard)?;
            #[cfg(windows)]
            cp.windows_map
                .replace(Some(windows::identity_at(&_file, Some(path))?));
            Ok(())
        } else {
            replace_checkpoint(path, text.as_bytes())
        }
    }

    pub fn save_progress(
        &mut self,
        cp: &Checkpoint<'_>,
        out: &File,
        pos: u64,
        bad: &[BadRegion],
    ) -> Result<()> {
        if !self.pending.is_empty() || pos < self.pos || pos > self.end {
            bail!("invalid v3 checkpoint transition");
        }
        cp.check(out)?;
        out.sync_all()?;
        let stamp = file_stamp(out)?;
        let next_bad: Vec<_> = bad.iter().map(|b| (b.offset, b.len)).collect();
        if pos == self.pos && next_bad != self.bad {
            bail!("bad regions changed without a committed write");
        }
        let append = pos < self.end
            && pos - self.pos == HASH_SPAN
            && next_bad == self.bad
            && (self.pos - self.start).is_multiple_of(HASH_SPAN);
        if pos > self.pos {
            let first = (self.pos - self.start) / HASH_SPAN;
            if !(self.pos - self.start).is_multiple_of(HASH_SPAN)
                && self.chunk_hash(out, first, &[])? != self.hashes[first as usize]
            {
                bail!("committed image content changed while extending");
            }
            self.pos = pos;
            self.hashes.truncate(first as usize);
            for i in first..(pos - self.start).div_ceil(HASH_SPAN) {
                self.hashes.push(self.chunk_hash(out, i, &[])?);
            }
        }
        if file_stamp(out)? != stamp {
            bail!("image changed during checkpoint hashing");
        }
        self.bad = next_bad;
        if append {
            if let Some(j) = self.journal.as_mut().filter(|j| !j.full()) {
                cp.check_commit(out)?;
                #[cfg(windows)]
                verify_map_owner(cp)?;
                return j.append(
                    cp.map.context("missing journal")?,
                    self.hashes.last().context("missing span")?,
                );
            }
        }
        self.persist(cp, out)
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    // Complete a redo transaction. A crash before/during either write leaves
    // the durable pending map, so replay is idempotent.
    pub fn replay(&mut self, cp: &Checkpoint<'_>, out: &mut File) -> Result<u64> {
        if !self.has_pending() {
            return Ok(0);
        }
        self.validate_pending()?;
        cp.check(out)?;
        let idx = (self.pending[0].offset - self.start) / HASH_SPAN;
        if self.chunk_hash(out, idx, &self.pending)? != self.hashes[idx as usize] {
            bail!("committed image content changed during retry");
        }
        let mut recovered = 0;
        for p in &self.pending {
            out.seek(SeekFrom::Start(p.offset - self.start))?;
            out.write_all(&p.bytes)?;
            recovered += p.bytes.len() as u64;
        }
        out.sync_all()?;
        // Remove exactly the successfully recovered ranges from the bad list.
        let mut remaining = Vec::new();
        let mut pending = self.pending.iter().peekable();
        for &(off, len) in &self.bad {
            let mut cursor = off;
            let end = off + len;
            while let Some(p) = pending.peek() {
                if p.offset >= end {
                    break;
                }
                if p.offset > cursor {
                    remaining.push((cursor, p.offset - cursor));
                }
                cursor = p.offset + p.bytes.len() as u64;
                pending.next();
            }
            if cursor < end {
                remaining.push((cursor, end - cursor));
            }
        }
        // Confirm the bytes read back match the durable redo data.
        let mut buf = Vec::new();
        for p in &self.pending {
            buf.resize(p.bytes.len(), 0);
            out.seek(SeekFrom::Start(p.offset - self.start))?;
            out.read_exact(&mut buf)?;
            if buf != p.bytes {
                bail!("retry write verification failed");
            }
        }
        if self.chunk_hash(out, idx, &self.pending)? != self.hashes[idx as usize] {
            bail!("committed image content changed during retry");
        }
        self.hashes[idx as usize] = self.chunk_hash(out, idx, &[])?;
        self.bad = remaining;
        self.pending.clear();
        self.persist(cp, out)?;
        Ok(recovered)
    }

    pub fn commit_retry(
        &mut self,
        cp: &Checkpoint<'_>,
        out: &mut File,
        pending: Vec<Pending>,
    ) -> Result<u64> {
        if pending.is_empty() {
            return Ok(0);
        }
        self.pending = pending;
        self.validate_pending()?;
        let idx = (self.pending[0].offset - self.start) / HASH_SPAN;
        // The pre-transaction span must still be exactly as committed.
        if self.chunk_hash(out, idx, &[])? != self.hashes[idx as usize] {
            bail!("committed image content changed before retry");
        }
        self.persist(cp, out)?;
        self.replay(cp, out)
    }

    pub fn retry_span_end(&self, pos: u64) -> u64 {
        let span_left = HASH_SPAN - (pos - self.start) % HASH_SPAN;
        pos + (self.end - pos).min(span_left)
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    use crate::carver::NoProgress;
    use std::path::Path;

    // This helper runs in a separate process. exit bypasses all normal
    // cancellation, map finalization, and Rust destructors.
    #[test]
    fn crash_copy_child() {
        let Ok(dir) = std::env::var("UNEARTH_CRASH_FIXTURE") else {
            return;
        };
        let dir = Path::new(&dir);
        struct ExitAfter(u64);
        impl ProgressSink for ExitAfter {
            fn update(&self, scanned: u64) {
                if scanned >= self.0 {
                    std::process::exit(77);
                }
            }
        }
        let source = Source::open(&dir.join("source")).unwrap();
        let limit = std::env::var("UNEARTH_CRASH_LIMIT")
            .unwrap()
            .parse()
            .unwrap();
        let opts = ImageOptions {
            output: dir.join("image"),
            map: Some(dir.join("map")),
            start: 17,
            ..Default::default()
        };
        image(&source, &opts, &ExitAfter(limit)).unwrap();
        panic!("child did not interrupt");
    }

    #[test]
    fn abrupt_copy_before_and_after_periodic_checkpoint() {
        for limit in [IMAGE_CHUNK as u64, MAP_FLUSH_INTERVAL + IMAGE_CHUNK as u64] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let size = limit + IMAGE_CHUNK as u64 + 17;
            let source_path = dir.join("source");
            let mut input = File::create(&source_path).unwrap();
            input.set_len(size).unwrap();
            input.seek(SeekFrom::Start(17)).unwrap();
            input.write_all(&[0x91; 512]).unwrap();
            input.seek(SeekFrom::Start(size - 512)).unwrap();
            input.write_all(&[0xab; 512]).unwrap();
            input.sync_all().unwrap();
            drop(input);
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "image::checkpoint::tests::crash_copy_child",
                    "--nocapture",
                ])
                .env("UNEARTH_CRASH_FIXTURE", dir)
                .env("UNEARTH_CRASH_LIMIT", limit.to_string())
                .status()
                .unwrap();
            assert_eq!(result.code(), Some(77));
            let map = dir.join("map");
            let output = dir.join("image");
            let saved = V3::parse(&fs::read_to_string(&map).unwrap(), 17, size).unwrap();
            let committed = if limit == IMAGE_CHUNK as u64 {
                0
            } else {
                MAP_FLUSH_INTERVAL
            };
            assert_eq!(saved.pos, 17 + committed);
            let mut out = OpenOptions::new().write(true).open(&output).unwrap();
            // Dirty stale bytes in a sparse region must be cleared. Also
            // simulate a crash between tail truncation and re-extension.
            if committed == 0 {
                out.seek(SeekFrom::Start(1024)).unwrap();
                out.write_all(&[0xff; 512]).unwrap();
            } else {
                out.set_len(committed).unwrap();
            }
            drop(out);
            let opts = ImageOptions {
                output: output.clone(),
                map: Some(map),
                resume: true,
                start: 17,
                ..Default::default()
            };
            let original = fs::read(&source_path).unwrap();
            let source = Source::open(&source_path).unwrap();
            let stats = image(&source, &opts, &NoProgress).unwrap();
            assert!(stats.bad_regions.is_empty());
            assert_eq!(fs::read(output).unwrap(), original[17..]);
            assert_eq!(fs::read(source_path).unwrap(), original);
        }
    }

    #[test]
    fn retry_redo_replays_partial_write_and_preserves_committed_data() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("source");
        let output = tmp.path().join("image");
        let map = tmp.path().join("map");
        let data = vec![0x91; 4096];
        fs::write(&input, &data).unwrap();
        let source = Source::open(&input).unwrap();
        let stamp = file_stamp(source.file()).unwrap();
        let cp = Checkpoint {
            #[cfg(windows)]
            windows_source: Some(source.file().try_clone().unwrap()),
            #[cfg(windows)]
            windows_map: Default::default(),
            #[cfg(windows)]
            windows_paths: None,
            guard: None,
            map: Some(&map),
            source: Some(source.file()),
            source_stamp: Some(&stamp),
            start: 0,
            end: 4096,
        };
        let mut out = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&output)
            .unwrap();
        let mut partial = data.clone();
        partial[512..1536].fill(0);
        out.write_all(&partial).unwrap();
        let mut state = V3::new(&cp, &out).unwrap();
        state
            .save_progress(
                &cp,
                &out,
                4096,
                &[BadRegion {
                    offset: 512,
                    len: 1024,
                }],
            )
            .unwrap();
        state.pending = vec![Pending {
            offset: 512,
            bytes: data[512..1024].to_vec(),
        }];
        state.persist(&cp, &out).unwrap();
        // Simulate process death at any point in the in-place write.
        out.seek(SeekFrom::Start(512)).unwrap();
        out.write_all(&data[512..600]).unwrap();
        out.sync_all().unwrap();
        drop(out);

        let opts = ImageOptions {
            output: output.clone(),
            map: Some(map.clone()),
            resume: true,
            ..Default::default()
        };
        // A change elsewhere in the span must still be rejected without
        // applying the redo, even if the pending span itself is torn.
        let mut out = OpenOptions::new().write(true).open(&output).unwrap();
        out.write_all(&[0x55]).unwrap();
        drop(out);
        let before = fs::read(&output).unwrap();
        let map_before = fs::read(&map).unwrap();
        assert!(image(&source, &opts, &NoProgress).is_err());
        assert_eq!(fs::read(&output).unwrap(), before);
        assert_eq!(fs::read(&map).unwrap(), map_before);
        let mut out = OpenOptions::new().write(true).open(&output).unwrap();
        out.write_all(&[0x91]).unwrap();
        drop(out);
        // No retries requested: recovery must use the durable redo bytes.
        let stats = image(&source, &opts, &NoProgress).unwrap();
        assert_eq!(stats.bytes_zeroed, 512);
        assert_eq!(stats.bad_regions[0].offset, 1024);
        let mut expected = data.clone();
        expected[1024..1536].fill(0);
        assert_eq!(fs::read(&output).unwrap(), expected);
        let parsed = V3::parse(&fs::read_to_string(map).unwrap(), 0, 4096).unwrap();
        assert!(!parsed.has_pending());
        assert_eq!(fs::read(input).unwrap(), data);
    }

    #[test]
    fn v3_retry_batches_scattered_recovered_sectors() {
        use std::collections::HashSet;
        use std::sync::Mutex;
        struct Flaky {
            source: Source,
            seen: Mutex<HashSet<u64>>,
        }
        impl BlockSource for Flaky {
            #[cfg(windows)]
            fn backing_path(&self) -> Option<&Path> {
                self.source.backing_path()
            }
            fn size(&self) -> u64 {
                self.source.size
            }
            fn backing_file(&self) -> Option<&File> {
                Some(self.source.file())
            }
            fn read_at(&self, at: u64, buf: &mut [u8]) -> std::io::Result<usize> {
                let stop = at + buf.len() as u64;
                let overlaps = [512, 1536].iter().any(|&p| at < p + 512 && stop > p);
                if overlaps && self.seen.lock().unwrap().insert(at) {
                    return Err(std::io::Error::other("transient read failure"));
                }
                BlockSource::read_at(&self.source, at, buf)
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("source");
        let output = tmp.path().join("image");
        let map = tmp.path().join("map");
        fs::write(&input, [0x68; 4096]).unwrap();
        let source = Flaky {
            source: Source::open(&input).unwrap(),
            seen: Mutex::new(HashSet::new()),
        };
        let mut opts = ImageOptions {
            output: output.clone(),
            map: Some(map.clone()),
            retries: 1,
            ..Default::default()
        };
        let stats = image(&source, &opts, &NoProgress).unwrap();
        assert_eq!(stats.bytes_recovered_retry, 1024);
        assert!(stats.bad_regions.is_empty());
        assert_eq!(fs::read(&output).unwrap(), [0x68; 4096]);
        let saved = V3::parse(&fs::read_to_string(map).unwrap(), 0, 4096).unwrap();
        assert!(!saved.has_pending());
        assert!(saved.bad.is_empty());
        opts.resume = true;
        image(&source, &opts, &NoProgress).unwrap();
        assert_eq!(fs::read(&input).unwrap(), [0x68; 4096]);
    }

    #[test]
    fn v3_parser_rejects_structurally_invalid_checksummed_maps() {
        let hash = to_hex(&digest(&[0; 4096]));
        let base = format!("{HEADER}\nsource stamp\noutput id\nstart 0\nend 4096\npos 4096\nhash {hash}\nbad 512 512\n");
        let seal = |body: &str| format!("{body}checksum {}\n", to_hex(&digest(body.as_bytes())));
        assert!(V3::parse(&seal(&base), 0, 4096).is_ok());
        for record in [
            "pending 0 ff\n",                    // overwrites known readable bytes
            "pending 1023 ffff\n",               // extends beyond the bad range
            "pending 512 +1\n",                  // invalid hex
            "pending 512 ff\npending 512 ff\n",  // overlapping redo
            "pending 18446744073709551615 ff\n", // overflow
            "bad 2048 0\n",
            "bad 4000 1024\n",
            "hash 00\n",
        ] {
            assert!(
                V3::parse(&seal(&format!("{base}{record}")), 0, 4096).is_err(),
                "{record}"
            );
        }
        let no_hash = base.replace(&format!("hash {hash}\n"), "");
        assert!(V3::parse(&seal(&no_hash), 0, 4096).is_err());
    }

    #[test]
    fn damaged_map_replaced_image_and_changed_source_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("source");
        let output = tmp.path().join("image");
        let map = tmp.path().join("map");
        fs::write(&input, [3; 4096]).unwrap();
        let source = Source::open(&input).unwrap();
        let mut opts = ImageOptions {
            output: output.clone(),
            map: Some(map.clone()),
            ..Default::default()
        };
        image(&source, &opts, &NoProgress).unwrap();
        opts.resume = true;
        let good = fs::read_to_string(&map).unwrap();
        let corrupted = good.replace("pos 4096", "pos 4095");
        fs::write(&map, &corrupted).unwrap();
        assert!(image(&source, &opts, &NoProgress).is_err());
        assert_eq!(fs::read_to_string(&map).unwrap(), corrupted);
        assert_eq!(fs::read(&output).unwrap(), [3; 4096]);
        fs::write(&map, &good).unwrap();
        OpenOptions::new()
            .write(true)
            .open(&output)
            .unwrap()
            .set_len(2048)
            .unwrap();
        assert!(image(&source, &opts, &NoProgress).is_err());
        assert_eq!(fs::read(&output).unwrap(), [3; 2048]);
        assert_eq!(fs::read_to_string(&map).unwrap(), good);
        fs::write(&output, [3; 4096]).unwrap();
        let replacement = tmp.path().join("replacement");
        fs::write(&replacement, [3; 4096]).unwrap();
        fs::rename(&output, tmp.path().join("old-image")).unwrap();
        fs::rename(replacement, &output).unwrap();
        assert!(image(&source, &opts, &NoProgress).is_err());
        assert_eq!(fs::read_to_string(&map).unwrap(), good);
        fs::rename(tmp.path().join("old-image"), &output).unwrap();
        fs::write(&input, [4; 4096]).unwrap();
        assert!(image(&source, &opts, &NoProgress).is_err());
        assert_eq!(fs::read(&output).unwrap(), [3; 4096]);
        assert_eq!(fs::read_to_string(&map).unwrap(), good);
    }

    #[cfg(windows)]
    #[test]
    fn v2_rejects_same_stamp_changes_to_data_holes_and_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("source");
        let output = tmp.path().join("image");
        let map = tmp.path().join("map");
        fs::write(&input, [1; 8192]).unwrap();
        let source = Source::open(&input).unwrap();
        let stamp = file_stamp(source.file()).unwrap();
        let opts = ImageOptions {
            output: output.clone(),
            map: Some(map.clone()),
            start: 4096,
            resume: true,
            ..Default::default()
        };
        let mut good = [0; 4096];
        good[..1024].fill(1);
        good[1536..2048].fill(1);
        for offset in [0, 1024, 3072] {
            fs::write(&output, good).unwrap();
            let original = File::open(&output).unwrap();
            let modified = original.metadata().unwrap().modified().unwrap();
            let id = file_stamp(&original).unwrap();
            let saved = format!("{MAP_HEADER}\nsource {stamp}\noutput {id}\nstart 4096\nend 8192\npos 6144\nbad 5120 512\n");
            fs::write(&map, &saved).unwrap();
            let mut changed = good;
            changed[offset] = 9;
            fs::write(&output, changed).unwrap();
            File::options()
                .write(true)
                .open(&output)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            assert_eq!(file_stamp(&original).unwrap(), id);
            drop(original);
            assert!(image(&source, &opts, &NoProgress).is_err());
            assert_eq!(fs::read(&output).unwrap(), changed);
            assert_eq!(fs::read_to_string(&map).unwrap(), saved);
        }
    }

    #[test]
    fn v2_unchanged_resume_and_stale_v2_rejection() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("source");
        let output = tmp.path().join("image");
        let map = tmp.path().join("map");
        fs::write(&input, [1; 4096]).unwrap();
        fs::write(&output, [1; 4096]).unwrap();
        let source = Source::open(&input).unwrap();
        let stamp = file_stamp(source.file()).unwrap();
        let cp = Checkpoint {
            #[cfg(windows)]
            windows_source: Some(source.file().try_clone().unwrap()),
            #[cfg(windows)]
            windows_map: Default::default(),
            #[cfg(windows)]
            windows_paths: None,
            guard: None,
            map: Some(&map),
            source: Some(source.file()),
            source_stamp: Some(&stamp),
            start: 0,
            end: 4096,
        };
        let writable = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&output)
            .unwrap();
        cp.save(&writable, 4096, &[]).unwrap();
        drop(writable);
        let opts = ImageOptions {
            output: output.clone(),
            map: Some(map.clone()),
            resume: true,
            ..Default::default()
        };
        image(&source, &opts, &NoProgress).unwrap();
        let old_map = fs::read_to_string(&map).unwrap();
        assert!(old_map.starts_with(MAP_HEADER));
        fs::write(&output, [2; 4096]).unwrap();
        assert!(image(&source, &opts, &NoProgress).is_err());
        assert_eq!(fs::read(&output).unwrap(), [2; 4096]);
        assert_eq!(fs::read_to_string(map).unwrap(), old_map);
    }
}
