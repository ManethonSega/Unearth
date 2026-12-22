"""One-shot QEMU test with only temporary, generated raw disks and no networking.

Supply a Debian cloud amd64 kernel with built-in ext4 and virtio PCI, its
module tree, static BusyBox and a trusted local Linux release build. No sudo,
mounts on the host, host disk passthrough or scheduled jobs are used.
"""
import argparse
import hashlib
import lzma
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

MIB = 1024**2
WWN = "0x5000123456789abc"
INIT = """#!/bin/sh
export PATH=/bin
/bin/busybox --install -s /bin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev
for m in scsi_common scsi_mod sd_mod virtio_scsi virtio_blk; do
    insmod /$m.ko || poweroff -f
done
for i in $(seq 1 20000); do test -b /dev/@DISK@ && break; done
mount -t ext4 /dev/vda /disk || poweroff -f
run() { /unearth image /dev/@DISK@ /disk/image --map /disk/map --guarded-device --quiet "$@"; }
fail() { echo TEST_FAILED; poweroff -f; }
"""
CUT = """
run &
pid=$!
# Once the second journal header is visible, the first span has been
# synchronized. Stop the VM without a guest shutdown or a final checkpoint.
while kill -0 "$pid" 2>/dev/null; do
    if test -f /disk/map && dd if=/disk/map bs=4096 skip=1 count=1 2>/dev/null | grep -q '^unearth-journal-1 1 '; then
        kill -STOP "$pid" || fail
        echo CUT_NOW
        while :; do read line; done
    fi
done
fail
"""
REFUSE = """
before=$(sha256sum /disk/image /disk/map) || fail
if run --resume; then fail; fi
test "$before" = "$(sha256sum /disk/image /disk/map)" || fail
"""
RESUME = """
run --resume || fail
cmp /dev/@DISK@ /disk/image || fail
test "$(stat -c %a /disk/image)" = 600 || fail
test "$(stat -c %a /disk/map)" = 600 || fail
grep -q '^pos 100663296$' /disk/map || fail
"""
FINISH = """
umount /disk || fail
echo TEST_PASSED
poweroff -f
"""


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def guest_files(args, guest, extra_modules=()):
    for directory in ("bin", "dev", "sys", "proc", "tmp", "disk"):
        (guest / directory).mkdir(parents=True)
    shutil.copy(args.busybox, guest / "bin/busybox")
    (guest / "bin/sh").symlink_to("busybox")
    shutil.copy(args.binary, guest / "unearth")
    for lib in subprocess.check_output(["ldd", args.binary], text=True).split():
        if lib.startswith("/"):
            target = guest / lib.lstrip("/")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(lib, target)
    for module in ("scsi_common", "scsi_mod", "sd_mod", "virtio_scsi", "virtio_blk", *extra_modules):
        paths = list(args.modules.rglob(module + ".ko.xz")) + list(args.modules.rglob(module + ".ko"))
        path, = paths
        data = path.read_bytes()
        (guest / (module + ".ko")).write_bytes(lzma.decompress(data) if path.suffix == ".xz" else data)


def boot(args, folder, name, script, *, wwn=WWN, source="source", readonly="on", moved=False, duplicate=False):
    guest = folder / "guest"
    init = guest / "init"
    init.write_text((INIT + script + FINISH).replace("@DISK@", "sdb" if moved else "sda"))
    init.chmod(0o755)
    paths = sorted(str(p.relative_to(guest)) for p in guest.rglob("*"))
    with (folder / "initrd").open("wb") as stream:
        subprocess.run(["cpio", "-o", "-H", "newc", "--quiet"], cwd=guest, check=True,
                       input=("\n".join(paths)+"\n").encode(), stdout=stream)
    cmd = ["qemu-system-x86_64", "-m", "512", "-nodefaults", "-no-reboot",
           "-display", "none", "-serial", "stdio", "-kernel", str(args.kernel),
           "-initrd", "initrd", "-append", "console=ttyS0 quiet panic=-1",
           "-device", "virtio-scsi-pci,id=scsi",
           "-drive", "file=target,format=raw,if=virtio,cache=writeback"]
    if args.bios:
        cmd.extend(["-bios", str(args.bios)])
    if args.firmware:
        cmd.extend(["-L", str(args.firmware)])
    if moved:
        other_id = WWN if duplicate else "0x5000123456789bbb"
        cmd.extend(["-drive", "file=decoy,format=raw,if=none,id=other,readonly=on",
                    "-device", f"scsi-hd,bus=scsi.0,drive=other,scsi-id=0,wwn={other_id},serial=DECOY"])
    cmd.extend(["-drive", f"file={source},format=raw,if=none,id=src,readonly={readonly}",
                "-device", f"scsi-hd,bus=scsi.0,drive=src,scsi-id={int(moved)},wwn={wwn},serial=UE-89001"])
    original = digest(folder / source)
    log = []
    with subprocess.Popen(cmd, cwd=folder, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, text=True) as proc:
        for line in proc.stdout:
            log.append(line.strip())
            if line.strip() == "CUT_NOW":
                proc.kill()
                break
        rc = proc.wait()
    if original != digest(folder / source):
        raise RuntimeError("source changed")
    if script == CUT:
        passed = rc == -9 and "CUT_NOW" in log
    else:
        passed = rc == 0 and "TEST_PASSED" in log and "TEST_FAILED" not in log
    if script == REFUSE:
        message = "kernel read-only" if readonly == "off" else "image map does not match"
        if duplicate:
            message = "duplicate source WWID"
        passed = passed and any(message in line for line in log)
    if script == RESUME:
        passed = passed and any("31.88 MiB sparse" in line for line in log)
    if not passed:
        raise RuntimeError(name + "\n" + "\n".join(log[-30:]))
    print(name, "passed, source unchanged", [s for s in log if s.startswith(("Error:", "Done."))], flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "kernel", "modules", "busybox", "bios", "firmware"):
        parser.add_argument("--"+key, type=Path, required=key not in ("bios", "firmware"))
    args = parser.parse_args()
    for key, path in vars(args).items():
        if path:
            setattr(args, key, path.resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="unearth-vm-") as directory:
        folder = Path(directory)
        guest_files(args, folder / "guest")
        with (folder / "source").open("xb") as f:
            f.truncate(96*MIB)
            for i in [0, 64*MIB, 96*MIB-4096]:
                f.seek(i)
                f.write(hashlib.shake_256(str(i).encode()).digest(4096))
        shutil.copyfile(folder / "source", folder / "decoy")
        with (folder / "decoy").open("r+b") as f:
            f.write(b"altered partition table")
        with (folder / "target").open("xb") as f:
            f.truncate(256*MIB)
        subprocess.run(["mkfs.ext4", "-F", "-q", folder / "target"], check=True)
        boot(args, folder, "abrupt VM power cut", CUT)
        boot(args, folder, "different WWID", REFUSE, wwn="0x5000123456789def")
        boot(args, folder, "same WWID, changed content", REFUSE, source="decoy")
        boot(args, folder, "writable source", REFUSE, readonly="off")
        boot(args, folder, "duplicate identifier", REFUSE, moved=True, duplicate=True)
        boot(args, folder, "same disk moved to /dev/sdb", RESUME, moved=True)


if __name__ == "__main__":
    main()
