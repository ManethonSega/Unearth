# Xel ext4 recovery benchmark

This branch starts from Unearth 0.4.1 (`unearth-v0.4.1`, `8b307669b1292b6abdbbfadc22e7eed81b67e686`). Run the benchmark against the binary built from the current revision. The test script is a byte-for-byte copy of the [Run 20 benchmark](https://github.com/ManethonSega/Xel-USB-Importer/blob/cbdc529f2e01ecbfdadee3821379f600d929bcac/tests/qualify_unearth_candidate.py) and works without an importer checkout.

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

The historical score still returns 2 when the NIST sample lacks a usable map or the overwritten candidate is exported. The reporting check independently checks the exact candidate bytes, report status, output hashes, unexpected paths and before/after hashes of every input.

An exported ext4 candidate has `status: "unverified"` and `recovered: false`. Its digest identifies the exported bytes. Original integrity requires an independent reference. The ext4 backend skips candidates whose mapped blocks are allocated, outside the volume, or lack usable allocation information.

## Kernel journal fixture

On a disposable Linux runner with passwordless sudo and loop mounting available, run:

```sh
python3 tests/xel/qualify_journal_recovery.py target/release/unearth
```

The fixture creates a regular ext4 image, mounts only that image to create and delete a file, and unmounts it before scanning. The verifier checks the emptied live extent root and independently validates a matching pre-deletion inode in a JBD2 transaction using descriptor, payload and commit CRC32C. The kernel used by this test wipes the deleted directory entry, so the resulting image exercises the current filename-discovery limit.

The retained-name control keeps the kernel-generated inode, journal and block allocation state. It replaces only the live root directory block with the corresponding directory block from an offline deletion of the pre-deletion image. This supplies a known stale directory entry and allows the test to verify extraction through the actual journal. Further copies exercise overwritten free blocks, a currently allocated block and a missing journal header. Unearth scans each copy read-only with no network.
