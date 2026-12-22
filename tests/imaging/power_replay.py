"""Model storage power loss by replaying kernel dm-log-writes durable prefixes.

All disks are private generated files attached to an offline QEMU guest.
The recording guest shuts down only after marks; the replay excludes all later
writes including the clean unmount. Physical flush honesty is not tested.
"""
import argparse
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile
from virtual_power import guest_files, digest, MIB
EXT4_MODULES = ("crc16", "crc32c_generic", "jbd2", "mbcache", "ext4")

INIT = """#!/bin/sh
export PATH=/bin
/bin/busybox --install -s /bin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev
fail() { echo TEST_FAILED; poweroff -f; }
for m in virtio_blk crc16 crc32c_generic jbd2 mbcache ext4 dm-mod dm-log-writes; do
    insmod /$m.ko || fail
done
for i in $(seq 1 30); do test -b /dev/vdc && break; sleep 1; done
mount -t ext4 -o ro /dev/vdb /src || fail
run() { /unearth image /src/source /disk/image --map /disk/map --quiet "$@"; }
"""
RECORD = """
/bin/dmsetup create ue-log --noudevsync --noudevrules --table '0 524288 log-writes /dev/vda /dev/vdc' || fail
test "$(cat /sys/block/dm-0/dm/name)" = ue-log || fail
mount -t ext4 /dev/dm-0 /disk || fail
run &
pid=$!
while kill -0 "$pid" 2>/dev/null; do
    if test -f /disk/map; then
        kill -STOP "$pid" || fail
        /bin/dmsetup message ue-log 0 mark initial || fail
        kill -CONT "$pid" || fail
        break
    fi
done
while kill -0 "$pid" 2>/dev/null; do
    if test -f /disk/map && dd if=/disk/map bs=4096 skip=1 count=1 2>/dev/null | grep -q '^unearth-journal-1 1 '; then
        kill -STOP "$pid" || fail
        /bin/dmsetup message ue-log 0 mark periodic || fail
        kill -KILL "$pid" || fail
        kill -CONT "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null
        echo MARKS_RECORDED
        for i in $(seq 1 10); do umount /disk && break; sleep 1; done
        grep -q " /disk " /proc/mounts && fail
        /bin/dmsetup remove ue-log --noudevsync --noudevrules || fail
        break
    fi
done
"""
RESTORE = """
/bin/dmsetup create ue-replay --noudevsync --noudevrules --table '0 524288 linear /dev/vda 0' || fail
test "$(cat /sys/block/dm-0/dm/name)" = ue-replay || fail
mount -t ext4 /dev/dm-0 /disk || fail
if test -f /disk/map; then
    run --resume || fail
else
    # A cut before the initial checkpoint becomes durable can leave an
    # unpublished output. Never overwrite it; use a new recovery path.
    test ! -f /disk/map || fail
    /unearth image /src/source /disk/new-image --map /disk/new-map --quiet || fail
    cmp /src/source /disk/new-image || fail
    echo NO_DURABLE_MAP
fi
if test -f /disk/map; then
    cmp /src/source /disk/image || fail
    grep -q '^pos 100663296$' /disk/map || fail
fi
umount /disk || fail
"""
ADVANCED = """
/bin/dmsetup create ue-replay --noudevsync --noudevrules --table '0 524288 linear /dev/vda 0' || fail
mount -t ext4 /dev/dm-0 /disk || fail
test -f /disk/map || fail
# Corrupt both durable headers: refusal may not modify the affected files.
cp /disk/map /tmp/original-map || fail
dd if=/dev/zero of=/disk/map bs=4096 count=2 conv=notrunc 2>/dev/null || fail
before=$(sha256sum /disk/image /disk/map) || fail
if run --resume; then fail; fi
test "$before" = "$(sha256sum /disk/image /disk/map)" || fail
echo TORN_HEADERS_REFUSED
cat /tmp/original-map > /disk/map || fail
# A falsely persisted committed span must be detected even with an intact map.
dd if=/disk/image of=/tmp/original-byte bs=1 count=1 2>/dev/null || fail
printf '\\000' | dd of=/disk/image bs=1 count=1 conv=notrunc 2>/dev/null || fail
before=$(sha256sum /disk/image /disk/map) || fail
if run --resume; then fail; fi
test "$before" = "$(sha256sum /disk/image /disk/map)" || fail
echo COMMITTED_CORRUPTION_REFUSED
dd if=/tmp/original-byte of=/disk/image bs=1 count=1 conv=notrunc 2>/dev/null || fail
# An uncommitted tail can be dirty, but must be recopied byte-exactly.
printf 'stale uncommitted data' | dd of=/disk/image bs=1 seek=67108864 conv=notrunc 2>/dev/null || fail
run --resume || fail
cmp /src/source /disk/image || fail
grep -q '^pos 100663296$' /disk/map || fail
echo TAIL_RECOPIED
umount /disk || fail
"""
END = """
umount /src || fail
echo TEST_PASSED
poweroff -f
"""


def copy_tool(binary, target, guest):
    shutil.copy(binary, guest / target)
    for lib in subprocess.check_output(["ldd", binary], text=True).split():
        if lib.startswith("/"):
            # ldd may resolve a library from a host staging directory.
            # Make that absolute path available in the guest and its usual
            # loader search path as well.
            for path in (guest / lib.lstrip("/"), guest / "lib/x86_64-linux-gnu" / Path(lib).name):
                path.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(lib, path)


def boot(args, folder, target, script):
    guest = folder / "guest"
    init = guest / "init"
    init.write_text(INIT + script + END)
    init.chmod(0o755)
    paths = sorted(str(p.relative_to(guest)) for p in guest.rglob("*"))
    with (folder / "initrd").open("wb") as stream:
        subprocess.run(["cpio", "-o", "-H", "newc", "--quiet"], cwd=guest, check=True,
                       input=("\n".join(paths)+"\n").encode(), stdout=stream)
    cmd = ["qemu-system-x86_64", "-m", "512", "-nodefaults", "-no-reboot",
           "-display", "none", "-serial", "stdio", "-kernel", str(args.kernel),
           "-initrd", "initrd", "-append", "console=ttyS0 quiet panic=-1",
           "-drive", f"file={target},format=raw,if=virtio,cache=writeback",
           "-drive", "file=source-disk,format=raw,if=virtio,readonly=on",
           "-drive", "file=log,format=raw,if=virtio,cache=writeback"]
    if args.bios:
        cmd += ["-bios", str(args.bios)]
    if args.firmware:
        cmd += ["-L", str(args.firmware)]
    result = subprocess.run(cmd, cwd=folder, capture_output=True, text=True, timeout=180)
    if result.returncode or "TEST_PASSED" not in result.stdout or "TEST_FAILED" in result.stdout:
        raise RuntimeError(result.stdout[-6000:] + result.stderr[-2000:])
    return result.stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "kernel", "modules", "busybox", "dmsetup", "replay-log", "bios", "firmware"):
        parser.add_argument("--"+key, type=Path, required=key not in ("bios", "firmware"))
    parser.add_argument("--advanced", action="store_true", help="additional corruption and stale-tail controls")
    args = parser.parse_args()
    for key, path in vars(args).items():
        if isinstance(path, Path):
            setattr(args, key, path.resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="ue-replay-", dir=".") as location:
        folder = Path(location).resolve()
        guest_files(args, folder / "guest", (*EXT4_MODULES, "dm-mod", "dm-log-writes"))
        (folder / "guest/src").mkdir()
        copy_tool(args.dmsetup, "bin/dmsetup", folder / "guest")
        inputs = folder / "inputs"
        inputs.mkdir()
        with (inputs / "source").open("xb") as f:
            for i in range(96):
                f.write(hashlib.shake_256(str(i).encode()).digest(MIB))
        for name, size in (("source-disk", 160), ("base", 256), ("log", 512)):
            with (folder / name).open("xb") as f:
                f.truncate(size*MIB)
        subprocess.run(["mkfs.ext4", "-F", "-q", "-d", inputs, folder / "source-disk"], check=True)
        subprocess.run(["mkfs.ext4", "-F", "-q", folder / "base"], check=True)
        shutil.copyfile(folder / "base", folder / "record")
        source_hash = digest(folder / "source-disk")
        log = boot(args, folder, "record", RECORD)
        if "MARKS_RECORDED" not in log:
            raise RuntimeError("no periodic durable-prefix mark recorded")
        previous = -1
        for mark in ("initial", "periodic"):
            restored = folder / "restored"
            shutil.copyfile(folder / "base", restored)
            cmd = [args.replay_log, "--log", folder / "log", "--end-mark", mark]
            entry = int(subprocess.check_output(cmd + ["--find"], text=True).strip())
            if entry <= previous:
                raise RuntimeError("missing or unordered storage replay mark")
            previous = entry
            subprocess.run(cmd + ["--replay", restored], check=True)
            report = boot(args, folder, "restored", RESTORE)
            if mark == "periodic" and "32.00 MiB copied" not in report:
                raise RuntimeError("periodic checkpoint not durable or not resumed")
            if digest(folder / "source-disk") != source_hash:
                raise RuntimeError("source changed")
            print(mark, "entry", entry, "durable-prefix replay passed, source unchanged",
                  [line for line in report.splitlines() if line.startswith(("Done.", "NO_DURABLE"))], flush=True)
        if args.advanced:
            shutil.copyfile(folder / "base", restored)
            subprocess.run([args.replay_log, "--log", folder / "log", "--end-mark", "periodic",
                            "--replay", restored], check=True)
            report = boot(args, folder, "restored", ADVANCED)
            for marker in ("TORN_HEADERS_REFUSED", "COMMITTED_CORRUPTION_REFUSED", "TAIL_RECOPIED"):
                if marker not in report:
                    raise RuntimeError("missing " + marker)
            if digest(folder / "source-disk") != source_hash:
                raise RuntimeError("source changed")
            print("advanced replay passed: both headers corrupt, committed data corrupt, stale tail; source unchanged",
                  flush=True)



if __name__ == "__main__":
    main()
