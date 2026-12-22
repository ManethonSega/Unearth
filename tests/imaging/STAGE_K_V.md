# Stage K-V: additional virtual qualification

These are one-shot tests on generated images only. No physical source,
production pool, host block device, Xel USB Importer integration or scheduled
execution is involved. Stage K-P is outside this scope. The previous
[F-J qualification](README.md#stages-f-to-j-virtual-hardware-laboratory)
remains applicable; the new tests do not alter the Rust imaging engine.

## Scope closure, 22 December 2026

The maintainer approved closing the completed virtual qualification scope and
merging the laboratory improvements without the two cloud-dependent tests.
K.1 is qualified at the bounded full-span and high-offset virtual coverage
described here and in Stages F/G, not for a complete 4 TB traversal. K.2,
K.3 and K.4 passed. K.5 is qualified only for fixture generation, isolation
and preflight, not operation of an installed appliance. Both deferred tests
remain available as opt-in procedures for future qualification; neither is
reported as a pass. No timer, paid cloud resource or Stage K-P work was started.

## K.1: complete logical acquisition

```sh
python3 tests/imaging/stage_k_scale.py --binary target/release/unearth
python3 tests/imaging/stage_k_scale.py --binary target/release/unearth --dense
# Only on an explicitly provisioned, long-running lab host:
python3 tests/imaging/stage_k_scale.py --binary target/release/unearth --full-4tb
```

The default traverses all 2 GiB rather than sampling high offsets.
Nonzero pages span every 64 MiB checkpoint and the final page. The source,
entire copied image, and entire resumed image are SHA-256 hashed independently,
including all zero bytes. Checkpoint coverage, file length, source metadata,
actual output allocation, elapsed time and peak child RSS are checked.
`--full-4tb` uses the same procedure with 4,000,000,000,000 bytes. It is
opt-in because the complete acquisition, resume and independent hashing can
take many hours. This is a sparse logical traversal, not dense retained
4 TB imaging or hardware speed qualification.

### Persistent cloud execution of K.1 and K.5

The initial local 4 TB attempt on 22 December 2026 created a sparse source of
4,000,000,000,000 bytes, but the execution session terminated before the first
independent digest completed. This is not a pass, and the same temporary
session must not be relied on for multi-hour execution.

One isolated Linux cloud VM can run both remaining gates. For example, an
AWS EC2 `m7i.xlarge` (4 vCPU, 16 GiB RAM) with nested virtualization enabled
and a 64 GiB or larger gp3 root disk is a suitable candidate; alternatively
use a Google Compute Engine Intel N2 VM with nested virtualization enabled.
See the provider's [EC2 nested virtualization guide](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/amazon-ec2-nested-virtualization.html)
and [Compute Engine nested virtualization guide](https://docs.cloud.google.com/compute/docs/instances/nested-virtualization/enabling).
Confirm available RAM, actual free disk space, KVM access, region availability,
cost authorization and VM persistence before launch. The eleven 4 TB virtual
members and 4 TB source are sparse files, not separately purchased cloud volumes.
Do not use a spot/preemptible instance for the full-acquisition gate.

On the authorized dedicated host, check out the exact candidate revision,
build `cargo build --release --locked`, and record `git rev-parse HEAD`,
`git rev-parse HEAD^{tree}`, `sha256sum target/release/unearth`, `uname -a`,
CPU, RAM, filesystem and disk space. Run the existing 4 TB procedure as a
single persistent, unprivileged transient service (not a timer, cron job,
or repeating workflow). For example, from the checkout as the lab user:

```sh
LAB=$(mktemp -d "$HOME/ue-kv-XXXXXXXX")
REPO=$(pwd -P)
sudo systemd-run --unit=ue-k1-full --uid="$(id -u)" --gid="$(id -g)" \
  --property=Type=exec --property=RemainAfterExit=yes \
  --property="WorkingDirectory=$REPO" \
  --property="StandardOutput=append:$LAB/k1.log" \
  --property=StandardError=inherit \
  /usr/bin/python3 -u "$REPO/tests/imaging/stage_k_scale.py" \
    --binary "$REPO/target/release/unearth" --work-dir "$LAB" --full-4tb
```

The procedure logs distinct acquisition, hashing and resume phases, independently
verifies the entire source and both image digests, and requires a complete V3
checkpoint with all expected span hashes, no bad/pending regions, and a valid
checksum. Do not mark K.1 passed unless the final exit status is zero and the
complete log records both 4 TB results and the unchanged source. Collect the
log and `systemctl show ue-k1-full -p Result -p ExecMainStatus -p ActiveState`
after completion. No source hash, map validation or resume verification is
omitted to meet a cloud runtime limit.

Focused local verification of this stronger evidence gate passed three unit
tests (including incomplete or invalid maps), plus the full 2 GiB sparse
acquisition and resume with the unchanged reference SHA-256, full 32-span V3
coverage and valid map checksum. This does not substitute for the 4 TB run.

For K.5, use the same host's actual KVM access and the procedure below, with
the verified original ISO. Only loopback guest console and service endpoints
are needed: use an authorized private SSH or AWS Systems Manager port-forwarded
session; do not expose VNC, SMB, web administration or SSH guest ports to the
public Internet. Use two separate fresh fixture directories, and collect the
full appliance logs before destroying only the isolated test resources. No
permanent server, public runner registration or scheduled continuation is needed.

## K.2: advanced USB failure controls

Use the same general Debian kernel and tools as Stage G.

```sh
python3 tests/imaging/stage_k_usb.py --binary target/release/unearth \
  --kernel "$KERNEL" --modules "$MODULES" --busybox "$BUSYBOX"
```

QEMU blkdebug injects persistent EIO at one 4Kn LBA in the UAS source.
The image must report exactly the affected 4 KiB and return an incomplete
result; the independent expected hash includes the zero-filled bad page.
A second boot without the error must restore the missing page with a single
retry and remove the bad-region record. Subsequent boots change the capacity
and logical sector size separately while retaining WWID; each must refuse
resume before changing existing image/map hashes. A bounded 8 MiB read is
also checked at a virtual 4 MiB/s throttle. These are error/latency models,
not USB bridge firmware or arbitrary command-timeout qualification.

## K.3: storage crash controls

Run the Stage H procedure with `--advanced`. Its initial and periodic
durable-prefix replays remain the loss-of-unflushed-writes model. A separate
periodic replay then zeros both checkpoint headers, changes a byte in the
committed image, and dirties the uncommitted tail. Each of the first two
controls must fail without changing the corrupted files further; after
restoring their independent originals, the third must resume byte-exactly.
This tests corruption and lost uncommitted state, not hardware that falsely
acknowledges flushes.

## K.4: healthy RAIDZ2 after replacement

Use the TrueNAS packages and environment from Stage I/J, adding
`--advanced` to the `virtual_zfs.py` command. The focused run creates the
11-member pool and a new twelfth sparse replacement disk, offlines a member,
requires refusal while degraded, replaces it, waits for resilvering and
checks the entire known source/image digest. It adds a device corruption
injection via OpenZFS `zinject`, scrubs, checks the image, and requires guarded
resume refusal when the destination topology reports errors. After removing
the injection, require a clean scrub with zero repairs and no data errors
before clearing historical counters; healthy resume and image verification
must succeed. This is virtual capacity and injected corruption, not actual
multi-TB resilver performance or on-media latent hardware errors.

## K.5: full installed appliance procedure

The separate helper creates only fresh regular file fixtures, checks the
source SHA-256 and emits argument arrays for QEMU, not shell code. The pinned
official ISO digest is from the [25.10.2 checksum manifest](https://download.truenas.com/TrueNAS-SCALE-Goldeye/25.10.2/TrueNAS-SCALE-25.10.2.iso.sha256?download=1).

On a dedicated Linux VM host with KVM, a minimum of 10 GiB available memory
(8 GiB guest and host headroom) and 28 GiB free working storage, obtain the
official ISO independently and verify the host and ISO before proceeding.
The resource floors are conservative lab policy, not requirements for all
possible TrueNAS installs.

```sh
python3 tests/imaging/stage_k_appliance.py check-host /path/to/empty/lab-parent --iso "$ISO"
python3 tests/imaging/stage_k_appliance.py prepare /path/to/empty/lab-parent/new-lab
python3 tests/imaging/stage_k_appliance.py commands /path/to/empty/lab-parent/new-lab --iso "$ISO" > command-plan.json
```

1. On the dedicated host, review the plan and execute the `install` argument
   array with a subprocess (no shell expansion). The ISO and a new 32 GiB
   sparse boot disk are the only attached disks. Complete the TrueNAS installer
   using the loopback VNC console; shut down without creating a pool.
2. Execute the `appliance` array only after the installation has stopped.
   The 11 new 4 TB sparse members have distinct virtual WWIDs. The separate
   96 MiB source is exported read-only by QEMU. The guest cannot contact
   external networks; the web UI, SSH and SMB are forwarded only to loopback.
   Use test credentials and a private host; do not forward these ports externally.
3. In the actual installed appliance, record the version via middleware
   (`midclt call system.info`), kernel, ZFS version and source identity.
   Use the UI to create a single RAIDZ2 vdev solely from the eleven
   fixture members; explicitly exclude the boot disk and read-only source.
   Create a test dataset with synchronous writes enabled, grant only the
   test operator access, and enable a private SMB share. Record the middleware
   pool/dataset and permission state.
4. Transfer the pinned release build through the isolated test connection
   to the separate dataset using an authorized test administrator. Identify
   the source by its NAA, confirm 96 MiB and kernel read-only state, and
   acquire with `--guarded-device --map`. Compare the complete image hash
   with the host's fixture manifest. Repeat after interruption and reboot;
   verify the map and source identity, a private destination and a successful
   resume. Quota exhaustion and a deliberately altered committed image must
   fail without overwriting existing committed results.
5. From a separate test SMB client (custom port 1445), verify the file hash
   and permissions, including refusal of unauthorized modification. Reboot,
   verify pool health and permissions through the middleware and rerun the
   image verification. Compare the host source hash with the original manifest:
   `python3 tests/imaging/stage_k_appliance.py verify-source /path/to/empty/lab-parent/new-lab`.
   Record every gate and the logs before claiming complete appliance qualification.

The temporary generated media and VM have no relationship to any existing
pool. Never run these destructive fixture operations on a physical or
production appliance. The command-plan unit tests check capacities, distinct
WWIDs, source mutation refusal, no physical-drive passthrough, rejection of
symlinked members and bad ISO hashes. They do not prove installation or middleware
operation.

## Verification record, 22 December 2026

Runtime code is the PR #14 code on main (base `1343ae4c930dbfc8da6052d7222556e6494a708c`).
The tests used the existing optimized Linux executable SHA-256
`075aa8565aa55d2991b260e173984dafdc84ca2d1ae5b7a46a280edb3b41ee07`.
The harnesses are additional opt-in fixtures, not a change to the default recovery policy. The focused review corrected the injector syntax and required a clean scrub before clearing counters; no Rust engine defect was identified in these scenarios.

| Gate | Actual result |
| --- | --- |
| K.1, bounded full-span test | 2,147,483,648 bytes copied and reverified; SHA-256 `9a06e901056f23e5b718d0f70fca68ffa608f33c854e4b88ec648cdeedeccc8b`. Initial copy 11.90 s (172.14 MiB/s logical), complete resume verification 8.52 s, peak child RSS 12,672 KiB, 2,166,784 allocated output bytes, final map 2,488 bytes. Source unchanged. |
| K.1, dense 2 GiB | All 2,147,483,648 bytes allocated and copied; SHA-256 `00c161d4abb76c0e7e610e809a1c161a6ded360549cb6f1c5e320119545d89d8`. Copy 12.94 s (158.24 MiB/s), complete resume verification 9.14 s, peak child RSS 13,412 KiB. Source unchanged. |
| K.1, 4 TB full logical run | **Deferred by maintainer; not passed.** The local attempt created the full sparse source but was terminated before initial SHA-256 completed. At the measured rate initial traversal alone would take approximately 6.2 hours, excluding hashing, retries and resume. Prior high-offset F/G tests are not a full traversal. An uninterrupted, suitably provisioned host is required. |
| K.2 | Five passed: exact 4 KiB EIO report with nonzero exit; four KiB recovered on retry with no remaining bad regions; capacity change and sector geometry change refused with unchanged saved hashes; 8 MiB throttled copy matched. Source unchanged in all boots. |
| K.3 | Five passed: initial and periodic durable-prefix replays (96 MiB and 32 MiB copied), both headers invalid refusal, committed-byte corruption refusal, stale tail byte-exact recopy. Refusals did not modify the affected files; source unchanged. |
| K.4 | Actual TrueNAS 25.10.2 kernel and OpenZFS 2.3.4, 11 sparse 4 TB members and one independent replacement. 344 KiB resilvered with zero errors; the corruption injection produced 12 checksum errors on the replacement and the scrub repaired 56 KiB with no known data errors. The complete 96 MiB image remained exact; guarded resume was refused while counters remained nonzero. After removing the injector, the clean scrub reported 0 B repaired and zero errors, counters were cleared and resume passed byte verification. Source unchanged. |
| K.5, fixture/preflight | Three focused tests passed: generated disk capacity and identity with independent source hash, isolated command plan and symlink refusal, invalid ISO refused. Host preflight reported 4,537,962,496 available RAM bytes, 10,698,211,328 free disk bytes, no KVM, no supplied ISO. |
| K.5, installed appliance | **Deferred by maintainer; not executed.** The helper and documented procedure are ready for a properly provisioned host, not evidence that middleware/SMB/installation passed. The earlier exact TrueNAS kernel/OpenZFS testing remains valid. |

No physical hardware was accessed and no scheduled automation was created.
