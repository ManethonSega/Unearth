# Xel ext4 recovery benchmark

The standalone repairs started from Unearth 0.4.1 (`unearth-v0.4.1`, `8b307669b1292b6abdbbfadc22e7eed81b67e686`). Run the benchmark against the binary built from the current revision. The original scoring rules come from the [Run 20 benchmark](https://github.com/ManethonSega/Xel-USB-Importer/blob/cbdc529f2e01ecbfdadee3821379f600d929bcac/tests/qualify_unearth_candidate.py) and works without an importer checkout.

## Run on a disposable Linux host

Install the Rust toolchain, Python 3.11 or newer, e2fsprogs, curl and Docker. Run from the repository root. The script generates regular-file ext4 fixtures and verifies the checksum of the public NIST archive. Each candidate execution gets a read-only regular image, a bounded private output directory and no network.

```sh
set -eu
cargo test --locked --lib ext4::tests
cargo test --locked --test ext4_test
cargo build --release --locked --bin unearth
fixture_dir=$(mktemp -d)
trap 'rm -f -- "$fixture_dir/dfr-01-ext.dd.bz2" "$fixture_dir/original.jsonl"; rmdir -- "$fixture_dir"' EXIT
curl --fail --silent --show-error --location --max-time 60 --max-filesize 2277386 \
  --output "$fixture_dir/dfr-01-ext.dd.bz2" \
  https://cfreds-archive.nist.gov/dfr-images/dfr-01-ext.dd.bz2
docker pull ubuntu:24.04
result=0
python3 tests/xel/qualify_unearth_candidate.py \
  target/release/unearth "$fixture_dir/dfr-01-ext.dd.bz2" > "$fixture_dir/original.jsonl" || result=$?
if [ "$result" != 0 ] && [ "$result" != 2 ]; then exit "$result"; fi
python3 tests/xel/check_benchmark_report.py "$fixture_dir/original.jsonl"
```

## Interpret the results

In the fork's unmodified [0.4.1 baseline](https://github.com/ManethonSega/Unearth/actions/runs/50822936333), both benchmark gates failed. The modern fixture returned an exact `gone.txt` and missed `b.txt`. The overwritten fixture returned different bytes for `gone.txt` and reported them as recovered. The public NIST image yielded no `Botein.txt` output.

The unchanged strict score returns 2 when its metadata-only positive gate is
unmet. The default CLI reports unverified ext4 data candidates without exporting
files, so the overwrite gate passes. The reporting check verifies empty export
manifests, the candidate status, and before/after hashes of all inputs. The
separate reference-backed test verifies the public NIST bytes.

Use `--export-unverified-ext4` to inspect the current bytes of metadata
candidates. Their report still has `status: "unverified"` and `recovered: false`,
and the digest identifies the bytes written. The ext4 backend skips candidates
whose mapped blocks are allocated, outside the volume, or lack usable
allocation information.

## Kernel journal fixture

On a disposable Linux runner with passwordless sudo and loop mounting available, run:

```sh
python3 tests/xel/qualify_journal_recovery.py target/release/unearth
```

The fixture creates a regular ext4 image, mounts only that image to create and delete a file, and unmounts it before scanning. The verifier checks that the live extent root is empty and that the live directory block no longer contains the name. It independently checks the descriptor, payload and commit CRC32C for the pre-deletion filename and inode history. With unverified export explicitly enabled, Unearth must return the original filename and exact bytes from this unmodified kernel image. Separate default-mode controls require both the intact and overwritten metadata candidates to be listed without an export.

The retained-name control keeps the kernel-generated inode, journal and block allocation state. It replaces only the live root directory block with the corresponding directory block from an offline deletion of the pre-deletion image. A conflicting-slack control checks that the committed filename takes precedence. Other controls use copies of the unmodified image to exercise overwritten and allocated blocks, a missing journal, a removed commit, a corrupted directory payload and an inode-generation mismatch. Unearth scans each copy read-only with no network.

Filename recovery uses JBD2 v3 full transactions and ext4 checksummed leaf blocks belonging to a directory still reachable by its current path. A committed directory entry must match an allocated historical inode of the same generation as the currently deleted inode. The extent map can come from that transaction or a later committed record of the same inode generation. Multiple credible paths for an inode are treated as ambiguous. Recovery depends on the relevant journal records surviving, and extracted bytes remain `unverified`.

## Independent content correlation benchmark

Run `python3 tests/xel/qualify_content_correlation.py target/release/unearth`
on Linux with e2fsprogs. Add `--baseline /path/to/old/unearth` to compare against
the earlier correlation implementation. The harness independently formats ext4
images with two block sizes, writes and reads back known files, then deletes
them and clears the old inode's map and size. It tests stale bytes past EOF,
original trailing zero bytes, unrelated text that names the file, same-size
changed contents, duplicate and allocated copies, and the absence of an
independent reference. The sparse-volume run counts bytes and requests through
the Unearth socket reader. It checks every input hash before and after runs.

`qualify_missing_map.py` separately reruns the public NIST exact-content and
negative controls. It supplies the known original path, 712-byte length, and
reference digest through the public CLI. The metadata-only benchmark is
unchanged.

## Reference-backed missing-map search

Use `--correlate-missing-text` with `--correlation-reference PATH:SIZE:SHA256`.
The reference should come from a trusted record created independently of the
candidate bytes. Use the relative path within the ext4 volume and the exact
original byte length. The command accepts up to 16 distinct paths. It skips
missing-map names without references, while ordinary metadata recovery still
runs. A single block must contain the basename twice and match the supplied
length and digest. A duplicate exact free-block match is skipped. Exported
candidates remain unverified as filesystem recovery evidence. The supplied
reference verifies the returned bytes and does not establish deletion history
or the original extent location. The search keeps the 512 MiB clean-volume
limit and does not use unknown or uninitialized allocation bitmaps.
