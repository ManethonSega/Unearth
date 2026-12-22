"""Additional QEMU UAS controls: persistent block read failure and geometry changes."""
import argparse
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile
from virtual_usb import MODULES, boot, guest_files, sparse_digest, MIB

SIZE = 96*MIB
BAD = 2*MIB


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "kernel", "modules", "busybox", "bios", "firmware"):
        parser.add_argument("--"+key, type=Path, required=key not in ("bios", "firmware"))
    args = parser.parse_args()
    for key, path in vars(args).items():
        if path:
            setattr(args, key, path.resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="ue-k-usb-", dir=".") as location:
        folder = Path(location).resolve()
        guest_files(args, folder/"guest", MODULES)
        source = folder/"source"
        with source.open("xb") as f:
            f.truncate(SIZE)
            for offset in (0, BAD-4096, BAD, BAD+4096, 64*MIB, SIZE-4096):
                f.seek(offset)
                f.write(hashlib.shake_256(str(offset).encode()).digest(4096))
        before = sparse_digest(source)
        target = folder/"target"
        with target.open("xb") as f:
            f.truncate(256*MIB)
        subprocess.run(["mkfs.ext4", "-F", "-q", target], check=True)
        data = bytearray(source.read_bytes())
        expected_source = hashlib.sha256(data).hexdigest()
        data[BAD:BAD+4096] = bytes(4096)
        expected_bad = hashlib.sha256(data).hexdigest()
        del data
        (folder/"fault.conf").write_text(
            '[inject-error]\nevent = "read_aio"\nerrno = "5"\n'
            f'sector = "{BAD//512}"\nonce = "off"\nimmediately = "on"\n')
        check = f"""
if run >/tmp/error 2>&1; then fail; fi
cat /tmp/error
grep -q "1 unreadable region(s) were zero-filled" /tmp/error || fail
test "$(sha256sum /disk/image | cut -d ' ' -f1)" = {expected_bad} || fail
grep -q '^bad {BAD} 4096$' /disk/map || fail
echo EXACT_BAD_SECTOR
"""
        boot(args, folder, "uas", check, sector=4096, fault_config="fault.conf",
             name="persistent 4Kn EIO, good neighbours and exact bad map", expected="EXACT_BAD_SECTOR")
        # Remove the fault and verify recovery of the original bytes with the same map.
        repair = f"""
run --resume --retry-bad 1 || fail
test "$(sha256sum /disk/image | cut -d ' ' -f1)" = {expected_source} || fail
if grep -q '^bad ' /disk/map; then fail; fi
echo RETRY_VERIFIED
"""
        boot(args, folder, "uas", repair, sector=4096, name="same device after fault clears",
             expected="RETRY_VERIFIED")
        shutil.copyfile(source, folder/"resized")
        with (folder/"resized").open("r+b") as f:
            f.truncate(SIZE+MIB)
            f.seek(SIZE+MIB-4096)
            f.write(hashlib.shake_256(b"resized end").digest(4096))
        refusal = """
before=$(sha256sum /disk/image /disk/map) || fail
if run --resume >/tmp/refuse 2>&1; then fail; fi
cat /tmp/refuse
grep -q "image map does not match" /tmp/refuse || fail
test "$before" = "$(sha256sum /disk/image /disk/map)" || fail
echo GEOMETRY_REFUSED
"""
        boot(args, folder, "uas", refusal, sector=4096, source="resized", name="same WWID, larger capacity",
             expected="GEOMETRY_REFUSED")
        boot(args, folder, "uas", refusal, sector=512, name="same WWID, altered logical sector size",
             expected="GEOMETRY_REFUSED")
        # A slower transport must still produce exact bytes, without
        # presenting read throttling as real adapter firmware behaviour.
        with source.open("rb") as f:
            expected_slow = hashlib.sha256(f.read(8*MIB)).hexdigest()
        slow = f"""
/unearth image /dev/@DISK@ /disk/slow --map /disk/slow.map --guarded-device --quiet --end {8*MIB} || fail
test "$(sha256sum /disk/slow | cut -d ' ' -f1)" = {expected_slow} || fail
echo THROTTLED_COPY_VERIFIED
"""
        boot(args, folder, "uas", slow, sector=4096, read_bps=4*MIB,
             name="4 MiB/s throttled UAS read", expected="THROTTLED_COPY_VERIFIED")
        if before != sparse_digest(source):
            raise RuntimeError("source changed")


if __name__ == "__main__":
    main()
