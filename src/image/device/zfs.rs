//! Linux ZFS destination qualification. Only use read-only administrative
//! queries. Never create, import, modify, repair, or export a pool.
use super::*;
use std::collections::BTreeSet;
use std::os::fd::AsRawFd;
use std::process::Command;

fn dataset_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.:".contains(&b))
        && name.split('/').all(|s| !s.is_empty())
}

// The opened directory's mount ID disambiguates bind mounts, overmounts,
// and otherwise identical anonymous ZFS device numbers.
pub(super) fn dataset(parent: &File) -> Result<Option<String>> {
    let fd = fs::read_to_string(format!("/proc/self/fdinfo/{}", parent.as_raw_fd()))?;
    let id = fd
        .lines()
        .find_map(|s| s.strip_prefix("mnt_id:").map(str::trim))
        .context("missing destination mount ID")?;
    let table = fs::read_to_string("/proc/self/mountinfo")?;
    let entry = table
        .lines()
        .find(|s| s.split_whitespace().next() == Some(id))
        .context("destination mount no longer exists")?;
    let (_, after) = entry.split_once(" - ").context("invalid mount record")?;
    let mut fields = after.split_whitespace();
    if fields.next() != Some("zfs") {
        return Ok(None);
    }
    let name = fields.next().context("missing ZFS dataset")?;
    if !dataset_name(name) {
        bail!("unrecognized ZFS dataset name");
    }
    Ok(Some(name.to_owned()))
}

fn query(tool: &str, args: &[&str]) -> Result<String> {
    // Do not execute arbitrary programs from the caller's PATH in a
    // potentially privileged acquisition.
    let path = ["/usr/sbin", "/sbin", "/usr/bin"]
        .iter()
        .map(|dir| Path::new(dir).join(tool))
        .find(|p| p.is_file())
        .context("OpenZFS administrative tools are unavailable")?;
    let output = Command::new(path)
        .env_clear()
        .env("LC_ALL", "C")
        .args(args)
        .output()
        .context("querying ZFS destination")?;
    if !output.status.success() {
        bail!("cannot establish ZFS destination topology");
    }
    Ok(String::from_utf8(output.stdout)?)
}

// A strict subset of the documented -P -L status representation. Do not
// skip unknown rows: they might describe an additional allocation class.
// Refuse degraded/missing, replacing, file-backed, or unfamiliar vdevs.
fn members(status: &str, pool: &str) -> Result<(BTreeSet<PathBuf>, String)> {
    let mut lines = status.lines();
    lines
        .find(|s| s.trim() == "config:")
        .context("ZFS status lacks a config section")?;
    let columns = lines
        .find(|s| !s.trim().is_empty())
        .context("ZFS status lacks columns")?;
    if columns.split_whitespace().collect::<Vec<_>>() != ["NAME", "STATE", "READ", "WRITE", "CKSUM"]
    {
        bail!("unknown ZFS status format");
    }
    let mut root = None;
    let mut devices = BTreeSet::new();
    let mut classes = BTreeSet::new();
    let mut group: Option<(usize, usize, usize)> = None;
    let mut class = "data";
    let mut data_leaves = 0;
    let mut class_leaves = 0;
    let mut normalized = String::new();
    let mut ended = false;
    for line in &mut lines {
        let row: Vec<_> = line.split_whitespace().collect();
        if row.is_empty() {
            continue;
        }
        if row[0] == "errors:" {
            if row != ["errors:", "No", "known", "data", "errors"] {
                bail!("ZFS pool reports data errors");
            }
            ended = true;
            break;
        }
        let depth = line
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .fold(0, |col, c| {
                if c == '\t' {
                    (col / 8 + 1) * 8
                } else {
                    col + 1
                }
            });
        let Some(root_depth) = root else {
            if row != [pool, "ONLINE", "0", "0", "0"] {
                bail!("ZFS pool is not healthy");
            }
            root = Some(depth);
            continue;
        };
        if let Some((group_depth, minimum, count)) = group {
            if depth <= group_depth {
                if count < minimum {
                    bail!("incomplete ZFS vdev group");
                }
                group = None;
            }
        }
        if depth == root_depth
            && row.len() == 1
            && matches!(row[0], "logs" | "special" | "dedup" | "cache" | "spares")
        {
            if class_leaves == 0 || !classes.insert(row[0]) {
                bail!("empty or repeated ZFS allocation class");
            }
            class = row[0];
            class_leaves = 0;
        } else {
            let healthy = row.len() == 5 && row[1..] == ["ONLINE", "0", "0", "0"];
            let spare = class == "spares" && row.len() == 2 && row[1] == "AVAIL";
            if row[0].starts_with("/dev/") && (healthy || spare) {
                let expected = group.map_or(root_depth + 2, |(d, _, _)| d + 2);
                if depth != expected || !devices.insert(PathBuf::from(row[0])) {
                    bail!("invalid or duplicate ZFS member path");
                }
                if let Some((_, _, count)) = &mut group {
                    *count += 1;
                }
                class_leaves += 1;
                if class == "data" {
                    data_leaves += 1;
                }
            } else if healthy && group.is_none() && depth == root_depth + 2 {
                let minimum = [
                    ("mirror-", 2),
                    ("raidz1-", 2),
                    ("raidz2-", 3),
                    ("raidz3-", 4),
                ]
                .iter()
                .find_map(|(prefix, count)| {
                    row[0]
                        .strip_prefix(prefix)
                        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                        .map(|_| *count)
                })
                .context("unrecognized ZFS vdev group")?;
                group = Some((depth, minimum, 0));
            } else {
                bail!("unrecognized or unhealthy ZFS member");
            }
        }
        normalized.push_str(&format!("{depth}:{}\n", row.join(" ")));
    }
    if root.is_none()
        || !ended
        || data_leaves == 0
        || class_leaves == 0
        || group.is_some_and(|(_, minimum, count)| count < minimum)
        || lines.any(|line| !line.trim().is_empty())
    {
        bail!("incomplete ZFS topology");
    }
    Ok((devices, normalized))
}

// Anonymous st_dev values can change when a pool is imported or datasets
// mount in a different order. A pool + dataset GUID identifies the filesystem
// independently of that allocation, while inode and birth time bind the file.
pub(in crate::image) fn persistent_identity(file: &File) -> Result<Option<String>> {
    let Some(dataset) = dataset(file)? else {
        return Ok(None);
    };
    let pool = dataset.split('/').next().context("missing ZFS pool name")?;
    let ds = query("zfs", &["get", "-H", "-p", "-o", "value", "guid", &dataset])?;
    let pool_guid = query("zpool", &["get", "-H", "-p", "-o", "value", "guid", pool])?;
    let ds = ds.trim();
    let pool_guid = pool_guid.trim();
    if [ds, pool_guid]
        .iter()
        .any(|id| !id.parse::<u64>().is_ok_and(|v| v != 0))
    {
        bail!("missing ZFS pool or dataset GUID");
    }
    Ok(Some(format!("zfs:{pool_guid}:{ds}")))
}

pub(super) fn topology(dataset: &str, source: &Path) -> Result<String> {
    let pool = dataset.split('/').next().context("missing ZFS pool name")?;
    let properties = query(
        "zfs",
        &[
            "get",
            "-H",
            "-p",
            "-o",
            "property,value",
            "guid,sync,readonly",
            dataset,
        ],
    )?;
    let mut guid = None;
    let mut sync = false;
    let mut writable = false;
    for line in properties.lines() {
        match line.split('\t').collect::<Vec<_>>().as_slice() {
            ["guid", value] if guid.is_none() && value.parse::<u64>().is_ok_and(|v| v != 0) => {
                guid = Some(*value)
            }
            ["sync", "standard" | "always"] if !sync => sync = true,
            ["readonly", "off"] if !writable => writable = true,
            _ => bail!("ZFS dataset must be writable and honor synchronous writes"),
        }
    }
    if !sync || !writable {
        bail!("ZFS dataset must be writable and honor synchronous writes");
    }
    let guid = guid.context("missing ZFS dataset GUID")?;
    let pool_guid = query("zpool", &["get", "-H", "-p", "-o", "value", "guid", pool])?;
    let pool_guid = pool_guid.trim();
    if !pool_guid.parse::<u64>().is_ok_and(|v| v != 0) {
        bail!("missing ZFS pool GUID");
    }
    let status = query("zpool", &["status", "-P", "-L", pool])?;
    let mut identity = format!("zfs:{pool_guid}:{guid}\n");
    let (members, config) = members(&status, pool)?;
    identity.push_str(&config);
    let mut seen = BTreeSet::new();
    for member in members {
        let meta = fs::metadata(&member)?;
        if !meta.file_type().is_block_device() {
            bail!("ZFS member is not a local block device");
        }
        if !seen.insert(meta.rdev()) {
            bail!("duplicate resolved ZFS member");
        }
        let backing = sys_path(meta.rdev())?;
        let disk = direct_disk(&backing)?;
        independent(disk, source)?;
        // Include the live kernel generation, not merely a reusable name.
        let seq: u64 = field(disk, "diskseq")?.parse()?;
        if seq == 0 {
            bail!("unavailable ZFS member generation");
        }
        identity.push_str(&format!("{backing:?}:{seq}\n"));
    }
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    const HEALTHY: &str = "  pool: lab\n state: ONLINE\nconfig:\n\n        NAME STATE READ WRITE CKSUM\n        lab ONLINE 0 0 0\n          raidz2-0 ONLINE 0 0 0\n            /dev/sdb1 ONLINE 0 0 0\n            /dev/sdc1 ONLINE 0 0 0\n            /dev/sdd1 ONLINE 0 0 0\n            /dev/sde1 ONLINE 0 0 0\n        logs\n          /dev/sdf1 ONLINE 0 0 0\n        special\n          mirror-1 ONLINE 0 0 0\n            /dev/sdg1 ONLINE 0 0 0\n            /dev/sdh1 ONLINE 0 0 0\n        cache\n          /dev/sdi1 ONLINE 0 0 0\n        spares\n          /dev/sdj1 AVAIL\n\nerrors: No known data errors\n";
    #[test]
    fn checks_every_class_and_refuses_unproven_members() {
        assert_eq!(members(HEALTHY, "lab").unwrap().0.len(), 9);
        for invalid in [
            HEALTHY.replace("/dev/sdb1", "/tmp/file"),
            HEALTHY.replace("/dev/sdb1 ONLINE", "/dev/sdb1 OFFLINE"),
            HEALTHY.replace("/dev/sdb1 ONLINE 0 0 0", "123456 UNAVAIL 0 0 0"),
            HEALTHY.replace("/dev/sdc1", "/dev/sdb1"),
            HEALTHY.replace("lab ONLINE", "lab DEGRADED"),
            HEALTHY.replace("raidz2-0", "replacing-0"),
            HEALTHY.replace("No known data errors", "Permanent errors"),
            HEALTHY.replace("errors: No known data errors", ""),
            HEALTHY.replace("special", "unknown-class"),
            HEALTHY
                .replace("            /dev/sdb1 ONLINE 0 0 0\n", "")
                .replace("            /dev/sdc1 ONLINE 0 0 0\n", ""),
            format!("{HEALTHY}unexpected row"),
            HEALTHY.replace("            /dev/sdb1", "          /dev/sdb1"),
        ] {
            assert!(members(&invalid, "lab").is_err(), "{invalid}");
        }
    }
}
