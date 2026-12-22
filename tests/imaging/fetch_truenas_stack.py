"""Fetch the pinned TrueNAS SCALE 25.10.2 storage stack, without installing it.

Checksums are from the official release's Packages.gz. The exact matches are
pinned here so changes at the remote URL cannot silently change the fixture.
"""
import argparse
import hashlib
from pathlib import Path
import subprocess
from urllib.parse import quote

BASE = "https://download.truenas.com/TrueNAS-SCALE-Goldeye/25.10.2/packages/"
PACKAGES = {
    "linux-image-truenas-production-amd64_6.12.33-production+truenas-1_amd64.deb":
        "1f2f7a435ed19e137ee113b434e07d367bbc9b5c0816a0946d235f9ae15d0d10",
    "openzfs-zfs-modules-6.12.33-production+truenas_2.3.4-2_amd64.deb":
        "0df08919357b1a96ad486a75d3fdb7562d454947719cb2b3820449a9760b6846",
    "openzfs-libzfs6_2.3.4-2_amd64.deb":
        "7b5efcfd86440e4ec489bd62f3869c4b46c27c5e62e25f6e9493f54babb4a0f1",
    "openzfs-libzpool6_2.3.4-2_amd64.deb":
        "f1d2eb7c6095f21f43f11cd7ccc6841102cd91fcb700049584987c9801db3fea",
    "openzfs-libnvpair3_2.3.4-2_amd64.deb":
        "91cff2a3a95e9065961782c6ad2d9f38f5d3c58157208a631d2867c2761fd5c0",
    "openzfs-libuutil3_2.3.4-2_amd64.deb":
        "9ee7ec5ade35a520ab553d4e8669af6e3b1536ebfadf654c99183bfc30cfde64",
    "openzfs-zfsutils_2.3.4-2_amd64.deb":
        "3c5b208e5bc93abbb1ba5cbd065f5056d0650716f6514fdadebd9c75cad2abe7",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new directory for verified packages")
    args = parser.parse_args()
    args.output.mkdir(mode=0o700)
    for name, sha in PACKAGES.items():
        path = args.output / name
        subprocess.run(["curl", "--fail", "--silent", "--show-error", "--location",
                        "--max-time", "180", "--max-filesize", "100000000",
                        BASE + quote(name) + "?download=1", "-o", path], check=True)
        with path.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != sha:
                raise RuntimeError("checksum mismatch: " + name)
        print(name, sha, flush=True)
    root = args.output / "root"
    root.mkdir()
    for name in PACKAGES:
        subprocess.run(["dpkg-deb", "-x", args.output / name, root], check=True)


if __name__ == "__main__":
    main()
