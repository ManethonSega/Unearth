"""Generated disks only: QEMU USB BOT/UAS, 512e/4Kn, removal and resume."""
import argparse
import hashlib
import json
import errno
import os
from pathlib import Path
import subprocess
import tempfile
import time
from virtual_power import guest_files, digest, MIB, WWN, INIT, FINISH, RESUME

MODULES = ("crc16", "crc32c_generic", "jbd2", "mbcache", "ext4", "usb-common", "usbcore",
           "xhci-hcd", "xhci-pci", "usb-storage", "uas")
USB_INIT = INIT.replace("virtio_blk;", "virtio_blk " + " ".join(MODULES) + ";").replace(
    "for i in $(seq 1 20000); do test -b /dev/@DISK@ && break; done",
    "for i in $(seq 1 30); do test -b /dev/@DISK@ && break; sleep 1; done\n"
    "test -b /dev/@DISK@ || { dmesg | tail -80; poweroff -f; }")
BOT = """
# Linux usb-storage may deliberately suppress VPD queries. Never trust a
# bridge serial alone as a substitute for the missing persistent disk ID.
test "$(cat /sys/block/@DISK@/ro)" = 1 || fail
if run; then fail; fi
test ! -e /disk/image && test ! -e /disk/map || fail
/unearth image /dev/@DISK@ /disk/image --quiet || fail
cmp /dev/@DISK@ /disk/image || fail
"""
REMOVE = """
run &
pid=$!
while kill -0 "$pid" 2>/dev/null; do
    if test -f /disk/map && dd if=/disk/map bs=4096 skip=1 count=1 2>/dev/null | grep -q '^unearth-journal-1 1 '; then
        kill -STOP "$pid" || fail
        before=$(sha256sum /disk/map) || fail
        echo DETACH_NOW
        for i in $(seq 1 50); do
            test ! -e /sys/block/@DISK@ && break
            sleep 1
        done
        test ! -e /sys/block/@DISK@ || fail
        kill -CONT "$pid" || fail
        if wait "$pid"; then fail; fi
        test "$before" = "$(sha256sum /disk/map)" || fail
        echo DETACH_CONFIRMED
        break
    fi
done
"""
REFUSE = """
before=$(sha256sum /disk/image /disk/map) || fail
if run --resume; then fail; fi
test "$before" = "$(sha256sum /disk/image /disk/map)" || fail
"""
UNALIGNED = """
if run --start 512; then fail; fi
test ! -e /disk/image && test ! -e /disk/map || fail
"""


def sparse_digest(path):
    """Hash every allocated extent and its position, without reading TB of zeros."""
    h = hashlib.sha256()
    size = path.stat().st_size
    with path.open("rb") as f:
        offset = 0
        while offset < size:
            try:
                begin = os.lseek(f.fileno(), offset, os.SEEK_DATA)
            except OSError as exc:
                if exc.errno == errno.ENXIO:
                    break
                raise
            end = min(size, os.lseek(f.fileno(), begin, os.SEEK_HOLE))
            h.update(f"{begin}:{end}\n".encode())
            f.seek(begin)
            remaining = end - begin
            while remaining:
                block = f.read(min(MIB, remaining))
                if not block:
                    raise RuntimeError("truncated source extent")
                h.update(block)
                remaining -= len(block)
            offset = end
    return (size, h.hexdigest())

def detach(proc):
    for request in ({"execute": "qmp_capabilities", "id": 1},
                    {"execute": "device_del", "arguments": {"id": "usbbridge"}, "id": 2}):
        proc.stdin.write(json.dumps(request) + "\n")
        proc.stdin.flush()
        # QEMU records replies in the separate monitor transcript.


def boot(args, folder, protocol, script, *, sector=512, physical=4096, port=1,
         wwn=WWN, name="", cut=False, detach_device=False, expected=None, source="source", fault_config=None, read_bps=None):
    guest = folder / "guest"
    init = guest / "init"
    # Explicitly set native sector-size; test the 4Kn refusal separately.
    init.write_text((USB_INIT + script + FINISH).replace("@DISK@", "sda")
                    .replace("--quiet", f"--quiet --sector-size {sector}"))
    init.chmod(0o755)
    paths = sorted(str(p.relative_to(guest)) for p in guest.rglob("*"))
    with (folder / "initrd").open("wb") as stream:
        subprocess.run(["cpio", "-o", "-H", "newc", "--quiet"], cwd=guest, check=True,
                       input=("\n".join(paths)+"\n").encode(), stdout=stream)
    serial = folder / "serial.log"
    serial.unlink(missing_ok=True)
    monitor = folder / "monitor.log"
    backend = source if fault_config is None else f"blkdebug:{fault_config}:{source}"
    throttle = "" if read_bps is None else f",bps_rd={read_bps}"
    cmd = ["qemu-system-x86_64", "-m", "512", "-nodefaults", "-no-reboot",
           "-display", "none", "-serial", "file:serial.log", "-kernel", str(args.kernel),
           "-initrd", "initrd", "-append", "console=ttyS0 quiet panic=-1",
           "-qmp", "stdio",
           "-device", "qemu-xhci,id=xhci",
           "-drive", "file=target,format=raw,if=virtio,cache=writeback",
           "-drive", f"file={backend},format=raw,if=none,id=src,readonly=on{throttle}",
           "-device", f"usb-{protocol},id=usbbridge,bus=xhci.0,port={port}",
           "-device", f"scsi-hd,bus=usbbridge.0,drive=src,scsi-id=0,lun=0,wwn={wwn},serial=UE-89001,logical_block_size={sector},physical_block_size={physical}"]
    for flag in ("bios", "firmware"):
        if getattr(args, flag):
            cmd += ["-bios" if flag == "bios" else "-L", str(getattr(args, flag))]
    original = sparse_digest(folder / source)
    detached = False
    deadline = time.monotonic() + 120
    with monitor.open("w") as transcript, subprocess.Popen(
            cmd, cwd=folder, stdin=subprocess.PIPE, stdout=transcript,
            stderr=subprocess.STDOUT, text=True) as proc:
        try:
            while proc.poll() is None and time.monotonic() < deadline:
                log = serial.read_text(errors="replace") if serial.exists() else ""
                if "DETACH_NOW" in log and not detached:
                    detach(proc)
                    detached = True
                if "CUT_NOW" in log:
                    proc.kill()
                    break
                time.sleep(0.02)
            if proc.poll() is None:
                proc.kill()
            rc = proc.wait()
        finally:
            if proc.poll() is None:
                proc.kill()
    log = serial.read_text(errors="replace").splitlines() if serial.exists() else []
    if detached and not any(json.loads(line).get("id") == 2 and "return" in json.loads(line)
                            for line in monitor.read_text().splitlines() if line.startswith("{")):
        raise RuntimeError("QMP did not confirm device removal")
    log += monitor.read_text().splitlines()
    if original != sparse_digest(folder / source):
        raise RuntimeError("source changed")
    passed = (rc == -9 and "CUT_NOW" in log) if cut else (
        rc == 0 and "TEST_PASSED" in log and "TEST_FAILED" not in log)
    if detach_device:
        passed &= "DETACH_CONFIRMED" in log
    if expected:
        passed &= any(expected in line for line in log)
    if not passed:
        raise RuntimeError(name + "\n" + "\n".join(log[-40:]))
    print(name + " passed; source unchanged", [s for s in log if s.startswith(("Error:", "Done."))], flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "kernel", "modules", "busybox", "bios", "firmware"):
        parser.add_argument("--"+key, type=Path, required=key not in ("bios", "firmware"))
    args = parser.parse_args()
    for key, path in vars(args).items():
        if path:
            setattr(args, key, path.resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="ue-usb-") as directory:
        folder = Path(directory)
        guest_files(args, folder / "guest", MODULES)
        with (folder / "source").open("xb") as f:
            f.truncate(96*MIB)
            for i in [0, 64*MIB, 96*MIB-4096]:
                f.seek(i)
                f.write(hashlib.shake_256(str(i).encode()).digest(4096))
        for protocol, sector in (("bot", 512), ("uas", 4096)):
            target = folder / "target"
            with target.open("wb") as f:
                f.truncate(256*MIB)
            subprocess.run(["mkfs.ext4", "-F", "-q", target], check=True)
            if protocol == "bot":
                boot(args, folder, protocol, BOT, sector=sector,
                     name="BOT unproven identity refusal and read-only fresh copy",
                     expected="reading disk device/wwid")
                continue
            if sector == 4096:
                boot(args, folder, protocol, UNALIGNED, sector=sector,
                     name="4Kn unaligned refusal", expected="disk-aligned")
            boot(args, folder, protocol, REMOVE, sector=sector, name=f"{protocol} detach",
                 detach_device=True)
            boot(args, folder, protocol, REFUSE, sector=sector, port=2,
                 wwn="0x5000123456789def", name=f"{protocol} wrong disk refusal",
                 expected="image map does not match")
            boot(args, folder, protocol, RESUME, sector=sector, port=2, name=f"{protocol} replug on new port")

        # Capacity extends beyond the SCSI READ CAPACITY(10) limit. Inspect
        # only the last 8 MiB of the 4 TB virtual device, with native 4Kn IO.
        size = 4*10**12
        start = size-8*MIB
        expected = hashlib.sha256()
        with (folder / "large").open("xb") as f:
            f.truncate(size)
            f.seek(0)
            f.write(hashlib.shake_256(b"first").digest(4096))
            for i in range(8):
                f.seek(start+i*MIB)
                block = hashlib.shake_256(str(i).encode()).digest(MIB)
                f.write(block)
                expected.update(block)
        with (folder / "target").open("wb") as f:
            f.truncate(256*MIB)
        subprocess.run(["mkfs.ext4", "-F", "-q", folder / "target"], check=True)
        sha = expected.hexdigest()
        script = f"""
test "$(cat /sys/block/@DISK@/size)" = {size//512} || fail
test "$(cat /sys/block/@DISK@/queue/logical_block_size)" = 4096 || fail
run --start {start} --end {size} || fail
test "$(sha256sum /disk/image | cut -d ' ' -f1)" = {sha} || fail
run --start {start} --end {size} --resume || fail
test "$(sha256sum /disk/image | cut -d ' ' -f1)" = {sha} || fail
"""
        boot(args, folder, "uas", script, sector=4096, source="large",
             name="4 TB 4Kn UAS high-offset copy and resume")


if __name__ == "__main__":
    main()
