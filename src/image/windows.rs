//! Windows v3 checks the storage capabilities of the actual job.
//! Never infer identity from timestamps, drive letters or size alone.
use super::*;
mod disk;
pub use disk::image_device;
pub(crate) use disk::{device_path, open_disk, Disk};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path};
use winapi_util::file::{information, typ};
use winsafe::{co, GetDriveType, GetVolumeInformation, GetVolumePathName};

const SHARE_READ: u32 = 1;

pub(super) fn protect_output(open: &mut OpenOptions) {
    // Deny writers and rename/delete while validating and repairing the tail.
    open.share_mode(SHARE_READ);
}

pub(crate) fn ordinary_path(path: &Path) -> Result<()> {
    if device_path(path) {
        bail!("Windows device paths require guarded whole-disk input");
    }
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

struct Volume {
    serial: u64,
    kind: String,
}

fn volume(path: &Path) -> Result<Volume> {
    let path = fs::canonicalize(path)?;
    let name = path.to_str().context("non-Unicode volume path")?;
    let name = name.strip_prefix(r"\\?\").unwrap_or(name);
    let unc = name
        .strip_prefix(r"UNC\")
        .or_else(|| name.strip_prefix(r"\\"));
    let root = if let Some(unc) = unc {
        let mut parts = unc.split('\\');
        let server = parts.next().context("missing server")?;
        let share = parts.next().context("missing share")?;
        format!(r"\\{server}\{share}\")
    } else {
        GetVolumePathName(name)?
    };
    match GetDriveType(Some(&root)) {
        co::DRIVE::FIXED
        | co::DRIVE::REMOTE
        | co::DRIVE::REMOVABLE
        | co::DRIVE::RAMDISK
        | co::DRIVE::CDROM => {}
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
    if serial == 0 || kind.is_empty() {
        bail!("v3 requires an identifiable Windows volume");
    }
    Ok(Volume {
        serial: u64::from(serial),
        kind: kind.to_ascii_lowercase(),
    })
}

// Source and destination handles deny replacement while resolving the wider
// ID. ReFS can return the same low 64 bits for two independent files.
pub(super) fn identity_at(file: &File, path: Option<&Path>) -> Result<String> {
    let Some(path) = path else {
        return identity(file);
    };
    let vol = volume(path)?;
    let info = information(file)?;
    if info.volume_serial_number() != vol.serial
        || same_file::Handle::from_file(file.try_clone()?)? != same_file::Handle::from_path(path)?
    {
        bail!("Windows file or volume changed");
    }
    if vol.kind == "refs" {
        if !file.metadata()?.is_file() || !typ(file)?.is_disk() || info.number_of_links() != 1 {
            bail!("ReFS requires a uniquely identified single-link disk file");
        }
        let file_id::FileId::HighRes {
            volume_serial_number,
            file_id,
        } = file_id::get_high_res_file_id(path)?
        else {
            bail!("missing full ReFS ID")
        };
        if file_id == 0 || volume_serial_number == 0 {
            bail!("empty ReFS identity")
        }
        let birth = info.creation_time().context("missing ReFS creation time")?;
        return Ok(format!("refs:{volume_serial_number}:{file_id}:{birth}"));
    }
    let id = identity(file)?;
    // Preserve the original NTFS serialization byte for byte.
    if vol.kind == "ntfs" {
        Ok(id)
    } else {
        Ok(format!(
            "{}:{}",
            crate::hash::to_hex(&crate::hash::digest(vol.kind.as_bytes())),
            &id[5..]
        ))
    }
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
    existing_file(path)?
        .as_ref()
        .map(|file| identity_at(file, Some(path)))
        .transpose()
}

// Read under the job claim. Deny writes and replacement while binding v3
// to this exact map. Only a v2 header can select the legacy stamp checks.
pub(super) struct SavedMap {
    pub bytes: Vec<u8>,
    pub id: Option<String>,
}

pub(super) fn load_map(path: &Path) -> Result<SavedMap> {
    use std::io::Read;
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let id = if bytes.starts_with(MAP_HEADER.as_bytes()) {
        None
    } else {
        Some(identity_at(&file, Some(path))?)
    };
    Ok(SavedMap { bytes, id })
}

// A failed identity or sharing check must never silently select v2.
pub(super) fn protect_source<S: BlockSource>(
    src: &S,
    opts: &ImageOptions,
    out: &File,
    guarded: bool,
    legacy: bool,
) -> Result<Option<File>> {
    let (Some(file), Some(map)) = (src.backing_file(), opts.map.as_deref()) else {
        return Ok(None);
    };
    if legacy {
        if guarded {
            bail!("guarded device resume requires a verified v3 map");
        }
        let path = src.backing_path().context("missing Windows image path")?;
        ordinary_path(path)?;
        let lock = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ)
            .open(path)?;
        if same_file::Handle::from_file(lock.try_clone()?)?
            != same_file::Handle::from_file(file.try_clone()?)?
            || information(out)?.number_of_links() != 1
        {
            bail!("changed Windows source or linked output");
        }
        return Ok(Some(lock));
    }
    let parent = map
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    volume(parent)?;
    let output_volume = volume(&opts.output)?;
    let end = opts.end.unwrap_or(src.size()).min(src.size());
    if matches!(output_volume.kind.as_str(), "fat" | "fat32")
        && end.saturating_sub(opts.start) > u32::MAX as u64
    {
        bail!("image exceeds the FAT file size limit, choose another destination");
    }
    identity_at(out, Some(&opts.output))?;
    if guarded {
        return Ok(Some(file.try_clone()?));
    }
    let Some(path) = src.backing_path() else {
        return Ok(None);
    };
    ordinary_path(path)?;
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .open(path)
        .context("protecting Windows source against concurrent writes")?;
    if identity_at(&lock, Some(path))? != identity_at(file, Some(path))? {
        bail!("Windows imaging file or volume changed");
    }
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
        assert!(volume(&tmp.path().join("missing")).is_err());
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
