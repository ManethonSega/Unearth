//! Windows v3 is restricted to regular files on local fixed NTFS volumes.
//! Never infer identity from timestamps, drive letters or size alone.
use super::*;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path};
use winapi_util::file::{information, typ};
use winsafe::{co, GetDriveType, GetVolumeInformation, GetVolumePathName};

const SHARE_READ: u32 = 1;

pub(super) fn protect_output(open: &mut OpenOptions) {
    // Deny writers and rename/delete while validating and repairing the tail.
    open.share_mode(SHARE_READ);
}

pub(super) fn ordinary_path(path: &Path) -> Result<()> {
    for part in path.components() {
        if let Component::Normal(name) = part {
            let name = name.to_str().context("non-Unicode imaging path")?;
            if name.contains(':') || name.ends_with(['.', ' ']) {
                bail!("ambiguous Windows imaging path or alternate data stream");
            }
        }
    }
    Ok(())
}

fn local_ntfs(path: &Path) -> Result<Option<u64>> {
    let path = fs::canonicalize(path)?;
    let name = path.to_str().context("non-Unicode volume path")?;
    let name = name.strip_prefix(r"\\?\").unwrap_or(name);
    if name.as_bytes().get(1) != Some(&b':') {
        return Ok(None);
    }
    let root = GetVolumePathName(name)?;
    match GetDriveType(Some(&root)) {
        co::DRIVE::FIXED => {}
        co::DRIVE::REMOTE | co::DRIVE::REMOVABLE | co::DRIVE::RAMDISK | co::DRIVE::CDROM => {
            return Ok(None)
        }
        _ => bail!("cannot determine Windows volume type"),
    }
    let mut serial = 0;
    let mut kind = String::new();
    GetVolumeInformation(
        Some(&root),
        None,
        Some(&mut serial),
        None,
        None,
        Some(&mut kind),
    )?;
    if !kind.eq_ignore_ascii_case("NTFS") {
        return Ok(None);
    }
    if serial == 0 {
        bail!("v3 requires an identifiable NTFS volume");
    }
    Ok(Some(u64::from(serial)))
}

pub(super) fn identity(file: &File) -> Result<String> {
    let info = information(file)?;
    if !file.metadata()?.is_file()
        || !typ(file)?.is_disk()
        || info.volume_serial_number() == 0
        || info.file_index() == 0
        || info.number_of_links() != 1
    {
        bail!("v3 requires a uniquely identified single-link disk file");
    }
    let birth = info
        .creation_time()
        .context("file creation time unavailable")?;
    Ok(format!(
        "ntfs:{}:{}:{birth}",
        info.volume_serial_number(),
        info.file_index()
    ))
}

// A separate claim survives atomic replacement of the map itself. Never
// open or delete a pre-existing claim. Windows cleans up on process exit.
pub(super) fn claim(map: &Path) -> Result<File> {
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let mut name = map.as_os_str().to_owned();
    name.push(".unearth-lock");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(DELETE_ON_CLOSE)
        .open(name)
        .context("cannot claim the Windows image map")
}

pub(super) fn map_identity(path: &Path) -> Result<Option<String>> {
    existing_file(path)?.as_ref().map(identity).transpose()
}

// A missing capability keeps fresh jobs on v2. A lock conflict or changed
// path on an eligible volume must stop the job, never weaken validation.
pub(super) fn protect_source<S: BlockSource>(
    src: &S,
    opts: &ImageOptions,
    out: &File,
) -> Result<Option<File>> {
    let (Some(path), Some(file), Some(map)) =
        (src.backing_path(), src.backing_file(), opts.map.as_deref())
    else {
        return Ok(None);
    };
    ordinary_path(path)?;
    let parent = map
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let (Some(input_volume), Some(output_volume), Some(_)) = (
        local_ntfs(path)?,
        local_ntfs(&opts.output)?,
        local_ntfs(parent)?,
    ) else {
        return Ok(None);
    };
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .open(path)
        .context("protecting Windows source against concurrent writes")?;
    if identity(&lock)? != identity(file)?
        || information(file)?.volume_serial_number() != input_volume
        || information(out)?.volume_serial_number() != output_volume
    {
        bail!("Windows imaging file or volume changed");
    }
    identity(out)?;
    Ok(Some(lock))
}

// The staged file is already flushed. Keep its original open handle through
// the same-directory replacement, including when it becomes a live journal.
pub(super) fn publish(tmp: tempfile::NamedTempFile, path: &Path) -> Result<File> {
    let (file, staging) = tmp.keep().map_err(|error| error.error)?;
    // MoveFileExW with both REPLACE_EXISTING and WRITE_THROUGH.
    if let Err(error) = atomicwrites::replace_atomic(&staging, path) {
        drop(file);
        let _ = fs::remove_file(staging);
        return Err(error.into());
    }
    file.sync_all()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::carver::NoProgress;
    use std::fs::FileTimes;
    use std::os::windows::fs::FileTimesExt;

    fn fixture(dir: &Path) -> (PathBuf, ImageOptions) {
        let input = dir.join("源-😀.img");
        fs::write(&input, [0x5a; 8192]).unwrap();
        let opts = ImageOptions {
            output: dir.join("copie.img"),
            map: Some(dir.join("état.map")),
            ..Default::default()
        };
        (input, opts)
    }

    #[test]
    fn in_place_edit_with_restored_last_write_time_cannot_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let (input, mut opts) = fixture(tmp.path());
        let src = Source::open(&input).unwrap();
        image(&src, &opts, &NoProgress).unwrap();
        let before = file_stamp(src.file()).unwrap();
        let modified = src.file().metadata().unwrap().modified().unwrap();
        let mut writer = OpenOptions::new().write(true).open(&input).unwrap();
        writer.write_all(&[0x91; 512]).unwrap();
        writer.set_modified(modified).unwrap();
        drop(writer);
        assert_eq!(file_stamp(src.file()).unwrap(), before);
        let path = opts.map.as_ref().unwrap();
        let map = fs::read(path).unwrap();
        opts.resume = true;
        let Err(err) = image(&src, &opts, &NoProgress) else {
            panic!("changed source was accepted")
        };
        assert!(err.to_string().contains("Windows source differs"), "{err}");
        assert_eq!(fs::read(path).unwrap(), map);
        assert_eq!(fs::read(&opts.output).unwrap(), [0x5a; 8192]);
    }

    #[test]
    fn competing_map_claim_and_existing_map_preserve_outputs() {
        let tmp = tempfile::tempdir().unwrap();
        let (input, opts) = fixture(tmp.path());
        let src = Source::open(&input).unwrap();
        let path = opts.map.as_ref().unwrap();
        fs::write(&opts.output, b"preserve").unwrap();
        let owner = claim(path).unwrap();
        assert!(image(&src, &opts, &NoProgress).is_err());
        assert_eq!(fs::read(&opts.output).unwrap(), b"preserve");
        drop(owner);
        fs::write(path, b"unrelated").unwrap();
        assert!(image(&src, &opts, &NoProgress).is_err());
        assert_eq!(fs::read(path).unwrap(), b"unrelated");
        assert_eq!(fs::read(&opts.output).unwrap(), b"preserve");
    }

    #[test]
    fn missing_volume_path_is_an_error_not_an_unsupported_volume() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(local_ntfs(&tmp.path().join("missing")).is_err());
    }

    #[test]
    fn ntfs_replacements_with_identical_legacy_stamps_are_refused() {
        for replace_source in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let (input, mut opts) = fixture(tmp.path());
            image(&Source::open(&input).unwrap(), &opts, &NoProgress).unwrap();
            let map = opts.map.as_ref().unwrap();
            let before = fs::read_to_string(map).unwrap();
            assert!(before.contains("\nsource ntfs:") && before.contains("\noutput ntfs:"));
            let target = if replace_source { &input } else { &opts.output };
            let old = File::open(target).unwrap();
            let meta = old.metadata().unwrap();
            fs::rename(target, tmp.path().join("old")).unwrap();
            let mut new = File::create(target).unwrap();
            new.write_all(&[0x5a; 8192]).unwrap();
            new.set_times(
                FileTimes::new()
                    .set_created(meta.created().unwrap())
                    .set_modified(meta.modified().unwrap()),
            )
            .unwrap();
            drop(new);
            let replaced = File::open(target).unwrap();
            assert_eq!(file_stamp(&old).unwrap(), file_stamp(&replaced).unwrap());
            assert_ne!(identity(&old).unwrap(), identity(&replaced).unwrap());
            opts.resume = true;
            assert!(image(&Source::open(&input).unwrap(), &opts, &NoProgress).is_err());
            assert_eq!(fs::read_to_string(map).unwrap(), before);
            assert_eq!(fs::read(&opts.output).unwrap(), [0x5a; 8192]);
            assert_eq!(fs::read(&input).unwrap(), [0x5a; 8192]);
        }
    }

    #[test]
    fn sharing_conflicts_preserve_the_image_and_map() {
        let tmp = tempfile::tempdir().unwrap();
        let (input, mut opts) = fixture(tmp.path());
        let src = Source::open(&input).unwrap();
        image(&src, &opts, &NoProgress).unwrap();
        opts.resume = true;
        let map = opts.map.as_ref().unwrap();
        let before = fs::read(map).unwrap();
        for path in [&input, &opts.output] {
            let writer = OpenOptions::new().write(true).open(path).unwrap();
            assert!(image(&src, &opts, &NoProgress).is_err());
            drop(writer);
            assert_eq!(fs::read(map).unwrap(), before);
            assert_eq!(fs::read(&opts.output).unwrap(), [0x5a; 8192]);
        }
        image(&src, &opts, &NoProgress).unwrap();
    }

    #[test]
    fn alternate_streams_and_hard_link_aliases_cannot_be_destinations() {
        let tmp = tempfile::tempdir().unwrap();
        let (input, mut opts) = fixture(tmp.path());
        let src = Source::open(&input).unwrap();
        fs::hard_link(&input, &opts.output).unwrap();
        assert!(image(&src, &opts, &NoProgress).is_err());
        fs::remove_file(&opts.output).unwrap();
        opts.output = tmp.path().join("source:alternate");
        assert!(image(&src, &opts, &NoProgress).is_err());
        assert!(!tmp.path().join("source").exists());
        assert_eq!(fs::read(input).unwrap(), [0x5a; 8192]);
        assert!(!opts.map.unwrap().exists());
    }
}
