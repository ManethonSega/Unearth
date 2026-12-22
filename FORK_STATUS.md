# Unearth fork status

**22 December 2026 · [PR #14](https://github.com/ManethonSega/Unearth/pull/14) is on `main`.** Linux guarded imaging supports independently identified, healthy local OpenZFS destinations and native sector alignment. Virtual 4 TB media, USB BOT/UAS, durable-write replay and RAIDZ2 were qualified using the actual TrueNAS SCALE 25.10.2 storage stack. All earlier fork improvements remain preserved.

[Results on main](#verification-on-main) · [Changes since 0.4.1](#changes-since-upstream-041) · [Imaging guide](README.md#image-a-failing-drive-first-recommended) · [ext4 recovery guide](README.md#review-unverified-ext4-metadata-candidates) · [Remaining limits](#remaining-limits)

## Stage K-V qualification closure (PR #16)

The [supplemental qualification record](tests/imaging/STAGE_K_V.md) records
the bounded 2 GiB dense/sparse benchmark, advanced USB and durable replay
controls, simulated RAIDZ2 replacement and corruption repair, plus the full
appliance VM fixture/preflight. Runtime Rust code is unchanged from the
PR #14 merge; there is no new data-recovery claim. The maintainer approved
closure of the completed virtual work on 22 December 2026 and deferred the
cloud-dependent full logical 4 TB traversal and installed TrueNAS appliance
tests. Neither deferred test is qualified or a gate for merging these lab
harnesses. Stage K-P was not started.

| Activity | Disposition |
| --- | --- |
| K.1 | Complete sparse and dense 2 GiB copy and resume passed; V3 coverage and checksum validated on the 32-span sparse control. Full 4 TB traversal deferred after the local attempt was interrupted. |
| K.2 | All five advanced USB controls passed. |
| K.3 | All five crash and durable-write replay controls passed. |
| K.4 | RAIDZ2 replacement, resilver, checksum corruption, scrub and healthy resume passed. |
| K.5 | All three appliance fixture and preflight tests passed; the installed appliance test is deferred. |

The original PR head `6d09d265eceb661f4719c97c5c6001c10597333f` passed
[Linux CI](https://github.com/ManethonSega/Unearth/actions/runs/51048287927),
[Windows qualification](https://github.com/ManethonSega/Unearth/actions/runs/51048287878)
and [ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/51048287957).
The later changes are confined to the K.1 test harness, focused tests and
documentation, not the runtime. Three K.1 evidence tests and the complete
2 GiB sparse control passed after the harness was strengthened. The original
metadata-only `Botein.txt` positive gate remains unmet as documented below.

## Verification on main

### PR #16 verification

Merge [`6d2efb2`](https://github.com/ManethonSega/Unearth/commit/6d2efb2203955f4cc893253993928c07be16c091)
preserves the approved head `750a1b94a1a35fd142c8195d0be47ea406346337` in its
ancestry and exactly matches its tree `ddda14982075bc2464af0cd9eda1cad1349f4204`.
Runtime Rust, Cargo files and workflows are unchanged from the prior main
revision. The six focused Python evidence and fixture tests passed before
merge. On 22 December 2026 all four post-merge workflows completed successfully.

| Check on the exact merge commit | Evidence |
| --- | --- |
| [Linux CI](https://github.com/ManethonSega/Unearth/actions/runs/51064608030) | 575 instrumented Rust tests passed, zero failed or ignored. Formatting, Clippy and heap-example checks passed. Codecov coverage was generated but its non-gating upload was rejected with `Repository not found`. |
| [Native Windows](https://github.com/ManethonSega/Unearth/actions/runs/51064607807/job/157669355380) | 577 stable Rust tests plus 28 Rust 1.89 imaging tests passed, zero failed or ignored; Windows lint passed. Counts overlap across toolchains. |
| [Windows storage](https://github.com/ManethonSega/Unearth/actions/runs/51064607807/job/157669355909) | exFAT, FAT32, ReFS and loopback SMB passed V3 copy/resume, tamper refusal, crash recovery and V2 compatibility. Guarded virtual disk independent hash and writable-disk refusal passed. |
| [ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/51064607790) | 11 kernel-journal and 10 correlation cases passed. Sources remained unchanged. Default export refused intact and overwritten unverified free extents. Reference-backed `Botein.txt` matched the expected SHA-256 for 712 bytes and remained unverified. The original metadata-only positive gate is still unmet; overwrite protection passed. |
| [Release workflow](https://github.com/ManethonSega/Unearth/actions/runs/51064607852) | Successful workflow; publishing steps skipped because release-bot credentials are absent. No new binary release was produced. |

The cloud-dependent full 4 TB traversal and installed TrueNAS appliance
checks remain deferred by maintainer approval and are not qualified by CI.
Stage K-P was not started.

### PR #14 verification

The merge [`ef6e3c7`](https://github.com/ManethonSega/Unearth/commit/ef6e3c7df4df598973627f5b8215defbf3eb4251) retains the PR commit [`227901d`](https://github.com/ManethonSega/Unearth/commit/227901d1f4ad3fb4c0ecec6594785a6cae6abcca) in its ancestry and has the identical qualified tree `dfd9915d8705c56601024dcee072b604100822f7`. The virtual-hardware qualification below applies to this exact tree. It adds Linux native-sector alignment, USB transport qualification, kernel durable-write replay, and guarded local OpenZFS destination support. [Test procedures and limits](tests/imaging/README.md#stages-f-to-j-virtual-hardware-laboratory).

| Stage | Local qualification |
| --- | --- |
| F, capacity and sector geometry | The full 1 GB file and end ranges at 128 GB, 1 TB, 4 TB and 8 TB passed initial copy and resume. Three additional 192 MiB 4 TB source ranges (beginning, crossing 2 TiB and end) passed abrupt exit, tail cleanup, byte comparison and committed-data tamper refusal. Native-sector range tests passed. |
| G, USB transport | Six QEMU checks passed: BOT with hidden identity (guard refused, fresh copy exact), 4Kn alignment refusal, UAS disconnect, wrong disk refusal, replug on a new port, and SHA-256 copy/resume of the final 8 MiB of a 4 TB 4Kn virtual disk. |
| H, storage power-loss model | Kernel dm-log-writes replay of the initial and first periodic durable marks passed. The first copied 96 MiB, the second only the final 32 MiB; both outputs matched the complete original and the source was unchanged. |
| I, RAIDZ2/ZFS | A private 11-member RAIDZ2 pool using virtual drives passed guarded acquisition and the safety controls described below. An initial run used 512 MiB members, followed by a qualification using 4 TB sparse virtual members. |
| J, TrueNAS storage stack | The exact production kernel and OpenZFS components distributed for TrueNAS SCALE 25.10.2 were extracted from seven package files verified against the release's SHA-256 manifest. The same RAIDZ2 tests ran on this stack, not a generic Linux substitute. Full installed-appliance qualification is outstanding. |

On the 11 × 4 TB virtual run, a guest was killed after the first 64 MiB
checkpoint. After importing the pool and remounting the dataset, its Linux
mount device number changed from 23 to 24. The saved image resumed with
31.88 MiB sparse plus 128 KiB copied and matched the independent SHA-256
of the complete 96 MiB source. A 16 MiB dataset quota produced EDQUOT;
a pool member used as input was refused by the exclusive read-only open.
Unsafe sync and read-only dataset settings were rejected before image/map
creation. One and two offline vdev members did not change the existing
image or map and blocked further guarded acquisition. Bringing members
online and scrubbing reported 0 bytes repaired and 0 errors; the image
still matched. Removing three members made the pool UNAVAIL with
insufficient replicas and prevented import. No source bytes changed.

The pre-merge full local Rust suite passed **576 tests**, including the documentation
test, with zero failures or ignored tests. Formatting, stable Clippy,
Rust 1.89 all-target checks and the optimized build passed. An independent
data-protection review identified and closed pre-write destination checking,
topology completeness and alias identity issues. The review also checked
persistent ZFS output identity and native sector validation. The separate post-merge formatting check and all **27 focused Linux imaging tests** passed, with zero failures or ignored tests.

The following hosted checks ran on the exact merge commit. Counts overlap across suites and platforms.

| Post-merge check | Evidence |
| --- | --- |
| [Linux CI](https://github.com/ManethonSega/Unearth/actions/runs/51043369581) | 575 instrumented tests passed, zero failed or ignored; format, Clippy and heap example checks passed. |
| [Native Windows](https://github.com/ManethonSega/Unearth/actions/runs/51043369479/job/157596882108) | 577 stable Rust tests and 28 Rust 1.89 imaging tests passed, zero failed or ignored. Windows Clippy passed. |
| [Windows storage](https://github.com/ManethonSega/Unearth/actions/runs/51043369479/job/157596881172) | exFAT, FAT32, ReFS and loopback SMB passed V3 copy, resume, tamper refusal, crash recovery and V2 compatibility. Guarded virtual disk imaging matched an independent hash and refused a writable disk. |
| [ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/51043369496) | All 11 kernel-journal and 10 correlation cases passed. The wiped filename `journal.txt` and content matched in explicit inspection; intact and overwritten free extents were withheld by default. Reference-backed `Botein.txt` matched all 712 bytes and remained unverified. Ambiguous, allocated and erased controls produced no export. Source hashes stayed unchanged. The original metadata-only positive gate remains unmet; overwrite protection passed. |

The [release workflow](https://github.com/ManethonSega/Unearth/actions/runs/51043369458) succeeded with publishing steps skipped because bot credentials are absent; no new binary release was produced.

This does not qualify 4 TB sequential physical-media throughput or full
logical-pool capacity, real USB bridge firmware, or physical power loss.
Stage K-P, the physical hardware stage, was not started.

### PR #12 verification

The merge [`d9560f2`](https://github.com/ManethonSega/Unearth/commit/d9560f299ef8f97bded1b89c47fcf01941e92d6b) retained all three PR commits. Its tree matched the tested head [`85cf6df`](https://github.com/ManethonSega/Unearth/commit/85cf6df7e47ba5652db5d9d0e0b4aa2c8ecd5fdc) exactly. The results below come from that merge. Counts overlap across platforms and toolchains.

| Post-merge check | Evidence |
| --- | --- |
| [Linux CI](https://github.com/ManethonSega/Unearth/actions/runs/51031408436) | 572 instrumented tests passed with zero failures or ignored tests. Formatting, Clippy with warnings denied and the heap example check passed. The separate local run passed 573 tests including the documentation test. The optimized build succeeded. |
| [Native Windows](https://github.com/ManethonSega/Unearth/actions/runs/51031408592/job/157556108494) | Windows Server 2022 x64 MSVC passed 577 stable tests and Clippy. Rust 1.89 passed all 28 imaging tests. Each run had zero failures and zero ignored tests. |
| [Windows storage](https://github.com/ManethonSega/Unearth/actions/runs/51031408592/job/157556107795) | FAT32, exFAT, ReFS and loopback SMB each passed copy, resume, committed-byte tamper refusal, abrupt exits before and after the periodic checkpoint, unchanged V2 resume and stale V2 refusal. The same-timestamp tests changed copied bytes, bad-sector holes and the unwritten tail separately. |
| [Guarded Windows disk](https://github.com/ManethonSega/Unearth/actions/runs/51031408592/job/157556107795) | The writable VHDX was refused before image or map creation. After a read-only remount, an 8 MiB range matched an independently calculated SHA-256 on first copy and resume. |
| [Kernel-created ext4 journal](https://github.com/ManethonSega/Unearth/actions/runs/51031408293) | All 11 cases passed. Explicit inspection recovered the wiped filename `journal.txt` and 8,192 matching bytes. Both intact and overwritten free-block controls were report-only under default settings. |
| [Independent ext4 correlation](https://github.com/ManethonSega/Unearth/actions/runs/51031408293) | Ten generated cases passed, with five exact exports and five refusals. The separate NIST DFR-01 reference matched all 712 bytes of `Botein.txt`. Duplicate, allocated and erased controls produced no export. Source hashes stayed unchanged. |
| [Original metadata-only benchmark](#metadata-only-overwrite-handling) | Overwrite protection and reporting passed. The original positive recovery check still fails and the strict benchmark exits 2. A reference can confirm the candidate bytes, while the original extent and deletion history remain unknown. |

**Why the V2 checks changed.** The [first expanded storage run](https://github.com/ManethonSega/Unearth/actions/runs/51029084830/job/157548182178) reproduced stale-output acceptance on FAT32 and exFAT. The output changed within one timestamp interval. Windows keeps the V2 map format and stamp checks, compares readable committed bytes with the protected source and requires zeros in unreadable regions and the unwritten tail. A mismatch stops the job before the image or map is modified.

**Carving migration.** The native tests reconstruct a V1 file-count stop and a V2 key based on size and timestamps. They cover incorrect ranges, traversal names, altered digests, truncation, changed exports, a different same-stamp input and cancellation. The V1 reader reconstructs the next signature position from a read-only replay because the original writer could save the start of the chunk. After verification, the new checkpoint binds the canonical path, volume serial and file ID. The first resume can reread substantial data. Keep the original source unchanged.

**Command checks.** The four [imaging](README.md#image-a-failing-drive-first-recommended) and [carving](README.md#resume-a-carving-scan) commands for a fresh job and its resume ran on a generated 9 MiB image. Source and copy hashes matched, and both planted JPEGs were byte-exact with no duplicate exports. [Native fixture procedure](tests/imaging/README.md#native-windows)

## Changes since upstream 0.4.1

The baseline is [MarcelRoozekrans/Unearth 0.4.1](https://github.com/ManethonSega/Unearth/commit/8b307669b1292b6abdbbfadc22e7eed81b67e686). It already had file carving, sparse imaging, retries, filesystem-aware recovery, journaled inode lookup, partition discovery, triage and an MCP server. The fork retains those capabilities. [Compare the baseline with PR #14](https://github.com/ManethonSega/Unearth/compare/8b307669b1292b6abdbbfadc22e7eed81b67e686...ef6e3c7df4df598973627f5b8215defbf3eb4251).

| Milestone | Changes in the fork |
| --- | --- |
| [Initial ext4 work](https://github.com/ManethonSega/Unearth/commit/4cb5603862a196441a95fe9b7ce4bfa5140f79e1), [PR #1](https://github.com/ManethonSega/Unearth/pull/1) and [PR #2](https://github.com/ManethonSega/Unearth/pull/2) | Recorded the initial findings and added independent benchmark fixtures, unverified candidate reporting and recovery of wiped names from committed JBD2 v3 directory records. Fixed four-byte directory record alignment, optional UUID tag handling and checks for matching inode generations and allocation state. |
| [Source and output repairs](https://github.com/ManethonSega/Unearth/commit/3d231b3055cf9c1966da67339dbf91ff9aac27e8) | Added alias protection, image locking, strict map range and identity checks, checksummed scan state and saved-export validation. Carving and FAT, exFAT and NTFS extraction stage files to avoid publishing incomplete data or replacing existing names. Reports use the actual published paths. |
| [Installation](README.md#install-the-unearth-fork) and [PR #3](https://github.com/ManethonSega/Unearth/pull/3) | Pointed plugin metadata and installer at this fork. The installer builds `main` by default, accepts a pinned `UNEARTH_REF` and supports explicit fork release tags. Release automation skips publishing steps when bot credentials are absent. |
| [Supervised reads](#earlier-correlation-and-byte-broker-qualification) and [PR #4](https://github.com/ManethonSega/Unearth/pull/4) | Added a Linux socket reader restricted to a selected slice, a 64 KiB cache and a search of initialized free blocks. Replaced inferred names and lengths with a unique, independently referenced path, size and digest match. One 192 MiB sparse fixture used 84% fewer transferred bytes. |
| [PR #5](https://github.com/ManethonSega/Unearth/pull/5), [PR #6](https://github.com/ManethonSega/Unearth/pull/6) and [PR #7](https://github.com/ManethonSega/Unearth/pull/7) | Documented the reference format and changed uncertain metadata exports to report-only by default. Added explicit inspection controls, separate candidate counts and status reporting in the CLI and MCP. Fully unwritten extents still produce logical zeros. |
| [PR #8](https://github.com/ManethonSega/Unearth/pull/8) | Added V3 crash recovery with an initial durable checkpoint, per-span SHA-256, tail repair and bounded retry replay. Fixed escaped Unicode pairs in JSON and MCP and addressed Rust 1.89 lint findings. |
| [PR #9](https://github.com/ManethonSega/Unearth/pull/9) | Added incremental checkpoint records, alternating headers, compaction, private Unix images, guarded Linux SCSI resume, exclusive map ownership, summary protection and QEMU interruption and disk-swap tests. |
| [PR #10](https://github.com/ManethonSega/Unearth/pull/10) and [PR #11](https://github.com/ManethonSega/Unearth/pull/11) | Added native Windows NTFS V3, file identity and sharing checks, write-through map replacement, Windows scan identity and path handling, MSVC CI and a summary of verified improvements on the homepage. |
| [PR #12](https://github.com/ManethonSega/Unearth/pull/12) | Extended Windows storage support to removable and network volumes, checked 128-bit ReFS IDs, added guarded whole-disk imaging, migrated older scans including ZIP and OLE subtypes and closed the V2 timestamp collision. |
| [PR #14](https://github.com/ManethonSega/Unearth/pull/14) | Validates native sector alignment, identifies healthy local ZFS members and stable dataset/pool GUIDs, and adds virtual USB, kernel durable-write replay and TrueNAS RAIDZ2 qualification fixtures. |

**Build identity.** The package still identifies itself as `0.4.1`. The [installer](README.md#install-the-unearth-fork) builds the fork independently of Xel USB Importer. To reproduce the tested code on Linux or macOS from a trusted checkout, pin the merge commit.

```sh
UNEARTH_REF=ef6e3c7df4df598973627f5b8215defbf3eb4251 sh install.sh
```

**Upstream maintenance.** The comparison also includes [later upstream changes](https://github.com/ManethonSega/Unearth/compare/8b307669b1292b6abdbbfadc22e7eed81b67e686...4a5e7b91217753a37ce7f3c6e1db34d709c8e28b) to dependencies, benchmarks, coverage reporting, release configuration and contributor guidance. These are separate from the fork's recovery changes.

## Findings and repairs

| Finding | Repair in the fork |
| --- | --- |
| An imaging output or sidecar could alias the source. | Imaging rejects source aliases before writing and locks the output while active. |
| Imaging and carving could resume against stale state or a different input. | V3 imaging binds the source, output and range, verifies committed spans and protects in-progress retries. V2 maps keep their strict stamp checks. Carving verifies its source, options and saved outputs. |
| ext4 could export overwritten free blocks using a deleted file’s old map. | Unearth reports these metadata candidates without exporting their bytes by default. Explicit inspection exports remain `unverified` with `recovered: false`. Currently allocated extents are skipped, and fully unwritten extents still export logical zeros. |
| A deleted ext4 filename could disappear from the live directory or conflict with stale directory bytes. | Unearth checks committed, checksummed JBD2 v3 directory and inode evidence. It prefers the journal name over stale directory bytes and suppresses ambiguous paths. |
| Repeated filename mentions could match unrelated text, and inferred lengths could include stale bytes or drop original trailing zero bytes. | Reference-backed ext4 recovery matches the original path, byte length, and SHA-256 against a unique free block. It skips uninitialized block groups and reuses a scan buffer. |
| FAT, NTFS and exFAT could publish incomplete files. | A short read discards the staged file and records a skipped export. |
| The installer could select upstream instead of the repaired fork. | The fork installer defaults to building `main` and accepts `UNEARTH_REF` to pin the qualified commit. |

## Imaging changes after PR #8

- Sequential v3 imaging now appends chained digest records under alternating
  checksummed headers. Torn header recovery, rejection of corrupt committed
  records, periodic compaction and older v3 snapshot loading are covered.
- Linux CLI users can explicitly opt in to guarded whole-disk resume on
  qualifying, independently write-protected SCSI media. See the
  [requirements and commands](README.md#image-a-failing-drive-first-recommended).
  Windows support is described separately below.
- The independent data-protection review led to private new Unix images,
  exclusive guarded map ownership across replacements, no-clobber summary
  creation and fingerprint checks before checkpoint publication.
- Local Rust 1.89 testing passed 573 tests including the doc test, zero failures
  or ignored tests. Both 1.89 and stable passed all-target Clippy and formatting.
  The 1.89 heap example passed Clippy.
- [Qualification methods and measurements](tests/imaging/README.md) include
  a full 1 GB file, sparse offsets through 8 TB, 119,209 synthetic digest
  records and six QEMU checks. Full multi-terabyte copying, physical power
  loss and USB hardware remain unqualified.

### Stage E Windows imaging

PR #10 introduced V3 on fixed NTFS storage. PR #12 expanded it to the storage types and device checks listed [above](#pr-12-verification).

Windows v3 uses volume and handle identity, source sharing, verified
committed content, a separate map claim and write-through replacement.
The portable implementation accepts removable and network storage and
checks full ReFS file IDs. Guarded whole-disk imaging requires a unique,
already read-only non-system disk. The CLI checks geometry and fingerprints.
See [usage](README.md#image-a-failing-drive-first-recommended) and
[Windows verification](tests/imaging/README.md#native-windows).

Windows V1 and older V2 carving checkpoints migrate on `--resume` after export
validation and a read-only replay of saved progress. The upgraded scan key
binds the canonical path, volume serial and file ID. V2 imaging maps retain
their existing format and stamp validation. Windows also checks actual
committed bytes, zero fills and the unwritten tail to catch timestamp
collisions on FAT32 and exFAT. MCP test requests JSON-encode Windows paths.
The historical PR #8 results below predate these changes.

## PR #8 crash resume and Unicode

This section records the original PR #8 behavior. See [current Windows and Linux support](#verification-on-main) for subsequent changes.

- Imaging v3 uses an initial durable map, 64 MiB SHA-256 span hashes, source
  stamps and stable Unix destination identities. Resume verifies committed
  content before truncating and extending only the uncommitted tail.
- Retry writes are journaled in the map with at most 4 MiB of redo bytes, scoped
  to one hash span and to previously unreadable ranges. Replay verifies the
  old committed digest with the pending ranges logically zeroed, restores the
  durable bytes, verifies the written bytes, then publishes the new map.
- JSON decodes valid escaped UTF-16 surrogate pairs into Unicode scalars and
  rejects invalid pairs. Rust 1.89 Clippy findings in BeFS and ext4 are repaired
  without changing their predicates.
- v2 maps retain their strict original semantics. New maps fall back to v2
  without a suitable destination identity. Raw-media resume, hostile
  concurrent writers or authenticated maps, physical power-cut behavior,
  Windows v3 support and multi-TiB qualification remain outside this result.

### Local PR #8 verification (22 December 2026)

| Check | Result |
| --- | --- |
| Rust 1.89.0 regression | 565 tests passed, including doc tests; zero failed or ignored. |
| Rust 1.89.0 Clippy | All targets and the heap example passed with warnings denied. Formatting passed. Stable 1.100.1 all-target Clippy and formatting passed after two additional syntax-only lint fixes. |
| Imaging | Abrupt subprocess exits before and after the periodic checkpoint, sparse dirty-tail cleanup, interrupted tail resizing, torn retry replay, source/output replacement or change, map corruption, invalid ranges, v2 compatibility and scattered retry recovery passed. |
| Unicode | Valid surrogate pairs and malformed escapes, including a real MCP triage request containing an escaped filename, passed. |
| ext4 | Existing Rust ext4 and journal regressions passed. Ten independent generated correlation cases (five exact exports, five refusals) and the original NIST reference-backed 712-byte file plus duplicate, allocated and erased controls passed with source hashes unchanged. The subsequent kernel and metadata-only checks are recorded below. |

### Data-protection review

The implementation preserves read-only source access and existing source/output
alias checks. The output is locked before map parsing and content verification.
Map bounds, span counts, checksum and redo range membership are checked before
any resume write. A changed source, replaced output, truncated committed
prefix or changed committed bytes fails closed. The tail reset can itself be
interrupted: the next resume accepts a shorter file only if the entire
committed prefix is still present and verified.

Retry map publication precedes in-place writes. The old digest covers every
byte outside the exact pending ranges; those ranges are known zero-filled
bad sectors. The final map is published only after the output is synchronized
and the replayed bytes checked. Failed/silent partial writes retain the redo
record until a successful replay. Previously committed readable sectors
are never intentionally rewritten by a retry.

Review found two important constraints: inode reuse requires a birth-time
identity (otherwise use v2), and hashing a whole committed image each time
would be prohibitive. The implementation uses bounded redo batches and
64 MiB digest spans. PR #8 rewrote maps on each checkpoint. The later
incremental journal reduces this cost for sequential imaging. The protection model
assumes a trusted local map and no non-cooperating concurrent writers.

See the [imaging instructions](README.md#image-a-failing-drive-first-recommended) and the regression tests in
`src/image/checkpoint.rs`, `src/json.rs` and `tests/mcp_test.rs`.

## Historical verification on main

### PR #9 and PR #10

[PR #9 merge `d95c8b5`](https://github.com/ManethonSega/Unearth/commit/d95c8b579df2993c6d9866f358914743f12b29b1)

On 22 December 2026 the fork merged [incremental checkpoints and guarded
Linux resume](https://github.com/ManethonSega/Unearth/pull/9) first, then
[Windows v3 and native CI](https://github.com/ManethonSega/Unearth/pull/10).
Each merge retained all commits and matched the tested branch tree.
These results cover the combined code at [`e096877`](https://github.com/ManethonSega/Unearth/commit/e096877504672f54e729a24ac603e22ebfc6c653).

| Check on the combined code | Observed result |
| --- | --- |
| [Linux](https://github.com/ManethonSega/Unearth/actions/runs/51020572528) | 572 instrumented tests passed, zero failed or ignored. Formatting, Clippy and the heap example passed. |
| [Windows](https://github.com/ManethonSega/Unearth/actions/runs/51020572893) | Windows Server 2022 x64 MSVC on a fixed NTFS volume passed 572 stable tests and Clippy. Rust 1.89 separately passed all 25 imaging tests. Both suites include the abrupt-exit test before and after a periodic checkpoint. |
| [Kernel ext4](https://github.com/ManethonSega/Unearth/actions/runs/51020572900) | All 11 cases passed. Explicit inspection recovered the original name and 8,192 bytes of `journal.txt` from the unmodified fixture. Intact and overwritten free-block candidates stayed report-only by default. |
| [Reference-backed ext4](https://github.com/ManethonSega/Unearth/actions/runs/51020572900) | Ten independent correlation cases passed. The NIST `Botein.txt` candidate matched the original 712 bytes and SHA-256. Duplicate, allocated and erased controls produced no export. Source hashes stayed unchanged. |
| [Original metadata-only benchmark](#metadata-only-overwrite-handling) | The overwrite protection gate passed. The positive recovery gate remains unmet and the original score exits 2. A reference-backed match stays unverified. |

The [scale and VM results](tests/imaging/README.md) cover a full 1 GB file,
high offsets in sparse images, synthetic span digests and an abrupt guest
shutdown. They do not measure full-drive throughput or physical power loss.

### PR #8 verification

[PR #8 qualification](https://github.com/ManethonSega/Unearth/actions/runs/51012745697)
passed on `6b3f60a`. Its merge [`f20493f`](https://github.com/ManethonSega/Unearth/commit/f20493f23e77daf66f0024bb209b261259828d0c)
had the same tree. [Hosted CI](https://github.com/ManethonSega/Unearth/actions/runs/51013081520)
passed 564 instrumented tests with zero failures or ignored tests.
[Post-merge ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/51013081608)
passed 11 kernel cases and ten independent correlation cases. Explicit export
recovered the wiped name `journal.txt` and all 8,192 bytes. Reference-backed
NIST recovery matched all 712 bytes of `Botein.txt` as an unverified candidate.
Duplicate, allocated and erased controls refused export. Input hashes stayed
unchanged. The overwrite gate passed. The original metadata-only positive
gate still fails because the file lacks a usable historical map.

### PR #6 verification

Verified after merging [PR #6](https://github.com/ManethonSega/Unearth/pull/6) at [`a8e0858`](https://github.com/ManethonSega/Unearth/commit/a8e08581c069f35e4e2e3456d4f5be590b5c37df).

| Check | Result |
| --- | --- |
| Full Rust CI | 555 tests passed, with zero failed or ignored. Formatting, Clippy, and the heap example check passed. [CI run](https://github.com/ManethonSega/Unearth/actions/runs/50896526778) |
| Kernel ext4 journal | All 11 cases passed. With explicit export enabled, the unmodified kernel fixture returned the original filename and exact 8,192 bytes. Both the intact and overwritten controls were report-only under the default. [Ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50896526773) |
| Generated correlation images | Ten cases passed, with five exact exports and five refusals. [Ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50896526773) |
| Public NIST DFR-01 | Reference-backed recovery exported the exact 712-byte `Botein.txt`. Duplicate, allocated, and erased controls produced no export. [Ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50896526773) |
| Original metadata-only benchmark | The reporting check and overwrite gate passed. The positive gate still fails, and the original score remains exit 2. `Botein.txt` has no usable metadata map, and intact free-block metadata candidates are also report-only by default. [Ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50896526773) |

Source hashes stayed unchanged across the tested images. See the
[original benchmark findings and export policy](#metadata-only-overwrite-handling).

### Earlier verification on main

[Changes from 0.4.1 through PR #4](https://github.com/ManethonSega/Unearth/compare/8b307669b1292b6abdbbfadc22e7eed81b67e686...83e7da2e6c08fdacb3819e3114554a2dfed47b57)

These results record [PR #4](https://github.com/ManethonSega/Unearth/pull/4) on [`83e7da2`](https://github.com/ManethonSega/Unearth/commit/83e7da2e6c08fdacb3819e3114554a2dfed47b57), before PR #6 changed the default export policy.

| Check | Result |
| --- | --- |
| Full Rust CI | 555 tests passed, zero failed or ignored. Formatting, Clippy, and the heap example check passed. [CI run](https://github.com/ManethonSega/Unearth/actions/runs/50888611094) |
| Generated ext4 images | Ten cases passed, with five exact exports and five refusals. The tests covered both 1 KiB and 4 KiB blocks, unrelated mentions, altered content of the same size, stale bytes after EOF, original trailing zero bytes, duplicates, allocated blocks, and missing references. All source hashes stayed unchanged. [Ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50888611277) |
| Kernel ext4 journal | Nine cases passed. The unmodified kernel fixture recovered the original `journal.txt` filename and all 8,192 bytes after its live entry was wiped. All nine source hashes stayed unchanged. [Ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50888611277) |
| Public NIST DFR-01 | Reference-backed recovery exported the exact 712-byte `Botein.txt`. Duplicate, allocated and erased controls produced no export. Source hashes stayed unchanged. [Ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50888611277) |
| Original metadata-only benchmark | The reporting check passed. The strict recovery gate still exits 2 because the fixture has no usable historical map for `Botein.txt` and an overwritten free-block candidate can still be exported as unverified. [Ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50888611277) |

## Original repair qualification

These are historical results from the [first repair qualification](https://github.com/ManethonSega/Unearth/commit/3d231b3055cf9c1966da67339dbf91ff9aac27e8). PR #6 later changed which ext4 candidates are exported by default.

- **Full CI.** 554 tests passed with zero failures or ignored tests. Formatting, Clippy and the memory profiling example check passed. [GitHub Actions run](https://github.com/ManethonSega/Unearth/actions/runs/50851957402)
- **Kernel ext4 journal fixtures.** All nine cases passed and every input image hash stayed unchanged. On the unmodified kernel-created fixture, the live directory entry had been wiped. Unearth exported `journal.txt` with its original name and all 8,192 bytes matched the known fixture payload. The controls covered retained and conflicting names, overwritten free blocks, allocated blocks, a missing journal, a missing commit, a corrupted journal directory block and an inode-generation mismatch. [Qualification run](https://github.com/ManethonSega/Unearth/actions/runs/50851957425)
- **Original benchmark.** The updated reporting check passed. The earlier adoption gate remains unmet. The NIST case produced no `Botein.txt` payload, and the overwritten free-block case still exported an unverified candidate. [Benchmark and qualification logs](https://github.com/ManethonSega/Unearth/actions/runs/50851957425)
- **Installer and Rust compatibility.** The pinned fork build ran successfully, release and source routing were checked with mocks, and `cargo +1.89.0 check --locked --all-targets` passed.

## Remaining limits

- An ext4 journal name depends on surviving, valid metadata for the file and a reachable directory. Verify exported content against a known original hash or another independent reference when available. An explicit inspection export can contain overwritten bytes.
- File resume requires the original unchanged input and matching saved state. Windows can migrate valid V1 and legacy V2 carving checkpoints. A replay verifies the saved results but cannot establish the history of the entire disk. Whole-disk resume on Linux and Windows requires `--guarded-device` and an explicit map from the first run. Ordinary raw-device reads cannot resume.
- Qualification covered generated images, public benchmarks and virtual disks. Hardware testing is still needed for physical USB adapters, actual power loss and full multi-terabyte copying. PR #14 extends guarded Linux device resume to healthy local ZFS pools with provable independent physical member paths. The actual TrueNAS 25.10.2 storage stack passed its virtual tests; complete installed-appliance qualification remains outstanding. Arbitrary RAID, layered and remote storage remain unqualified. The Windows disk tests use virtual media.


## Metadata-only overwrite handling

The [PR #6 verification](#pr-6-verification) used the original benchmark
inputs. In the NIST DFR-01 image, directory slack names `Botein.txt` at inode 13. The live inode and its sole descriptor-referenced journal copy have the
same generation (`406633874`), zero size, and zero extent entries. The old
journal descriptor names inode-table block 293 and its payload at journal
block 5. There is no surviving metadata map or length for that file in those
records. The reference-backed command in the README still exports the exact
712-byte sample when supplied the independent reference.

The synthetic overwrite control changes only the two former data blocks. Its
inode, directory, journal, and free-block bitmaps match the unmodified copy.
The bitmap establishes current allocation. It cannot show whether a free
block was overwritten after deletion. Both images still produce unverified
metadata rows, with an empty digest and no named export by default. The opt-in
`--export-unverified-ext4` saves the current bytes for inspection, including
changed bytes from the overwrite control, with an unverified status. Fully
unwritten extents still export logical zeros. See the
[README commands for reporting and inspection](README.md#review-unverified-ext4-metadata-candidates).

The original strict benchmark still exits 2. Its overwrite gate now passes
under the safe default. Its positive gate requires byte exports from the
metadata-only cases and remains unmet. The independent reference-backed
NIST test and explicit journal exports are checked separately.

Before the merge, the branch passed [ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50894134462) and [full CI](https://github.com/ManethonSega/Unearth/actions/runs/50894510741). The Rust 1.89 all-target check passed locally.

## Earlier correlation and byte broker qualification

The original NIST DFR-01 ext4 image has retained directory slack for Botein.txt,
but the inode and only descriptor-referenced journal copy have zero size and no
historical extent map. Filename and length cannot be established from metadata.
The earlier experimental implementation used repeated basename mentions and
inferred a length from padding. The reference-backed method below supersedes
that heuristic. The original metadata-only benchmark remains a separate check.

The internal Linux-only `undelete broker --offset 0 --broker-size SIZE` uses a
dedicated supervised socket on stdin, duplicated through safe Rust APIs, with
relative bounded <=1 MiB requests. No path or original disk FD is received by
the parser, no new dependency, no unsafe Rust. Caller must enforce authorization,
verified read-channel range, resource limits and isolation. The broker remains
an explicit Linux-only input mode.

Sequential legacy journal access in the actual catalog path hit the unchanged
90-second worker deadline with uncached 1 KiB requests. The broker now caches
one 64 KiB relative page of supervisor-verified bytes, clamps final pages,
handles cross-page reads, bypasses the cache for >=64 KiB requests, and
invalidates on refill/direct transport failure. Actual transferred bytes
remain charged by the supervisor. The parser receives no extra authority;
the supervisor independently checks grant/identity and must confirm worker
exit and final checks before accepting output. A 50 ms poll is not a guaranteed
revocation deadline. Unit test covers aligned/unaligned, repeated, cross-page,
short-tail, direct bypass and failed-refill behavior.

The following results apply to the early candidate `42531215e68450bb10534649e7713d43fcafa2f8`, before PR #4 and PR #6.
[full CI 50884052583](https://github.com/ManethonSega/Unearth/actions/runs/50884052583)
passed formatting, deny-warnings Clippy, coverage test job and heap example
Clippy. Fresh local Rust 1.89 suite: 556 passed, zero failed/ignored; Rust 1.89
all-target check and current local Clippy passed. [Independent ext4 gate
50884052627](https://github.com/ManethonSega/Unearth/actions/runs/50884052627)
passed nine kernel-journal controls and original benchmark reporting, plus
actual NIST correlated candidate Botein.txt exact 712 B with SHA-256
ff736588517912e854040ac0616ffe966f6cb915fc1fce5247579ac3e6f7d2db and missing-map
duplicate/allocated/erased refusal. Source hashes unchanged. Original strict
metadata-only recovery and overwritten-block gate remain negative; no
unconditional recovery or physical-media claim. The Xel integration tests from
that stage pinned `42531215e68450bb10534649e7713d43fcafa2f8`.

## Reference-backed content correlation

The fork requires a known original relative path, byte length, and SHA-256
for missing-map text exports. Supply these with `--correlation-reference`
when opting in with `--correlate-missing-text`. See the
[README command and reference format](README.md#reference-backed-ext4-recovery).
Repeated filename mentions remain a search filter. When the path lacks an
independent reference, the tool reports a skip and does not scan for that file.
Duplicate exact free-block matches and allocated blocks are also skipped.
The report stays `unverified` and `content-correlated` because the scan cannot
establish deletion history or the original extent. Ordinary metadata recovery
still works independently.

The local before-and-after comparison used the same generated fixtures. On the
192 MiB sparse image, broker reads fell from 188,935,168 to 29,617,152 bytes
(84% fewer), and requests fell from 253 to 102. Both builds returned the exact
same file. The result measures one sparse layout. The 512 MiB search ceiling
and single-block text scope still apply.

[Reproduction commands](tests/xel/README.md#independent-content-correlation-benchmark)

Hosted verification of [`0f2d156`](https://github.com/ManethonSega/Unearth/commit/0f2d156293c65b3c21319503bb6d631afb4892e1) passed [full CI](https://github.com/ManethonSega/Unearth/actions/runs/50887712093) with 555 tests and zero failures or ignored tests. The [ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50887712068) passed all ten generated-image cases, nine kernel journal cases, and the public NIST exact-content and three negative controls. The original metadata-only qualification still reports its separate recovery limits.
