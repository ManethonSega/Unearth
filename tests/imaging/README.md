# Imaging qualification

These checks run on demand with generated data. Use a disposable Linux
workspace with sparse files, stable file birth times, Python 3.11 or newer,
and room for at least 2 GB of test data plus the build. Run from the repo root.

## Scale and checkpoint recovery

```sh
cargo test --locked --lib image::
cargo test --locked --test cli_test guarded_device
cargo build --locked --release --bin unearth
python3 tests/imaging/scale.py target/release/unearth
UNEARTH_LARGE_JOURNAL=1 cargo test --locked --release --lib journal_scale_and_compaction -- --nocapture
```

The Python test copies a full 1,000,000,000-byte generated file and resumes
from the completed map. It then copies and reopens the last 8 MiB of sparse
128 GB, 1 TB, 4 TB and 8 TB files, checking range size and SHA-256 on both
sides. All ten invocations passed on 22 December 2026.

The large Rust test uses synthetic digests in real temporary journal files.
It checks the committed position, count and every digest at each size below.
Each 64 MiB span adds a 4 KiB record and a 4 KiB alternating header update.
Compaction replaces a full journal before appending the next record.

| Logical bytes represented | Complete spans | Cumulative map bytes written | Compactions |
| ---: | ---: | ---: | ---: |
| 939,524,096 | 14 | 126,976 | 0 |
| 127,976,603,648 | 1,907 | 15,634,432 | 0 |
| 999,989,182,464 | 14,901 | 123,838,464 | 3 |
| 3,999,956,729,856 | 59,604 | 518,565,888 | 14 |
| 7,999,980,568,576 | 119,209 | 1,101,651,968 | 29 |

For comparison the previous full snapshot format would write roughly
124 GB of digest lines alone at 59,604 spans (70 bytes times the sum of
1 through 59,604). Counts describe application map writes. They exclude
filesystem amplification, source I/O, rereading the committed prefix on
resume and multi-terabyte output hashing. Bad-region changes, partial spans,
retry redo and completion still use snapshots. No terabyte throughput or
physical endurance claim follows from these checks.

## Abrupt loss of a Linux guest

Use QEMU x86-64, GNU cpio, e2fsprogs, static BusyBox and a trusted local
dynamically linked build. The tested guest used Debian cloud amd64
6.12.117+deb13 with built-in ext4 and virtio PCI. Point MODULES at the one
matching kernel tree containing the xz-compressed SCSI and virtio modules.
The harness calls ldd on the supplied binary. No host mounts or physical
devices are needed.

```sh
python3 tests/imaging/virtual_power.py --binary target/release/unearth \
  --kernel "$KERNEL" --modules "$MODULES" --busybox "$BUSYBOX"
```

The harness creates a 96 MiB SCSI source and a separate 256 MiB ext4
destination. It kills QEMU when the first periodic commit is visible, then
reboots from the same destination. All six steps passed on 22 December 2026.

1. Abrupt guest loss without cancellation or a clean shutdown.
2. Reject a different WWID despite identical bytes.
3. Reject changed sampled content under the original identity.
4. Reject a writable disk.
5. Reject a duplicate WWID.
6. Resume the original disk moved from /dev/sda to /dev/sdb. Verify that only
   the final 32 MiB were processed, compare all bytes, check 0600 permissions
   on both files and verify the completed map position.

Each refusal checks its reason and unchanged image and map hashes. All six
steps check the source hash. The extra virtual disk must also expose a readable
WWID. A disk advertising an unreadable WWID can prevent the uniqueness check.

The host and its caches survive this test. Real power loss, USB bridges,
failing media, non-cooperating writers and full-size physical disks need
separate testing. Sampling cannot establish that all source bytes are unchanged.

## Native Windows

The [Windows workflow](../../.github/workflows/windows.yml) runs on native
Windows Server 2022 x64 MSVC. It checks the fixed NTFS temporary volume before
running the full stable suite, Clippy and the imaging subset on Rust 1.89.
Run the same checks from a Windows checkout with both toolchains installed.

```powershell
cargo test --locked --workspace --no-fail-fast
cargo clippy --locked --all-targets -- -D warnings
cargo +1.89.0-x86_64-pc-windows-msvc test --locked --lib image::
```

The tests cover subprocess exit before and after the first periodic commit,
sparse tail cleanup, interrupted retries, torn journal headers, legacy v2,
Unicode paths, duplicate map claims, hard links, alternate streams, writer
conflicts and timestamp-preserving source edits or replacements. These are
temporary file tests. They do not exercise physical drives or a power cut.

The [storage job](windows-storage.ps1) runs only on GitHub-hosted Windows
runners. It creates private VHDX fixtures, checks the disk type, size and
blank partition table before formatting, and exercises FAT32, exFAT, ReFS
and loopback SMB with copy, resume and committed-byte tamper tests. Each
volume also runs abrupt exits before and after the periodic checkpoint,
plus v2 resume and stale-output refusal. The
guarded disk check rejects a writable VHDX, remounts it read-only and
compares an 8 MiB disk range against an independent SHA-256 before and
after resume. The native scan test recreates the old Windows key, rejects
a different same-stamp input, cancellation and a changed export, then migrates a valid
partial checkpoint without replacing the original export.
A separate V1 test recreates the original chunk-start cursor after a
file-count stop. It checks refusal of traversal names, altered digests,
a truncated record and a mismatched range before a successful migration.
