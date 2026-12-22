//! Opt-in Linux whole-disk resume. The default raw-device path never
//! interprets a path, USB port, or capacity alone as persistent identity.
use super::*;
pub(super) mod zfs;
use crate::hash::{digest, to_hex};
use rustix::fs::{major, minor};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt};
use std::path::Path;

fn sys_path(dev: u64) -> Result<PathBuf> {
    fs::canonicalize(format!("/sys/dev/block/{}:{}", major(dev), minor(dev)))
        .context("cannot establish local block storage topology")
}

fn direct_disk(path: &Path) -> Result<&Path> {
    let disk = if path.join("partition").try_exists()? {
        path.parent().context("missing parent disk")?
    } else {
        path
    };
    if !disk.join("device").try_exists()? || fs::read_dir(disk.join("slaves"))?.next().is_some() {
        bail!("virtual or layered storage cannot establish an independent disk");
    }
    Ok(disk)
}

fn independent(dest: &Path, source: &Path) -> Result<()> {
    if dest == source {
        bail!("destination shares the source disk");
    }
    // A partition or alternate path to the same SCSI LUN must also fail.
    let source_id = field(source, "device/wwid")?;
    let mut identified = false;
    for name in ["device/wwid", "wwid"] {
        if dest.join(name).try_exists()? {
            let id = field(dest, name)?;
            if id.eq_ignore_ascii_case(&source_id) {
                bail!("destination has the source WWID");
            }
            identified |= valid_wwid(&id.to_ascii_lowercase());
        }
    }
    // A SCSI destination may be another path to the same LUN. An
    // unrelated identifier scheme cannot establish distinct NAA identity.
    if dest.join("device/type").try_exists()? && !identified {
        bail!("destination SCSI identity is unavailable");
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct Destination {
    dev: u64,
    ino: u64,
    topology: String,
}

fn destination(path: &Path, source: &Path, new: Option<bool>) -> Result<Destination> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir = File::open(parent).context("use an existing destination directory")?;
    let meta = dir.metadata()?;
    if !meta.is_dir() {
        bail!("use an existing destination directory");
    }
    let topology = if let Some(dataset) = zfs::dataset(&dir)? {
        zfs::topology(&dataset, source)?
    } else {
        let backing = sys_path(meta.dev())?;
        let dest = direct_disk(&backing)?;
        independent(dest, source)?;
        let seq: u64 = field(dest, "diskseq")?.parse()?;
        if seq == 0 {
            bail!("unavailable destination disk generation");
        }
        format!("{backing:?}:{seq}")
    };
    match fs::symlink_metadata(path) {
        Ok(m) if new == Some(true) || !m.is_file() || m.nlink() != 1 || m.dev() != meta.dev() => {
            bail!("guarded imaging needs new paths or single-link regular files on resume")
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && new != Some(false) => {}
        Err(e) => return Err(e.into()),
    }
    Ok(Destination {
        dev: meta.dev(),
        ino: meta.ino(),
        topology,
    })
}

fn field(disk: &Path, name: &str) -> Result<String> {
    let value =
        fs::read_to_string(disk.join(name)).with_context(|| format!("reading disk {name}"))?;
    let s = value.trim();
    if s.is_empty() || s.len() > 256 || s.chars().any(char::is_control) {
        bail!("invalid disk {name}");
    }
    Ok(s.into())
}

fn valid_wwid(s: &str) -> bool {
    let Some(id) = s.strip_prefix("naa.") else {
        return false;
    };
    matches!(
        (id.len(), id.as_bytes().first()),
        (16, Some(b'2' | b'5')) | (32, Some(b'6'))
    ) && id.bytes().all(|b| b.is_ascii_hexdigit())
        && id[1..].bytes().any(|b| b != b'0')
}

fn hardware(disk: &Path, size: u64) -> Result<(String, u64, u64)> {
    if field(disk, "ro")? != "1"
        || field(disk, "device/state")? != "running"
        || field(disk, "device/type")? != "0"
        || fs::read_dir(disk.join("holders"))?.next().is_some()
    {
        bail!("source must be an unclaimed, online, kernel read-only disk");
    }
    let id = field(disk, "device/wwid")?;
    if !valid_wwid(&id) {
        bail!("missing strong disk NAA identifier");
    }
    let logical: u64 = field(disk, "queue/logical_block_size")?.parse()?;
    let physical: u64 = field(disk, "queue/physical_block_size")?.parse()?;
    if field(disk, "size")?.parse::<u64>()?.checked_mul(512) != Some(size)
        || size < 8 * 1024 * 1024
        || !matches!(logical, 512 | 4096)
        || !physical.is_power_of_two()
        || physical < logical
        || physical > 65536
        || !size.is_multiple_of(logical)
    {
        bail!("inconsistent disk geometry");
    }
    let vendor = field(disk, "device/vendor")?;
    let model = field(disk, "device/model")?;
    let serial = fs::read(disk.join("device/vpd_pg80")).context("disk has no unit serial page")?;
    if serial.len() < 5
        || serial[1] != 0x80
        || usize::from(u16::from_be_bytes([serial[2], serial[3]])) != serial.len() - 4
        || !serial[4..]
            .iter()
            .any(|b| b.is_ascii_alphanumeric() && *b != b'0')
    {
        bail!("invalid disk serial page");
    }
    let seq: u64 = field(disk, "diskseq")?.parse()?;
    if seq == 0 {
        bail!("unavailable disk generation");
    }
    let id = format!(
        "{id}\n{vendor}\n{model}\n{}\n{size}:{logical}:{physical}",
        to_hex(&digest(&serial))
    );
    Ok((to_hex(&digest(id.as_bytes())), seq, logical))
}

// Read only discriminating samples. Never replace an unreadable fingerprint
// with zeros or assume the disk matches merely because it has the same size.
fn samples(file: &File, size: u64) -> Result<String> {
    media_samples(size, |offset, buf| Ok(file.read_exact_at(buf, offset)?))
}

// Guarded acquisitions must not issue smaller retry reads than the disk's
// logical sector or silently clamp a requested end beyond the device.
fn aligned_range(opts: &ImageOptions, size: u64, logical: u64) -> Result<()> {
    let end = opts.end.unwrap_or(size);
    if end > size
        || opts.start >= end
        || !end.is_multiple_of(logical)
        || !opts.start.is_multiple_of(logical)
        || opts.sector_size < logical
        || opts.sector_size > IMAGE_CHUNK as u64
        || !opts.sector_size.is_multiple_of(logical)
    {
        bail!("use disk-aligned offsets and --sector-size {logical}");
    }
    Ok(())
}

/// Verify identity and topology before creating output or accepting a map.
/// The live disk generation is session-local so reconnects can change paths.
pub fn image_device(
    src: &Source,
    opts: &ImageOptions,
    progress: &dyn ProgressSink,
    summary: Option<&Path>,
) -> Result<ImageStats> {
    if !src.protected || !src.file().metadata()?.file_type().is_block_device() {
        bail!("exclusive block source required");
    }
    let map = opts
        .map
        .as_deref()
        .context("guarded imaging requires --map")?;
    let disk = sys_path(src.file().metadata()?.rdev())?;
    if direct_disk(&disk)? != disk {
        bail!("use a whole disk, not a partition");
    }
    let live = hardware(&disk, src.size)?;
    aligned_range(opts, src.size, live.2)?;
    // A duplicated bridge identifier is ambiguous even if one of the
    // currently attached devices happens to have different content.
    let id = field(&disk, "device/wwid")?;
    for entry in fs::read_dir("/sys/block")? {
        let other = entry?.path();
        if other.join("device/wwid").try_exists()?
            && field(&other, "device/wwid")?.eq_ignore_ascii_case(&id)
            && fs::canonicalize(&other)? != disk
        {
            bail!("duplicate source WWID");
        }
    }
    let output_destination = destination(&opts.output, &disk, Some(!opts.resume))?;
    let map_destination = destination(map, &disk, Some(!opts.resume))?;
    let summary_destination = if let Some(path) = summary {
        let stamp = destination(path, &disk, Some(true))?;
        check_distinct_paths(path, &opts.output)?;
        check_distinct_paths(path, map)?;
        Some(stamp)
    } else {
        None
    };
    let fingerprint = samples(src.file(), src.size)?;
    let check = |verify_samples: bool| {
        if hardware(&disk, src.size)? != live {
            bail!("source disconnected or changed during imaging");
        }
        if destination(&opts.output, &disk, None)? != output_destination
            || destination(map, &disk, None)? != map_destination
            || summary
                .zip(summary_destination.as_ref())
                .is_some_and(|(path, original)| {
                    !destination(path, &disk, None).is_ok_and(|s| &s == original)
                })
        {
            bail!("destination topology changed during imaging");
        }
        if verify_samples && samples(src.file(), src.size)? != fingerprint {
            bail!("source content changed before checkpoint");
        }
        Ok(())
    };
    check(false)?;
    let guard = Guard {
        stamp: format!("linux-disk-1:{}:{fingerprint}", live.0),
        check: &check,
        owner: std::cell::RefCell::new(None),
        output: &opts.output,
    };
    image_inner(src, opts, progress, Some(guard))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_destination_aliases_and_missing_scsi_identity() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        fs::create_dir_all(source.join("device")).unwrap();
        fs::create_dir_all(target.join("device")).unwrap();
        fs::write(source.join("device/wwid"), "naa.5000123456789abc").unwrap();
        fs::write(target.join("device/type"), "0").unwrap();
        assert!(independent(&source, &source).is_err());
        assert!(independent(&target, &source).is_err());
        fs::write(target.join("device/wwid"), "t10.unproven").unwrap();
        assert!(independent(&target, &source).is_err());
        fs::write(target.join("device/wwid"), "naa.5000123456789ABC").unwrap();
        assert!(independent(&target, &source).is_err());
        fs::write(target.join("device/wwid"), "naa.5000123456789def").unwrap();
        assert!(independent(&target, &source).is_ok());
    }

    #[test]
    fn guarded_ranges_follow_logical_sectors_at_four_tb() {
        let size = 4_000_000_000_000;
        for logical in [512, 4096] {
            let mut opts = ImageOptions {
                start: size - 64 * 1024,
                end: Some(size),
                sector_size: logical,
                ..Default::default()
            };
            assert!(aligned_range(&opts, size, logical).is_ok());
            opts.start += 1;
            assert!(aligned_range(&opts, size, logical).is_err());
            opts.start -= 1;
            opts.end = Some(size + logical);
            assert!(aligned_range(&opts, size, logical).is_err());
            opts.end = Some(size);
            opts.sector_size = logical / 2;
            assert!(aligned_range(&opts, size, logical).is_err());
            opts.sector_size = IMAGE_CHUNK as u64 + logical;
            assert!(aligned_range(&opts, size, logical).is_err());
        }
    }

    #[test]
    fn refuses_ambiguous_identifiers() {
        for value in [
            "",
            "usb-1234",
            "naa.5000000000000000",
            "naa.5",
            "naa.500xxxxxxxxxxxxx",
            "naa.3000123456789abc",
            "naa.6000123456789abc",
            "naa.0000000000000000",
        ] {
            assert!(!valid_wwid(value));
        }
        assert!(valid_wwid("naa.5000123456789abc"));
    }
    #[test]
    fn changed_samples_cannot_publish_completion() {
        use crate::carver::NoProgress;
        use std::cell::{Cell, RefCell};
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("input");
        fs::write(&source, [1; 4096]).unwrap();
        let src = Source::open(&source).unwrap();
        let map = tmp.path().join("map");
        let opts = ImageOptions {
            map: Some(map.clone()),
            output: tmp.path().join("out"),
            ..Default::default()
        };
        let checks = Cell::new(0);
        let check = |commit| {
            if commit {
                checks.set(checks.get() + 1);
                if checks.get() > 1 {
                    bail!("source content changed before checkpoint");
                }
            }
            Ok(())
        };
        let guard = Guard {
            stamp: "mock".into(),
            output: &opts.output,
            owner: RefCell::new(None),
            check: &check,
        };
        let result = image_inner(&src, &opts, &NoProgress, Some(guard));
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("source content changed"));
        assert_eq!(V3::decode(&fs::read(map).unwrap(), 0, 4096).unwrap().pos, 0);
        assert_eq!(fs::metadata(&opts.output).unwrap().mode() & 0o077, 0);
        assert_eq!(fs::read(source).unwrap(), [1; 4096]);
    }
    #[test]
    fn guarded_summary_never_clobbers() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("report");
        let input = tmp.path().join("input");
        fs::write(&input, [1]).unwrap();
        let mut src = Source::open(&input).unwrap();
        src.protected = true;
        src.write_sidecar(&path, b"first").unwrap();
        assert!(src.write_sidecar(&path, b"second").is_err());
        assert_eq!(fs::read(path).unwrap(), b"first");
    }

    #[test]
    fn fingerprints_bind_partition_table_and_interior() {
        let mut f = tempfile::tempfile().unwrap();
        let size = 16 * 1024 * 1024;
        f.set_len(size).unwrap();
        assert!(samples(&f, size).is_err());
        f.write_all(b"partition table").unwrap();
        f.write_all_at(b"end", size - 3).unwrap();
        let initial = samples(&f, size).unwrap();
        f.write_all_at(b"other", 0).unwrap();
        assert_ne!(samples(&f, size).unwrap(), initial);
        f.write_all_at(b"partition table", 0).unwrap();
        f.write_all_at(b"interior", size / 2 - 65536).unwrap();
        assert_ne!(samples(&f, size).unwrap(), initial);
        f.set_len(size - 1).unwrap();
        assert!(samples(&f, size).is_err());
    }
}
