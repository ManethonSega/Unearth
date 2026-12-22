"""Generate private full-appliance VM fixtures and check the lab host.

Preparation does not install TrueNAS, start a VM, or access physical media.
The ISO digest is pinned to the official TrueNAS SCALE 25.10.2 manifest.
"""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import sys

MIB = 1024**2
GIB = 1024**3
MEMBER = 4*10**12
SOURCE_SIZE = 96*MIB
ISO_SHA256 = "84408c5c7578c08eaf61ca4a83bde99ee781c4ea31a1ee9a0c7e54265e94e733"
WWN = 0x5000123456789abc


def digest(path):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError(f"not a generated regular file: {path}")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def prepare(folder):
    folder.mkdir(mode=0o700, parents=False, exist_ok=False)
    source = folder/"source.raw"
    with source.open("xb") as f:
        f.truncate(SOURCE_SIZE)
        for offset in (0, 64*MIB, SOURCE_SIZE-4096):
            f.seek(offset)
            f.write(hashlib.shake_256(str(offset).encode()).digest(4096))
    source.chmod(0o400)
    members = []
    for index in range(1, 12):
        name = f"member{index:02}.raw"
        path = folder/name
        with path.open("xb") as f:
            f.truncate(MEMBER)
        if path.stat().st_blocks * 512 > MIB:
            raise RuntimeError("host does not supply sparse virtual member files")
        members.append({"path": name, "bytes": MEMBER,
                        "wwn": f"0x{WWN+index:016x}", "serial": f"UE-K-{index:02}"})
    with (folder/"boot.raw").open("xb") as f:
        f.truncate(32*GIB)
    manifest = {"release": "TrueNAS SCALE 25.10.2", "iso_sha256": ISO_SHA256,
                "source": {"path": source.name, "bytes": SOURCE_SIZE, "sha256": digest(source),
                           "wwn": f"0x{WWN:016x}", "serial": "UE-K-00"},
                "members": members, "boot": {"path": "boot.raw", "bytes": 32*GIB}}
    (folder/"manifest.json").write_text(json.dumps(manifest, indent=2)+"\n")
    print(json.dumps(manifest, indent=2), flush=True)


def verify_source(folder):
    manifest = json.loads((folder/"manifest.json").read_text())
    source = folder/"source.raw"
    if source.stat().st_size != SOURCE_SIZE or digest(source) != manifest["source"]["sha256"]:
        raise RuntimeError("source fixture changed")
    print("PASS entire generated source SHA-256 unchanged")


def check_host(path, iso=None):
    info = dict(line.split(":", 1) for line in Path("/proc/meminfo").read_text().splitlines())
    available = int(info["MemAvailable"].split()[0])*1024
    free = shutil.disk_usage(path).free
    kvm = os.access("/dev/kvm", os.R_OK | os.W_OK)
    reasons = []
    if available < 10*GIB:
        reasons.append("less than 10 GiB available for 8 GiB guest and host headroom")
    if free < 28*GIB:
        reasons.append("less than 28 GiB free for installation, ISO and lab filesystem")
    if not kvm:
        reasons.append("KVM unavailable for this bounded full-appliance procedure")
    if iso is None:
        reasons.append("verified installation ISO not supplied")
    elif digest(iso) != ISO_SHA256:
        reasons.append("installation ISO does not match pinned official SHA-256")
    print(json.dumps({"available_ram_bytes": available, "free_disk_bytes": free, "kvm": kvm,
                      "blocked": reasons}, indent=2))
    return not reasons


def commands(folder, iso):
    """Emit only argument arrays; no process launch or host storage access."""
    folder = folder.resolve(strict=True)
    iso = iso.resolve(strict=True)
    if not stat.S_ISREG(iso.stat().st_mode):
        raise ValueError("ISO must be a regular file")
    manifest = json.loads((folder/"manifest.json").read_text())
    with contextlib.redirect_stdout(sys.stderr):
        verify_source(folder)
    names = ["boot.raw", "source.raw"] + [f"member{i:02}.raw" for i in range(1, 12)]
    sizes = [32*GIB, SOURCE_SIZE] + [MEMBER]*11
    for name, size in zip(names, sizes, strict=True):
        info = (folder/name).lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size != size:
            raise ValueError(f"not an independent generated fixture: {name}")
    # Restrict QEMU option values: no comma or newline, and don't permit
    # alternate protocol syntax as a filename.
    for path in [folder, iso]:
        if any(c in str(path) for c in ",\n\r"):
            raise ValueError("unsupported QEMU path")
    base = ["qemu-system-x86_64", "-machine", "q35", "-enable-kvm",
            "-m", "8192", "-smp", "4", "-display", "none",
            "-vnc", "127.0.0.1:1", "-monitor", "none",
            "-drive", f"file={folder/'boot.raw'},format=raw,if=virtio,cache=writeback"]
    install = base + ["-nic", "none", "-boot", "order=d",
                      "-drive", f"file={iso},media=cdrom,readonly=on,format=raw"]
    # No external guest network: only the host's loopback can reach the
    # test-only web, SSH and SMB endpoints. No physical device passthrough.
    appliance = base + ["-boot", "order=c",
                       "-nic", "user,model=virtio-net-pci,restrict=on,"
                       "hostfwd=tcp:127.0.0.1:8080-:80,"
                       "hostfwd=tcp:127.0.0.1:8443-:443,"
                       "hostfwd=tcp:127.0.0.1:2222-:22,"
                       "hostfwd=tcp:127.0.0.1:1445-:445",
                       "-device", "virtio-scsi-pci,id=scsi"]
    for index, name in enumerate(names[1:]):
        appliance += ["-drive", f"file={folder/name},format=raw,if=none,id=d{index},"
                      f"readonly={'on' if index == 0 else 'off'},cache=writeback",
                      "-device", f"scsi-hd,bus=scsi.0,drive=d{index},scsi-id={index},"
                      f"wwn=0x{WWN+index:016x},serial=UE-K-{index:02}"]
    if manifest["iso_sha256"] != ISO_SHA256:
        raise ValueError("wrong release manifest")
    return {"install": install, "appliance": appliance}


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="action", required=True)
    for action in ("prepare", "verify-source", "check-host", "commands"):
        parser = sub.add_parser(action)
        parser.add_argument("directory", type=Path)
        if action in ("check-host", "commands"):
            parser.add_argument("--iso", type=Path, required=action == "commands")
    args = p.parse_args()
    if args.action == "prepare":
        prepare(args.directory)
    elif args.action == "verify-source":
        verify_source(args.directory)
    elif args.action == "check-host":
        raise SystemExit(0 if check_host(args.directory, args.iso) else 2)
    else:
        with contextlib.redirect_stdout(sys.stderr):
            if not check_host(args.directory, args.iso):
                raise SystemExit(2)
        print(json.dumps(commands(args.directory, args.iso), indent=2))
