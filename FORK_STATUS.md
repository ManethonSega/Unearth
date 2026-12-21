# Xel Unearth fork status

Updated 21 December 2026.

The fork's `main` includes the standalone repairs developed from Unearth 0.4.1
and the later upstream updates that were already on `main`. The installer builds
from `main` by default. The original qualification commit remains available for
reference. The fork has no published GitHub release. This work remains isolated
from Xel USB Importer.

- [Upstream 0.4.1 baseline](https://github.com/ManethonSega/Unearth/commit/8b307669b1292b6abdbbfadc22e7eed81b67e686)
- [Qualified commit `3d231b3055cf9c1966da67339dbf91ff9aac27e8`](https://github.com/ManethonSega/Unearth/commit/3d231b3055cf9c1966da67339dbf91ff9aac27e8)
- [Changes from 0.4.1](https://github.com/ManethonSega/Unearth/compare/8b307669b1292b6abdbbfadc22e7eed81b67e686...3d231b3055cf9c1966da67339dbf91ff9aac27e8)
- [Installation from main](README.md#install-the-unearth-fork)

## Findings and repairs

| Finding | Repair in the fork |
| --- | --- |
| An imaging output or sidecar could alias the source. | Imaging rejects source aliases before writing and locks the output while active. |
| Imaging and carving could resume against stale state or a different input. | Version 2 checkpoints bind the operation to the source and its configuration. Imaging binds the destination and byte range, synchronizes written data, then atomically publishes the checkpoint. Carving also checks its options and the saved outputs. |
| ext4 reported overwritten contents as recovered. | ext4 candidate exports are reported as `unverified` with `recovered: false`. Currently allocated extents are skipped, and unwritten extents are exported as logical zeros. |
| A deleted ext4 filename could disappear from the live directory or conflict with stale directory bytes. | Unearth checks committed, checksummed JBD2 v3 directory and inode evidence. It prefers the journal name over stale directory bytes and suppresses ambiguous paths. |
| FAT, NTFS and exFAT could publish incomplete files. | A short read discards the staged file and records a skipped export. |
| The installer could select upstream instead of the repaired fork. | The fork installer defaults to building `main` and accepts `UNEARTH_REF` to pin the qualified commit. |

## Verification on main

- [Full CI on main](https://github.com/ManethonSega/Unearth/actions/workflows/ci.yml?query=branch%3Amain)
- [ext4 qualification on main](https://github.com/ManethonSega/Unearth/actions/workflows/xel-ext4.yml?query=branch%3Amain)

## Original repair qualification

- **Full CI.** 554 tests passed with zero failures or ignored tests. Formatting, Clippy and the memory profiling example check passed. [GitHub Actions run](https://github.com/ManethonSega/Unearth/actions/runs/50851957402)
- **Kernel ext4 journal fixtures.** All nine cases passed and every input image hash stayed unchanged. On the unmodified kernel-created fixture, the live directory entry had been wiped. Unearth exported `journal.txt` with its original name and all 8,192 bytes matched the known fixture payload. The controls covered retained and conflicting names, overwritten free blocks, allocated blocks, a missing journal, a missing commit, a corrupted journal directory block and an inode-generation mismatch. [Qualification run](https://github.com/ManethonSega/Unearth/actions/runs/50851957425)
- **Original benchmark.** The updated reporting check passed. The earlier adoption gate remains unmet. The NIST case produced no `Botein.txt` payload, and the overwritten free-block case still exported an unverified candidate. [Benchmark and qualification logs](https://github.com/ManethonSega/Unearth/actions/runs/50851957425)
- **Installer and Rust compatibility.** The pinned fork build ran successfully, release and source routing were checked with mocks, and `cargo +1.89.0 check --locked --all-targets` passed.

## Remaining limits

- An ext4 journal name depends on surviving, valid metadata for the file and a reachable directory. Verify exported content against a known original hash or another independent reference when available. An overwritten free block can still produce an unverified export.
- Automatic resume requires an unchanged, identifiable regular-file source and a version 2 checkpoint. Legacy checkpoints and raw-device reads require a fresh run. Raw-device imaging can still record progress.
- Qualification covered disposable and benchmark images. Physical USB qualification and Xel USB Importer integration remain outside this result.


## Candidate: missing-map text correlation and large saved-image byte broker

The original NIST DFR-01 ext4 image has retained directory slack for Botein.txt,
but the inode and only descriptor-referenced journal copy have zero size and no
historical extent map. Filename and length cannot be established from metadata.
The option `undelete --correlate-missing-text` is separate from ordinary
metadata undelete: on a clean non-bigalloc ext4 volume <=512 MiB, with up to 16
missing-map names, inspect free single blocks. Require a unique repeated exact
basename in printable padded text; do not select ambiguous blocks, allocated
blocks or multiple matching names. Export at most the inferred nonzero prefix,
through the existing no-clobber publisher. `status=unverified`,
`recovered=false`, `method=content-correlated` distinguish the candidate.
Name, original length, deletion and original integrity are not established.
Inputs, names, expected hashes and offsets for NIST are only in independent tests,
not product code. Ordinary metadata recovery and the original benchmark gate
do not change. Only the explicit option enables correlation.

The internal Linux-only `undelete broker --offset 0 --broker-size SIZE` uses a
dedicated supervised socket on stdin, duplicated through safe Rust APIs, with
relative bounded <=1 MiB requests. No path or original disk FD is received by
the parser, no new dependency, no unsafe Rust. Caller must enforce authorization,
verified read-channel range, resource limits and isolation; the option does not
itself confer authority. This is a candidate branch, not main or a release.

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

Final exact candidate commit `42531215e68450bb10534649e7713d43fcafa2f8`:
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
unconditional recovery or physical-media claim. The Xel integration pins the
exact implementation commit; this status-only descendant does not alter it.

## Candidate follow-up on content correlation

The standalone `xel/ext4-correlation-qualification` branch requires a known
original relative path, byte length, and SHA-256 for missing-map text exports.
Repeated filename mentions remain a search filter. When the path lacks an
independent reference, the tool reports a skip and does not scan for that file.
Duplicate exact free-block matches and allocated blocks are also skipped.
The report stays `unverified` and `content-correlated` because the scan cannot
establish deletion history or the original extent. Ordinary metadata recovery
still works independently.

The local comparison used ten separately formatted ext4 fixtures with 1 KiB
and 4 KiB blocks. The earlier scanner accepted unrelated filename mentions and
same-length altered content, appended stale bytes after EOF, and discarded
original trailing zero bytes. The follow-up returned five exact matches and
skipped five negative cases. Every source hash stayed unchanged. On the 192 MiB
sparse fixture, bytes read through the broker fell from 188,935,168 to 29,617,152
and read requests fell from 253 to 102. Both runs returned the same exact file.
This comparison measures one sparse layout. The 512 MiB search ceiling and
single-block text scope remain in place.

[Reproduction commands](tests/xel/README.md#independent-content-correlation-benchmark)

Hosted verification of [`0f2d156`](https://github.com/ManethonSega/Unearth/commit/0f2d156293c65b3c21319503bb6d631afb4892e1) passed [full CI](https://github.com/ManethonSega/Unearth/actions/runs/50887712093) with 555 tests and zero failures or ignored tests. The [ext4 qualification](https://github.com/ManethonSega/Unearth/actions/runs/50887712068) passed all ten generated-image cases, nine kernel journal cases, and the public NIST exact-content and three negative controls. The original metadata-only qualification still reports its separate recovery limits.
