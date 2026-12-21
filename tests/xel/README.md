# Xel ext4 recovery benchmark

This branch starts from Unearth 0.4.1 (`unearth-v0.4.1`, `8b307669b1292b6abdbbfadc22e7eed81b67e686`). Run the benchmark against the binary built from the current revision. The test script is a byte-for-byte copy of the [Run 20 benchmark](https://github.com/ManethonSega/Xel-USB-Importer/blob/cbdc529f2e01ecbfdadee3821379f600d929bcac/tests/qualify_unearth_candidate.py) and works without an importer checkout.

## Run on a disposable Linux host

Install the Rust toolchain, Python 3.11 or newer, e2fsprogs, curl and Docker. Run from the repository root. The script generates regular-file ext4 fixtures and verifies the checksum of the public NIST archive. Each candidate execution gets a read-only regular image, a bounded private output directory and no network.

```sh
set -eu
cargo test --locked --lib ext4::tests
cargo build --release --locked --bin unearth
fixture_dir=$(mktemp -d)
trap 'rm -f -- "$fixture_dir/dfr-01-ext.dd.bz2"; rmdir -- "$fixture_dir"' EXIT
curl --fail --silent --show-error --location --max-time 60 --max-filesize 2277386 \
  --output "$fixture_dir/dfr-01-ext.dd.bz2" \
  https://cfreds-archive.nist.gov/dfr-images/dfr-01-ext.dd.bz2
docker pull ubuntu:24.04
python3 tests/xel/qualify_unearth_candidate.py \
  target/release/unearth "$fixture_dir/dfr-01-ext.dd.bz2"
```

## Interpret the results

The original 0.4.1 benchmark returns 2 because both benchmark gates fail. `gone.txt` matches the original in the modern fixture, `b.txt` is missed, and `gone.txt` is incorrectly reported as recovered after its original bytes are overwritten. There is no `Botein.txt` output from the NIST fixture. The script checks exact output hashes, unexpected paths and input hashes before and after each run. See the [baseline evidence](https://github.com/ManethonSega/Xel-USB-Importer/actions/runs/50819705461).

The [experimental parser patch](https://github.com/ManethonSega/Xel-USB-Importer/blob/cbdc529f2e01ecbfdadee3821379f600d929bcac/tests/unearth_ext4_alignment.patch) fixes the directory-record alignment and empty extent-root checks. It recovered both generated files, found the NIST filename without a usable retained extent map, and still misclassified the overwritten payload. Keep the NIST result visible for comparison. Add a separate positive fixture with independently verified journal history, plus negative cases for inode reuse and reallocated blocks. Confirm original bytes against independent ground truth and distinguish unverified candidates in reports. See the [patched evidence](https://github.com/ManethonSega/Xel-USB-Importer/actions/runs/50820286260).
