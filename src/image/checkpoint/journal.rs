//! Healthy sequential copies append one aligned digest page and flip one
//! header. Atomic snapshots handle changes to bad ranges, redo and compaction.
//! Separate pages keep torn writes out of the previous committed generation.
use super::*;
use std::path::Path;

const PAGE: usize = 4096;
const BASE: usize = 2 * PAGE;
const LIMIT: usize = 4096;
const MAGIC: &str = "unearth-journal-1";

pub(super) struct Journal {
    pub(super) file: File,
    offset: usize,
    generation: usize,
    chain: String,
}

fn checksum(bytes: &[u8]) -> String {
    to_hex(&digest(bytes))
}

fn header(generation: usize, offset: usize, chain: &str) -> String {
    let line = format!("{MAGIC} {generation} {offset} {chain}");
    let sum = checksum(line.as_bytes());
    format!("{line} {sum: <width$}\n", width = PAGE - line.len() - 2)
}

fn parse_header(page: &[u8], slot: usize) -> Option<(usize, usize, String)> {
    let mut fields = std::str::from_utf8(page).ok()?.split_ascii_whitespace();
    if fields.next()? != MAGIC {
        return None;
    }
    let generation: usize = fields.next()?.parse().ok()?;
    let offset: usize = fields.next()?.parse().ok()?;
    let chain = fields.next()?;
    if generation > LIMIT
        || generation % 2 != slot
        || !is_hash(chain)
        || offset < BASE
        || !offset.is_multiple_of(PAGE)
        || header(generation, offset, chain).as_bytes() != page
    {
        return None;
    }
    Some((generation, offset, chain.to_owned()))
}

pub(super) fn publish(
    tmp: tempfile::NamedTempFile,
    path: &Path,
    guard: Option<&Guard<'_>>,
) -> Result<File> {
    tmp.as_file().sync_all()?;
    // Windows uses a separate delete-on-close claim and write-through publish.
    let file = if let Some(g) = guard.filter(|_| !cfg!(windows)) {
        tmp.as_file().try_lock()?;
        let mut owner = g.owner.borrow_mut();
        let file = if let Some(old) = owner.as_ref() {
            if file_stamp(old)? != file_stamp(&File::open(path)?)? {
                bail!("map ownership changed");
            }
            tmp.persist(path)
        } else {
            tmp.persist_noclobber(path)
        }
        .map_err(|e| e.error)?;
        *owner = Some(file.try_clone()?);
        file
    } else {
        #[cfg(windows)]
        let file = windows::publish(tmp, path)?;
        #[cfg(not(windows))]
        let file = tmp.persist(path).map_err(|e| e.error)?;
        file
    };
    #[cfg(unix)]
    File::open(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?
    .sync_all()?;
    Ok(file)
}

impl Journal {
    pub(super) fn create(path: &Path, snapshot: &str, guard: Option<&Guard<'_>>) -> Result<Self> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        let offset = BASE + snapshot.len().next_multiple_of(PAGE);
        let chain = checksum(snapshot.as_bytes());
        tmp.write_all(header(0, offset, &chain).as_bytes())?;
        tmp.write_all(&[b' '; PAGE])?;
        tmp.write_all(snapshot.as_bytes())?;
        tmp.write_all(&vec![b' '; offset - BASE - snapshot.len()])?;
        let file = publish(tmp, path, guard)?;
        Ok(Self {
            file,
            offset,
            generation: 0,
            chain,
        })
    }

    pub(super) fn full(&self) -> bool {
        self.generation == LIMIT
    }

    pub(super) fn append(&mut self, path: &Path, hash: &str) -> Result<()> {
        // Only write through the handle created by this process, never
        // through a newly resolved map path that could alias another file.
        #[cfg(windows)]
        if windows::identity(&self.file)? != windows::identity(&File::open(path)?)? {
            bail!("journal file was replaced");
        }
        if self.full()
            || !is_hash(hash)
            || file_stamp(&self.file)? != file_stamp(&File::open(path)?)?
        {
            bail!("journal changed or full");
        }
        let generation = self.generation + 1;
        let chain = checksum(format!("{} {generation} {hash}", self.chain).as_bytes());
        let record = format!("{hash: <width$}\n", width = PAGE - 1);
        self.file.seek(SeekFrom::Start(
            (self.offset + self.generation * PAGE) as u64,
        ))?;
        self.file.write_all(record.as_bytes())?;
        self.file.sync_all()?;
        self.file
            .seek(SeekFrom::Start(((generation % 2) * PAGE) as u64))?;
        self.file
            .write_all(header(generation, self.offset, &chain).as_bytes())?;
        self.file.sync_all()?;
        self.generation = generation;
        self.chain = chain;
        Ok(())
    }
}

pub(super) fn load(bytes: &[u8], start: u64, end: u64) -> Result<V3> {
    let slots = bytes.get(..BASE).context("truncated journal")?;
    let (generation, offset, expected) = slots
        .as_chunks::<PAGE>()
        .0
        .iter()
        .enumerate()
        .filter_map(|(i, p)| parse_header(p, i))
        .max_by_key(|s| s.0)
        .context("no valid journal header")?;
    let stop = offset
        .checked_add(generation * PAGE)
        .context("journal offset overflow")?;
    if stop > bytes.len() || bytes.len() - stop > PAGE {
        bail!("invalid journal length");
    }
    let snapshot = std::str::from_utf8(&bytes[BASE..offset])?.trim_end_matches(' ');
    let mut chain = checksum(snapshot.as_bytes());
    let mut state = V3::parse_snapshot(snapshot, start, end)?;
    if state.has_pending() || !(state.pos - start).is_multiple_of(HASH_SPAN) {
        bail!("invalid incremental base");
    }
    for (i, page) in bytes[offset..stop].as_chunks::<PAGE>().0.iter().enumerate() {
        let hash = std::str::from_utf8(&page[..64])?;
        if !is_hash(hash)
            || page[64..PAGE - 1].iter().any(|&b| b != b' ')
            || page[PAGE - 1] != b'\n'
        {
            bail!("damaged journal record");
        }
        state.pos = state
            .pos
            .checked_add(HASH_SPAN)
            .filter(|&p| p <= end)
            .context("journal outside image")?;
        chain = checksum(format!("{chain} {} {hash}", i + 1).as_bytes());
        state.hashes.push(hash.into());
    }
    if expected != chain {
        bail!("journal chain mismatch");
    }
    Ok(state)
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    fn base(end: u64) -> String {
        let s = format!("{HEADER}\nsource test\noutput id\nstart 0\nend {end}\npos 0\n");
        format!("{s}checksum {}\n", checksum(s.as_bytes()))
    }

    #[cfg(unix)]
    #[test]
    fn guarded_map_claim_and_replacement_are_exclusive() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("map");
        let g = Guard {
            stamp: "mock".into(),
            owner: std::cell::RefCell::new(None),
            output: &path,
            check: &|_| Ok(()),
        };
        fs::write(&path, b"unrelated").unwrap();
        assert!(Journal::create(&path, &base(1), Some(&g)).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"unrelated");
        fs::rename(&path, tmp.path().join("other")).unwrap();
        let mut j = Journal::create(&path, &base(1), Some(&g)).unwrap();
        assert!(File::open(&path).unwrap().try_lock().is_err());
        fs::rename(tmp.path().join("other"), &path).unwrap();
        assert!(j.append(&path, &checksum(b"more")).is_err());
        assert!(Journal::create(&path, &base(2), Some(&g)).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"unrelated");
    }

    #[test]
    fn torn_slots_records_and_corruption() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("map");
        let end = 4 * HASH_SPAN;
        let mut j = Journal::create(&path, &base(end), None).unwrap();
        j.append(&path, &checksum(b"one")).unwrap();
        let before = fs::read(&path).unwrap();
        j.append(&path, &checksum(b"two")).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(load(&bytes, 0, end).unwrap().pos, 2 * HASH_SPAN);
        for n in [0, 1, PAGE / 2, PAGE - 1, PAGE] {
            let mut torn = before.clone();
            torn.extend_from_slice(&bytes[before.len()..before.len() + n]);
            assert_eq!(load(&torn, 0, end).unwrap().pos, HASH_SPAN);
        }
        let mut torn = bytes.clone();
        torn[..80].fill(0xff);
        assert_eq!(load(&torn, 0, end).unwrap().pos, HASH_SPAN);
        torn[PAGE..PAGE + 80].fill(0xff);
        assert!(load(&torn, 0, end).is_err());
        assert!(load(&bytes[..bytes.len() - 1], 0, end).is_err());
        for i in [BASE, j.offset, j.offset + PAGE] {
            let mut bad = bytes.clone();
            bad[i] ^= 1;
            assert!(load(&bad, 0, end).is_err());
        }
        fs::rename(&path, tmp.path().join("old")).unwrap();
        fs::write(&path, b"unrelated").unwrap();
        assert!(j.append(&path, &checksum(b"three")).is_err());
        assert_eq!(fs::read(path).unwrap(), b"unrelated");
    }

    // The opt-in large case exercises actual publication and replay, using
    // synthetic span digests instead of reading terabytes of source bytes.
    #[test]
    fn journal_scale_and_compaction() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("map");
        let large = std::env::var_os("UNEARTH_LARGE_JOURNAL").is_some();
        let end = if large {
            8_000_000_000_000
        } else {
            HASH_SPAN * 4
        };
        let mut snapshot = base(end);
        let mut j = Journal::create(&path, &snapshot, None).unwrap();
        let mut written = j.offset;
        let mut compactions = 0;
        for i in 1..=end / HASH_SPAN {
            if j.full() {
                let state = load(&fs::read(&path).unwrap(), 0, end).unwrap();
                assert_eq!(state.pos, (i - 1) * HASH_SPAN);
                snapshot = state.snapshot();
                j = Journal::create(&path, &snapshot, None).unwrap();
                written += j.offset;
                compactions += 1;
            }
            j.append(&path, &checksum(&i.to_le_bytes())).unwrap();
            written += PAGE * 2;
            if [
                1_000_000_000u64,
                128_000_000_000,
                1_000_000_000_000,
                4_000_000_000_000,
                end,
            ]
            .iter()
            .any(|n| i == n / HASH_SPAN)
            {
                let state = load(&fs::read(&path).unwrap(), 0, end).unwrap();
                assert_eq!(state.pos, i * HASH_SPAN);
                assert_eq!(state.hashes.len() as u64, i);
                for (idx, h) in state.hashes.iter().enumerate() {
                    assert_eq!(*h, checksum(&(idx as u64 + 1).to_le_bytes()));
                }
                println!(
                    "SPANS {i} logical={} journal_write_bytes={written} compactions={compactions}",
                    state.pos
                );
            }
        }
        if large {
            assert!(compactions > 0);
        }
    }
}
