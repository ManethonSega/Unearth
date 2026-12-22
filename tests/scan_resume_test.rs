//! A carving scan interrupted partway through resumes from its checkpoint,
//! recovering the remaining files without redoing the earlier ones.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use unearth::carver::{self, CarveOptions, NoProgress, ProgressSink};
use unearth::source::Source;

const MIB: usize = 1024 * 1024;

/// Cancels the scan after the first chunk, simulating an interruption.
struct CancelAfterFirstChunk {
    updates: AtomicU64,
}

impl ProgressSink for CancelAfterFirstChunk {
    fn update(&self, _scanned: u64) {
        self.updates.fetch_add(1, Ordering::Relaxed);
    }
    fn cancelled(&self) -> bool {
        // The carver issues an initial progress update before the loop, then one
        // per chunk; cancel after the first chunk (the second update).
        self.updates.load(Ordering::Relaxed) >= 2
    }
}

/// Build an image (~18 MiB, larger than several scan chunks) with three JPEGs at
/// the given byte offsets.
fn image_with_jpegs(offsets: &[usize], jpegs: &[Vec<u8>]) -> Vec<u8> {
    let mut v = vec![0u8; 18 * MIB];
    for (off, jpeg) in offsets.iter().zip(jpegs) {
        v[*off..*off + jpeg.len()].copy_from_slice(jpeg);
    }
    v
}

fn opts(out: &std::path::Path, checkpoint: &std::path::Path, resume: bool) -> CarveOptions {
    CarveOptions {
        output_dir: out.to_path_buf(),
        start: 0,
        end: None,
        min_size: 0,
        max_size: None,
        max_files: None,
        allow_nested: false,
        validate: true,
        dedup: false,
        progress: false,
        checkpoint: Some(checkpoint.to_path_buf()),
        resume,
        organize: false,
        dry_run: false,
        align: 1,
    }
}

#[test]
fn interrupted_scan_resumes_from_checkpoint() {
    let jpegs = vec![
        common::jpeg(&vec![0x11u8; 2000]),
        common::jpeg(&vec![0x22u8; 2000]),
        common::jpeg(&vec![0x33u8; 2000]),
    ];
    let offsets = [MIB, 9 * MIB, 17 * MIB];
    let img = image_with_jpegs(&offsets, &jpegs);

    let tmp = tempfile::tempdir().unwrap();
    let img_path = tmp.path().join("disk.img");
    std::fs::write(&img_path, &img).unwrap();
    let out = tmp.path().join("out");
    let checkpoint = tmp.path().join("scan.checkpoint");
    let source = Source::open(&img_path).unwrap();

    // First run is interrupted after the first 8 MiB chunk: it recovers only the
    // JPEG near the start and writes a checkpoint.
    let sink = CancelAfterFirstChunk {
        updates: AtomicU64::new(0),
    };
    let first =
        carver::carve(&source, &all_sigs(), &opts(&out, &checkpoint, false), &sink).unwrap();
    assert_eq!(first.files_recovered, 1, "only the first JPEG so far");
    assert!(checkpoint.exists(), "checkpoint written on interruption");

    // Resume: the remaining two JPEGs are recovered, and the manifest covers all
    // three (the checkpoint carried the first run's row forward).
    let second = carver::carve(
        &source,
        &all_sigs(),
        &opts(&out, &checkpoint, true),
        &NoProgress,
    )
    .unwrap();
    assert_eq!(second.files_recovered, 3, "all three after resume");
    assert_eq!(second.files.len(), 3, "manifest complete across resume");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 3);

    // Every planted JPEG came back byte-for-byte.
    let mut recovered: Vec<Vec<u8>> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| std::fs::read(e.unwrap().path()).unwrap())
        .collect();
    recovered.sort();
    let mut originals = jpegs.clone();
    originals.sort();
    assert_eq!(recovered, originals);
}

#[test]
fn completed_scan_checkpoint_makes_resume_a_noop() {
    let jpegs = vec![common::jpeg(&vec![0x44u8; 2000])];
    let img = image_with_jpegs(&[2 * MIB], &jpegs);

    let tmp = tempfile::tempdir().unwrap();
    let img_path = tmp.path().join("disk.img");
    std::fs::write(&img_path, &img).unwrap();
    let out = tmp.path().join("out");
    let checkpoint = tmp.path().join("scan.checkpoint");
    let source = Source::open(&img_path).unwrap();

    // A full run writes a checkpoint at the end (pos == end).
    let full = carver::carve(
        &source,
        &all_sigs(),
        &opts(&out, &checkpoint, false),
        &NoProgress,
    )
    .unwrap();
    assert_eq!(full.files_recovered, 1);

    // Resuming a completed scan scans nothing new and recovers no extra files.
    let again = carver::carve(
        &source,
        &all_sigs(),
        &opts(&out, &checkpoint, true),
        &NoProgress,
    )
    .unwrap();
    assert_eq!(
        again.files_recovered, 1,
        "resume after completion is a no-op"
    );
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
}

fn all_sigs() -> Vec<&'static unearth::signatures::Signature> {
    unearth::signatures::select(&[]).unwrap()
}

#[cfg(windows)]
#[test]
fn legacy_checkpoint_is_replayed_before_migration() {
    use std::fs::{self, File, FileTimes};
    use std::os::windows::fs::FileTimesExt;
    use std::time::UNIX_EPOCH;
    use unearth::hash::{digest, to_hex};

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.img");
    let other = dir.path().join("other.img");
    let out = dir.path().join("out");
    let checkpoint = dir.path().join("scan.chk");
    let mut image = vec![0; 32768];
    let first = common::jpeg(&[11; 1024]);
    let second = common::jpeg(&[22; 1024]);
    image[512..512 + first.len()].copy_from_slice(&first);
    image[16384..16384 + second.len()].copy_from_slice(&second);
    fs::write(&input, &image).unwrap();
    let mut options = opts(&out, &checkpoint, false);
    options.dedup = true;
    options.organize = true;
    options.max_files = Some(1);
    let active = all_sigs();
    let source = Source::open(&input).unwrap();
    let saved = carver::carve(&source, &active, &options, &NoProgress).unwrap();
    assert_eq!(saved.files.len(), 1);
    let export = out.join(&saved.files[0].name);
    let original = same_file::Handle::from_path(&export).unwrap();

    // Reconstruct the old producer independently. It saved the next signature
    // offset, which can fall inside the last successfully exported JPEG.
    let m = fs::metadata(&input).unwrap();
    let created = m.created().unwrap();
    let modified = m.modified().unwrap();
    let root = fs::canonicalize(&out).unwrap();
    let old = format!(
        "32768:{}:{} {root:?} 0 32768 0 None false true true true 1 {active:?}",
        created.duration_since(UNIX_EPOCH).unwrap().as_nanos(),
        modified.duration_since(UNIX_EPOCH).unwrap().as_nanos()
    );
    let key = format!("key {}", to_hex(&digest(old.as_bytes())));
    let current = fs::read_to_string(&checkpoint).unwrap();
    let body = current.rsplit_once("checksum ").unwrap().0;
    let body = body.replace(body.lines().nth(1).unwrap(), &key);
    let legacy = format!("{body}checksum {}\n", to_hex(&digest(body.as_bytes())));
    fs::write(&checkpoint, &legacy).unwrap();
    options.resume = true;
    options.max_files = None;
    let copy_times = || {
        File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_times(FileTimes::new().set_created(created).set_modified(modified))
            .unwrap();
    };
    image[512..512 + first.len()].fill(0);
    fs::write(&other, &image).unwrap();
    copy_times();
    let err = carver::carve(
        &Source::open(&other).unwrap(),
        &active,
        &options,
        &NoProgress,
    )
    .err()
    .unwrap();
    assert!(err.to_string().contains("replay"), "{err}");
    assert_eq!(fs::read_to_string(&checkpoint).unwrap(), legacy);
    assert_eq!(fs::read(&export).unwrap(), first);
    fs::write(&export, b"tampered").unwrap();
    assert!(carver::carve(&source, &active, &options, &NoProgress).is_err());
    assert_eq!(fs::read_to_string(&checkpoint).unwrap(), legacy);
    fs::write(&export, &first).unwrap();
    let cancel = CancelAfterFirstChunk {
        updates: AtomicU64::new(0),
    };
    assert!(carver::carve(&source, &active, &options, &cancel).is_err());
    assert_eq!(fs::read_to_string(&checkpoint).unwrap(), legacy);
    assert_eq!(fs::read(&export).unwrap(), first);
    let result = carver::carve(&source, &active, &options, &NoProgress).unwrap();
    assert_eq!(result.files.len(), 2);
    assert_eq!(original, same_file::Handle::from_path(&export).unwrap());
    assert_eq!(fs::read(out.join(&result.files[1].name)).unwrap(), second);
    let upgraded = fs::read_to_string(&checkpoint).unwrap();
    assert!(!upgraded.contains(&key));
    fs::copy(&input, &other).unwrap();
    copy_times();
    assert!(carver::carve(
        &Source::open(&other).unwrap(),
        &active,
        &options,
        &NoProgress
    )
    .is_err());
    assert_eq!(fs::read_to_string(&checkpoint).unwrap(), upgraded);
}

#[cfg(windows)]
#[test]
fn original_v1_chunk_start_is_reconstructed_from_the_manifest() {
    use std::fs;
    use unearth::hash::{digest, to_hex};

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.img");
    let out = dir.path().join("out");
    let checkpoint = dir.path().join("old.chk");
    fs::create_dir(&out).unwrap();
    let first = common::jpeg(&[71; 1000]);
    let second = common::jpeg(&[72; 1000]);
    let mut image = vec![0; 32768];
    image[512..512 + first.len()].copy_from_slice(&first);
    image[16384..16384 + second.len()].copy_from_slice(&second);
    fs::write(&input, &image).unwrap();
    let source = Source::open(&input).unwrap();
    let name = "00000000_0x00000000000200.jpg";
    fs::write(out.join(name), &first).unwrap();
    let n = first.len();
    let sha = to_hex(&digest(&first));
    let old = format!("# unearth scan checkpoint v1\npos 0\nend 32768\nskip_until {}\nfiles 1\nbytes {n}\nrejected 0\nduplicates 0\nfile jpg 512 {n} {sha} {name}\n",512+n);
    let options = opts(&out, &checkpoint, true);
    for invalid in [
        old.replace(name, "../input.img"),
        old.replace("end 32768", "end 99999"),
        old.replace(&sha, &"0".repeat(64)),
        old.trim_end().to_owned(),
    ] {
        fs::write(&checkpoint, &invalid).unwrap();
        assert!(carver::carve(&source, &all_sigs(), &options, &NoProgress).is_err());
        assert_eq!(fs::read_to_string(&checkpoint).unwrap(), invalid);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    }
    fs::write(&checkpoint, old).unwrap();
    let resumed = carver::carve(&source, &all_sigs(), &options, &NoProgress).unwrap();
    assert_eq!(resumed.files_recovered, 2);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
    assert_eq!(fs::read(out.join(&resumed.files[1].name)).unwrap(), second);
    assert_eq!(fs::read(input).unwrap(), image);
    assert!(fs::read_to_string(checkpoint)
        .unwrap()
        .starts_with("# unearth scan checkpoint v2\nkey "));
}
