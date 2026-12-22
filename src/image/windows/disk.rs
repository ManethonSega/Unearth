//! Guarded Windows whole-disk input. Never set disk attributes, bring disks
//! online, or request write access. Device numbers are locators, not IDs.
use super::*;
use crate::hash::{digest, to_hex};
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout, Command, Stdio};

const PREFIX: &str = r"\\.\PhysicalDrive";

pub(crate) fn device_path(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::DeviceNS(_) | std::path::Prefix::Verbatim(_)))
}

fn number(path: &Path) -> Result<u32> {
    let name = path.to_str().context("invalid physical drive name")?;
    let n: u32 = name
        .get(PREFIX.len()..)
        .context("expected PhysicalDriveN")?
        .parse()?;
    if !name.eq_ignore_ascii_case(&format!("{PREFIX}{n}")) {
        bail!("expected a whole Windows PhysicalDriveN");
    }
    Ok(n)
}

#[derive(PartialEq, Eq)]
pub(crate) struct Disk {
    pub(crate) size: u64,
    sector: u64,
    id: String,
}

// One synchronous request per check. Closing stdin on drop terminates
// the query helper. No background polling or changes to device state.
struct Query {
    child: Child,
    replies: BufReader<ChildStdout>,
}

impl Drop for Query {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

impl Query {
    fn new(n: u32) -> Result<Self> {
        let system = PathBuf::from(winsafe::GetSystemDirectory()?);
        let home = system.join(r"WindowsPowerShell\v1.0");
        // Only the parsed u32 is substituted. Neither device strings nor user
        // paths enter PowerShell code. Load the OS module from its own directory.
        let script = r#"
$ErrorActionPreference = 'Stop'
Import-Module "$PSHOME\Modules\Storage\Storage.psd1"
while ([Console]::ReadLine() -eq 'check') {
$all = @(Get-Disk)
$d = @($all | Where-Object Number -eq DISK_NUMBER)
if ($d.Count -ne 1) { exit 2 }
$d = $d[0]
if ($d.IsReadOnly -ne $true -or $d.IsBoot -or $d.IsSystem -or $d.IsOffline) { exit 3 }
$id = ([string]$d.UniqueId).Trim()
if (!$id -or $id -match '^[0\-{} ]+$' -or @($all | Where-Object { ([string]$_.UniqueId).Trim() -eq $id }).Count -ne 1) { exit 4 }
$key = @($id, $d.SerialNumber, $d.Guid, $d.PhysicalSectorSize, $d.BusType) -join '|'
[Console]::WriteLine("$($d.Size) $($d.LogicalSectorSize) " + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($key)))
}
"#.replace("DISK_NUMBER", &n.to_string());
        let mut child = Command::new(home.join("powershell.exe"))
            .current_dir(&system)
            .env("PSModulePath", home.join("Modules"))
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &script,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let replies = BufReader::new(
            child
                .stdout
                .take()
                .context("missing Storage response pipe")?,
        );
        Ok(Self { child, replies })
    }

    fn inspect(&mut self) -> Result<Disk> {
        let input = self
            .child
            .stdin
            .as_mut()
            .context("missing Storage query pipe")?;
        input.write_all(b"check\r\n")?;
        let mut text = String::new();
        if self.replies.read_line(&mut text)? == 0 {
            bail!(
                "cannot establish a unique online read-only non-system disk (Storage query {})",
                self.child.wait()?
            );
        }
        let fields = text.split_whitespace().collect::<Vec<_>>();
        let [size, sector, key] = fields.as_slice() else {
            bail!("invalid disk query response")
        };
        let size: u64 = size.parse()?;
        let sector: u64 = sector.parse()?;
        if !(512..=65536).contains(&sector)
            || !sector.is_power_of_two()
            || size < 9 * sector
            || !size.is_multiple_of(sector)
        {
            bail!("invalid Windows disk geometry");
        }
        Ok(Disk {
            size,
            sector,
            id: to_hex(&digest(key.as_bytes())),
        })
    }
}

pub(crate) fn open_disk(path: &Path) -> Result<(File, Disk)> {
    let n = number(path)?;
    let mut query = Query::new(n)?;
    let before = query.inspect()?;
    let handle = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .open(path)?;
    if !typ(&handle)?.is_disk() || query.inspect()? != before {
        bail!("Windows disk changed while opening");
    }
    Ok((handle, before))
}

fn fingerprint(src: &Source, d: &Disk) -> Result<String> {
    let samples = media_samples(d.size, |at, buf| {
        if src.read_at(at, buf)? != buf.len() {
            bail!("short disk fingerprint read");
        }
        Ok(())
    })?;
    Ok(format!(
        "windisk:{}:{}:{}:{samples}",
        d.id, d.size, d.sector
    ))
}

/// Image an already read-only whole disk. The pinned handle, disk ID,
/// geometry, samples and committed readable bytes must agree on resume.
pub fn image_device(
    src: &Source,
    opts: &ImageOptions,
    progress: &dyn ProgressSink,
    summary: Option<&Path>,
) -> Result<ImageStats> {
    let d = src
        .disk
        .as_ref()
        .context("protected Windows disk required")?;
    let n = number(&src.path)?;
    let map = opts
        .map
        .as_deref()
        .context("guarded imaging requires --map")?;
    if let Some(path) = summary {
        ordinary_path(path)?;
        check_distinct_paths(path, map)?;
        check_distinct_paths(path, &opts.output)?;
        if path.try_exists()? {
            bail!("guarded summary already exists");
        }
    }
    let end = opts.end.unwrap_or(d.size);
    if end > d.size
        || end <= opts.start
        || !end.is_multiple_of(d.sector)
        || !opts.start.is_multiple_of(d.sector)
        || !opts.sector_size.is_multiple_of(d.sector)
        || opts.sector_size == 0
    {
        bail!("use disk-aligned offsets and --sector-size {}", d.sector);
    }
    let query = std::cell::RefCell::new(Query::new(n)?);
    if query.borrow_mut().inspect()? != *d {
        bail!("Windows disk state changed");
    }
    let stamp = fingerprint(src, d)?;
    let check = |commit| {
        if query.borrow_mut().inspect()? != *d || (commit && fingerprint(src, d)? != stamp) {
            bail!("Windows disk changed or detached");
        }
        Ok(())
    };
    let guard = Guard {
        stamp: stamp.clone(),
        check: &check,
        owner: Default::default(),
        output: &opts.output,
    };
    let result = image_inner(src, opts, progress, Some(guard))?;
    if query.borrow_mut().inspect()? != *d {
        bail!("Windows disk state changed");
    }
    Ok(result)
}

#[test]
fn accepts_only_explicit_physical_drive_numbers() {
    for raw in [
        r"\\.\PhysicalDrive2",
        r"\\?\PhysicalDrive2",
        r"\\?\GLOBALROOT\Device\Harddisk0",
    ] {
        assert!(device_path(Path::new(raw)));
        assert!(ordinary_path(Path::new(raw)).is_err());
    }
    for file in [
        r"\\?\C:\image.img",
        r"\\?\UNC\server\share\file",
        r"D:\file",
    ] {
        assert!(ordinary_path(Path::new(file)).is_ok());
    }
    assert_eq!(number(Path::new(r"\\.\PhysicalDrive23")).unwrap(), 23);
    for bad in [
        r"\\.\C:",
        r"\\.\PhysicalDrive1\foo",
        r"\\.\PhysicalDrive-1",
        r"\\.\PhysicalDrive1;echo",
        r"\\.\PhysicalDrive01",
        r"\\server\share",
    ] {
        assert!(number(Path::new(bad)).is_err());
    }
}

#[test]
fn ambiguous_disk_samples_are_rejected() {
    let repeated = |_: u64, buf: &mut [u8]| {
        buf.fill(0);
        buf[0] = 1;
        Ok(())
    };
    assert!(media_samples(1024 * 1024, repeated).is_err());
    assert!(media_samples(1024 * 1024, |_, _| Ok(())).is_err());
}
