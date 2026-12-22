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

## Stages F to J virtual hardware laboratory

These are one-shot, opt-in tests. They do not use host block devices, modify
host storage configuration, or schedule future runs. Every virtual drive is a
new temporary regular file. Run the tests on an isolated machine with QEMU
x86-64, GNU cpio, static BusyBox, enough temporary storage, and a trusted
local release build. Do not copy the guest shell fragments onto a real server.

### F: multi-terabyte offsets and sector geometry

The scale script above additionally tests three 192 MiB ranges on a sparse
4,000,000,000,000-byte source: the beginning, across 2 TiB and the end. Each
case interrupts after a periodic checkpoint, dirties an uncommitted hole,
resumes byte-exactly, then tampers with committed data and checks refusal
without changing either image or map. Source ranges and file metadata are
checked independently. The USB exercise below also checks capacity and
logical sector size on a real guest block-device interface, rather than a
regular file. The 4 TB capacity is virtual; only the named ranges are read.

### G: USB storage transport

Use a **general** Debian 6.12.117+deb13 amd64 kernel (not the cloud kernel),
with the matching xHCI, USB storage, UAS, SCSI and ext4 modules.

```sh
python3 tests/imaging/virtual_usb.py --binary target/release/unearth \
  --kernel "$KERNEL" --modules "$MODULES" --busybox "$BUSYBOX"
```

The test uses the guest kernel's USB BOT and UAS drivers with a QEMU xHCI
controller. BOT suppresses the necessary VPD data in this fixture; guarded
resume is refused, while a fresh read-only copy is byte-exact. UAS exposes
strong identity. It exercises native 4Kn alignment, actual QMP device
removal while imaging, unchanged map on disconnect, wrong WWID refusal,
reconnection on another port and SHA-256 on the last 8 MiB of a sparse
4 TB virtual block device. The native source remains read-only. This is not
evidence for the firmware or write-blocking behavior of an actual USB bridge.

### H: kernel durable-write replay

Use the same general Linux kernel with dm-mod and dm-log-writes. Supply a
trusted dmsetup binary with its libraries and build the replay tool from the
[log-writes project](https://github.com/josefbacik/log-writes/tree/7b70d8a6863c5de30933d42a7672d35d01d2dc6c)
at that commit.

```sh
python3 tests/imaging/power_replay.py --binary target/release/unearth \
  --kernel "$KERNEL" --modules "$MODULES" --busybox "$BUSYBOX" \
  --dmsetup "$DMSETUP" --replay-log "$REPLAY_LOG"
```

The [kernel's dm-log-writes target](https://docs.kernel.org/admin-guide/device-mapper/log-writes.html)
records completed writes in durable flush/FUA order. The guest marks the
initial and first periodic checkpoint, kills the imaging process, then
finishes recording. Each mark is replayed onto an independent pristine ext4
destination, excluding later writes and the clean unmount. Mounting the replay
at the same virtual device number preserves the original filesystem identity.
An initial mark with no durable map must start a new acquisition rather than
overwrite an unpublished output. The periodic replay must copy only the final
32 MiB of the 96 MiB source. Both compare all bytes and check the host's source
SHA-256. This models loss of unflushed writes, not a physical device lying about
flush completion or a real power cut.

### I and J: RAIDZ2 on the TrueNAS SCALE 25.10.2 storage stack

The pinned packages are from the
[official TrueNAS 25.10.2 release](https://download.truenas.com/TrueNAS-SCALE-Goldeye/25.10.2/packages/).
The fetch script checks all seven package SHA-256 values from the release's
Packages.gz before extracting them into a new directory. No packages are
installed and no maintainer scripts are run. The private QEMU guest boots
the production TrueNAS kernel, 6.12.33-production+truenas, and uses the
distributed OpenZFS 2.3.4 kernel module and tools.

```sh
python3 tests/imaging/fetch_truenas_stack.py "$STACK"
LD_LIBRARY_PATH="$STACK/root/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
python3 tests/imaging/virtual_zfs.py --binary target/release/unearth \
  --kernel "$STACK/root/boot/vmlinuz-6.12.33-production+truenas" \
  --modules "$STACK/root/lib/modules/6.12.33-production+truenas" \
  --zfs-root "$STACK/root" --busybox "$BUSYBOX"
```

Use absolute paths for STACK and BUSYBOX, with Bash or another compatible shell.
The default topology is eleven sparse virtual members of decimal 4 TB each;
use `--member-bytes 536870912` for the smaller debug topology. The 96 MiB
source is separate and read-only. The target pool checks are healthy creation,
unsafe sync and read-only refusal, abrupt guest interruption, durable resume
across a changed mount device number, quota exhaustion, rejection of a pool
member as source, degraded one- and two-member operation (existing image
remains readable but new guarded writes are refused), scrub, and refusal to
import with three members missing. A healthy local pool is required for new
or resumed guarded writes; no pool manipulation is performed by Unearth.

This qualifies the actual TrueNAS storage kernel and OpenZFS components with
generated virtual disks. It is not a full installation of the TrueNAS
appliance: the middleware, management UI, SMB on that appliance, physical HBA,
USB bridge, drive firmware and actual power-loss behavior are not exercised.
A full appliance VM needs at least the vendor's recommended 8 GiB of guest
RAM and a separate boot disk. For that follow-up, install the pinned TrueNAS
ISO into a disposable VM, create its pool exclusively from newly generated
virtual disks, disable network exposure except an isolated test client, and
repeat the acquisition, resume, import, quota and data verification checks
using the same fixture hashes. Never run pool creation, offline or failure
injection commands on a production appliance.

## Stage K-V additional virtual qualification

See [Stage K-V procedures and verified results](STAGE_K_V.md). These are
one-shot supplemental lab checks. The completed virtual scope is approved;
the full 4 TB traversal and installed TrueNAS appliance tests are explicitly
deferred by the maintainer, not counted as passed. Stage K-P was not started.
