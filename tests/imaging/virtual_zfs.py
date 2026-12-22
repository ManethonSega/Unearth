"""Private 11-member RAIDZ2 guest using TrueNAS 25.10.2 kernel/OpenZFS packages.

This is storage-stack qualification, not an installed TrueNAS appliance test.
Only newly generated regular files are passed to QEMU. No network or passthrough.
"""
import argparse
import hashlib
from pathlib import Path
import subprocess
import tempfile
import time
from virtual_power import guest_files, digest, MIB
from power_replay import copy_tool

MODULES = ("crc16", "crc32c_generic", "jbd2", "mbcache", "ext4", "spl", "zfs")
INIT = """#!/bin/sh
export PATH=/bin:/sbin:/usr/sbin
/bin/busybox --install -s /bin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev
fail() { echo TEST_FAILED; poweroff -f; }
for m in scsi_common scsi_mod sd_mod virtio_scsi virtio_blk crc16 crc32c_generic jbd2 mbcache ext4 spl zfs; do
    insmod /$m.ko || fail
done
mkdir -p /etc/zfs /run /var/run /mnt/quota
ln -s /proc/mounts /etc/mtab
find_disk() {
    for sys in /sys/block/sd*; do
        if test "$(cat "$sys/device/wwid" 2>/dev/null)" = "naa.$1"; then
            echo "/dev/${sys##*/}"
            return 0
        fi
    done
    return 1
}
for i in $(seq 1 30); do source=$(find_disk 5000123456789abc) && break; sleep 1; done
test -b "$source" || fail

uname -r
zfs version || fail
run() { /unearth image "$source" /disk/image --map /disk/map --guarded-device --quiet "$@"; }
check_image() {
    test "$(stat -c %s /disk/image)" = 100663296 || fail
    test "$(sha256sum /disk/image | cut -d ' ' -f1)" = @SOURCE_SHA@ || fail
}
refuse() {
    before=$(sha256sum /disk/image /disk/map) || fail
    if run --resume >/tmp/refuse 2>&1; then fail; fi
    cat /tmp/refuse
    grep -q 'ZFS pool is not healthy' /tmp/refuse || fail
    test "$before" = "$(sha256sum /disk/image /disk/map)" || fail
}
"""
CREATE_POOL = """
test "$(cat /sys/block/${source##*/}/ro)" = 1 || fail
members=""
for i in $(seq 1 11); do
    id=$(printf '%016x' $((0x5000123456789abc+i)))
    for attempt in $(seq 1 30); do member=$(find_disk "$id") && break; sleep 1; done
    test -b "$member" || fail
    test "$(cat /sys/block/${member##*/}/ro)" = 0 || fail
    members="$members $member"
done
zpool create -f -o cachefile=none -o ashift=12 -O mountpoint=/disk -O compression=off -O sync=standard ue raidz2 $members || fail
zpool status -P -L ue || fail
zfs get -H -p -o property,value guid,sync,readonly ue || fail
zfs set sync=disabled ue || fail
if run >/tmp/refuse 2>&1; then fail; fi
cat /tmp/refuse
grep -q 'honor synchronous writes' /tmp/refuse || fail
test ! -e /disk/image && test ! -e /disk/map || fail
zfs set sync=standard ue || fail
zfs set readonly=on ue || fail
if run >/tmp/refuse 2>&1; then fail; fi
cat /tmp/refuse
grep -q 'ZFS dataset must be writable' /tmp/refuse || fail
test ! -e /disk/image && test ! -e /disk/map || fail
zfs set readonly=off ue || fail
zfs create -o mountpoint=none ue/aux || fail
"""
CREATE = CREATE_POOL + """
# Record the original anonymous device ID and make that note durable.
stat -c %d /disk >/disk/old-dev || fail
sync
run &
pid=$!
while kill -0 "$pid" 2>/dev/null; do
    if test -f /disk/map && dd if=/disk/map bs=4096 skip=1 count=1 2>/dev/null | grep -q '^unearth-journal-1 1 '; then
        kill -STOP "$pid" || fail
        echo CUT_NOW
        while :; do sleep 1; done
    fi
done
fail
"""
RESUME = """
zpool import -f -d /dev ue || fail
zpool status -P -L ue || fail
olddev=$(cat /disk/old-dev) || fail
zfs unmount ue || fail
zfs set mountpoint=/aux ue/aux || fail
zfs mount ue || fail
newdev=$(stat -c %d /disk) || fail
echo "ZFS mount device: $olddev -> $newdev"
test "$olddev" != "$newdev" || fail
run --resume || fail
check_image
grep -q '^pos 100663296$' /disk/map || fail
echo RESUME_VERIFIED
zfs create -o mountpoint=/mnt/quota -o quota=16M ue/quota || fail
if /unearth image "$source" /mnt/quota/image --map /mnt/quota/map --guarded-device --no-sparse --quiet >/tmp/quota-error 2>&1; then fail; fi
cat /tmp/quota-error
grep -q 'Disk quota exceeded' /tmp/quota-error || fail
echo QUOTA_REFUSAL
zfs destroy ue/quota || fail
member1=$(find_disk 5000123456789abd) || fail
member2=$(find_disk 5000123456789abe) || fail
before=$(sha256sum /disk/image /disk/map) || fail
if /unearth image "$member1" /disk/member.img --map /disk/member.map --guarded-device --quiet; then fail; fi
test ! -e /disk/member.img && test ! -e /disk/member.map || fail
test "$before" = "$(sha256sum /disk/image /disk/map)" || fail
echo POOL_MEMBER_REFUSED
zpool offline ue "$member1" || fail
check_image
refuse
echo ONE_MEMBER_OFFLINE
zpool offline ue "$member2" || fail
check_image
refuse
echo TWO_MEMBERS_OFFLINE
zpool online ue "$member1" || fail
zpool online ue "$member2" || fail
zpool scrub -w ue || fail
zpool status -P -L ue || fail
check_image
echo SCRUB_VERIFIED
zpool export ue || fail
echo TEST_PASSED
poweroff -f
"""
ADVANCED = """
run || fail
check_image
replacement=$(find_disk 5000123456789ac8) || fail
member1=$(find_disk 5000123456789abd) || fail
# Replace a failed virtual member with an independent, newly generated disk.
zpool offline ue "$member1" || fail
refuse
zpool replace -w ue "$member1" "$replacement" || fail
zpool status -P -L ue || fail
test "$(zpool list -H -o health ue)" = ONLINE || fail
zpool status -P -L ue | grep -q "$replacement" || fail
check_image
echo RESILVER_VERIFIED
run --resume || fail
check_image
# With one device reporting checksum failures, the redundant pool must
# retain readable data. zinject is an error model, not physical bit rot.
zinject -d "$replacement" -e corrupt -T read -f 100 ue || fail
zpool scrub -w ue || fail
zpool status -P -L ue || fail
zpool status -P -L ue | awk -v dev="$replacement" '$1==dev && $5+0>0 {found=1} END {exit !found}' || fail
check_image
before=$(sha256sum /disk/image /disk/map) || fail
if run --resume; then fail; fi
test "$before" = "$(sha256sum /disk/image /disk/map)" || fail
echo CHECKSUM_FAULT_REFUSED
zinject -c all || fail
# Injection can leave parity damage that is repaired by the next scrub.
# Do not clear the counters until a subsequent scrub reports zero repairs,
# no data errors and the independent image hash is still exact.
clean=0
for attempt in 1 2 3; do
    zpool scrub -w ue || fail
    status=$(zpool status -P -L ue) || fail
    echo "$status"
    check_image
    if echo "$status" | grep -q 'scrub repaired 0B.*with 0 errors' &&
       echo "$status" | grep -q 'errors: No known data errors'; then
        clean=1
        break
    fi
done
test "$clean" = 1 || fail
zpool clear ue || fail
zpool status -P -L ue || fail
run --resume || fail
check_image
echo CLEAN_POOL_RESUME_VERIFIED
zpool export ue || fail
echo TEST_PASSED
poweroff -f
"""

MISSING = """
zpool import -d /dev
if zpool import -f -d /dev ue; then fail; fi
test ! -e /disk/image || fail
echo THREE_MEMBERS_MISSING_REFUSED
echo TEST_PASSED
poweroff -f
"""


def boot(args, folder, script, missing=0, extra=0):
    guest = folder / "guest"
    init = guest / "init"
    init.write_text((INIT + f"for i in $(seq 1 30); do test $(ls /sys/block | grep -c '^sd') -eq {12-missing+extra} && break; sleep 1; done\n" + script).replace("@SOURCE_SHA@", digest(folder / "source")))
    init.chmod(0o755)
    paths = sorted(str(p.relative_to(guest)) for p in guest.rglob("*"))
    with (folder / "initrd").open("wb") as stream:
        subprocess.run(["cpio", "-o", "-H", "newc", "--quiet"], cwd=guest, check=True,
                       input=("\n".join(paths)+"\n").encode(), stdout=stream)
    cmd = ["qemu-system-x86_64", "-m", "2048", "-smp", "2", "-nodefaults", "-no-reboot",
           "-display", "none", "-serial", "stdio", "-kernel", str(args.kernel),
           "-initrd", "initrd", "-append", "console=ttyS0 quiet panic=-1 zfs.zfs_arc_max=268435456",
           "-device", "virtio-scsi-pci,id=scsi"]
    if args.bios:
        cmd += ["-bios", str(args.bios)]
    if args.firmware:
        cmd += ["-L", str(args.firmware)]
    for i in range(12-missing+extra):
        name = "source" if i == 0 else f"member{i}"
        cmd += ["-drive", f"file={name},format=raw,if=none,id=d{i},readonly={'on' if i==0 else 'off'},cache=writeback",
                "-device", f"scsi-hd,bus=scsi.0,drive=d{i},scsi-id={i},wwn=0x{0x5000123456789abc+i:016x},serial=UE-{89001+i}"]
    log = folder / "serial"
    cut = False
    # Serial goes to a file so the deadline also covers a hung guest.
    with log.open("w") as stream, subprocess.Popen(cmd, cwd=folder, stdin=subprocess.DEVNULL,
                                                   stdout=stream, stderr=subprocess.STDOUT) as proc:
        deadline = time.monotonic() + 240
        try:
            while proc.poll() is None and time.monotonic() < deadline:
                if "CUT_NOW" in log.read_text(errors="replace"):
                    proc.kill()
                    cut = True
                    break
                time.sleep(0.05)
            if proc.poll() is None:
                proc.kill()
            rc = proc.wait()
        finally:
            if proc.poll() is None:
                proc.kill()
    report = log.read_text(errors="replace")
    print(report, flush=True)
    if script == CREATE:
        if not cut or rc != -9:
            raise RuntimeError("no periodic checkpoint before power cut")
    elif rc or "TEST_PASSED" not in report or "TEST_FAILED" in report:
        raise RuntimeError("ZFS guest failed")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "kernel", "modules", "busybox", "zfs-root", "bios", "firmware"):
        parser.add_argument("--"+key, type=Path, required=key not in ("bios", "firmware"))
    parser.add_argument("--member-bytes", type=int, choices=(512*MIB, 4*10**12),
                        default=4*10**12, help="sparse capacity of each of the 11 virtual data disks")
    parser.add_argument("--advanced", action="store_true", help="focused replacement/resilver and corruption controls instead of F-J replay")
    args = parser.parse_args()
    for key, path in vars(args).items():
        if isinstance(path, Path):
            setattr(args, key, path.resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="ue-zfs-", dir=".") as location:
        folder = Path(location).resolve()
        guest = folder / "guest"
        guest_files(args, guest, MODULES)
        (guest / "sbin").mkdir()
        for tool in ("zpool", "zfs", "mount.zfs", *(("zinject",) if args.advanced else ())):
            copy_tool(args.zfs_root / "sbin" / tool, "sbin/"+tool, guest)
        with (folder / "source").open("xb") as f:
            f.truncate(96*MIB)
            for i in [0, 64*MIB, 96*MIB-4096]:
                f.seek(i)
                f.write(hashlib.shake_256(str(i).encode()).digest(4096))
        original = digest(folder / "source")
        for i in range(1, 12):
            with (folder / f"member{i}").open("xb") as f:
                f.truncate(args.member_bytes)
            member = folder / f"member{i}"
            if member.stat().st_blocks * 512 > MIB:
                raise RuntimeError("virtual member is not sparse")
        print(f"11 generated virtual members of {args.member_bytes} bytes each", flush=True)
        if args.advanced:
            with (folder / "member12").open("xb") as f:
                f.truncate(args.member_bytes)
            # Reuse the pool creation and pre-write controls, then acquire and
            # test replacement in this guest. No need to rerun F-J boots.
            report = boot(args, folder, CREATE_POOL + ADVANCED, extra=1)
            for marker in ("RESILVER_VERIFIED", "CHECKSUM_FAULT_REFUSED", "CLEAN_POOL_RESUME_VERIFIED"):
                if marker not in report:
                    raise RuntimeError("missing " + marker)
        else:
            boot(args, folder, CREATE)
            if digest(folder / "source") != original:
                raise RuntimeError("source changed")
            report = boot(args, folder, RESUME)
            for marker in ("RESUME_VERIFIED", "QUOTA_REFUSAL", "POOL_MEMBER_REFUSED", "ONE_MEMBER_OFFLINE", "TWO_MEMBERS_OFFLINE", "SCRUB_VERIFIED"):
                if marker not in report:
                    raise RuntimeError("missing " + marker)
            boot(args, folder, MISSING, missing=3)
        if digest(folder / "source") != original:
            raise RuntimeError("source changed")
        print("11-member RAIDZ2 storage-stack qualification passed; source unchanged", flush=True)


if __name__ == "__main__":
    main()
