"""Exercise missing-map exports on independently generated ext4 disk images."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import socket
import struct
import subprocess
import tempfile
import time

from qualify_unearth_candidate import sha


NAME = "orchid.txt"
ORIGINAL = b"Field notes for orchid.txt\nPetals were white.\nEnd of orchid.txt\n"


def debugfs(image, command, *, write=False):
    return subprocess.run(
        ["debugfs", *(["-w"] if write else []), "-R", command, str(image)],
        check=True, capture_output=True, text=True, timeout=30,
    ).stdout


def fixture(directory, block_size, volume_mib, original):
    image = directory / "source.dd"
    with image.open("xb") as output:
        output.truncate(volume_mib * 1024**2)
    subprocess.run(
        ["mkfs.ext4", "-q", "-F", "-b", str(block_size), "-O", "64bit,metadata_csum",
         "-E", "lazy_itable_init=1,lazy_journal_init=1", str(image)],
        check=True, timeout=30,
    )
    payload = directory / "original.txt"
    payload.write_bytes(original)
    debugfs(image, f'write "{payload}" /{NAME}', write=True)
    before = debugfs(image, f"stat /{NAME}")
    inode = re.search(r"Inode: (\d+)", before)[1]
    block, = map(int, debugfs(image, f"blocks /{NAME}").split())
    dump = directory / "allocated.txt"
    debugfs(image, f'dump /{NAME} "{dump}"')
    assert dump.read_bytes() == original
    debugfs(image, f"rm /{NAME}", write=True)
    debugfs(image, f"set_inode_field <{inode}> size 0", write=True)
    debugfs(image, f"set_inode_field <{inode}> block[0] 0", write=True)
    after = debugfs(image, f"stat <{inode}>")
    assert re.search(r"Size:\s+0\b", after) and re.search(r"Links:\s+0\b", after)
    assert not debugfs(image, f"blocks <{inode}>").strip()
    assert NAME not in debugfs(image, "ls -l /")
    assert "not in use" in debugfs(image, f"testb {block}")
    with image.open("rb") as source:
        source.seek(block * block_size)
        assert source.read(len(original)) == original
    return image, block


def write_block(image, block, block_size, data):
    assert len(data) <= block_size
    with image.open("r+b") as output:
        output.seek(block * block_size)
        output.write(data.ljust(block_size, b"\0"))


def compare(binary, image, root, label, reference, *, broker=False):
    out, report = root / label, root / (label + ".json")
    argv = [str(binary), "undelete", str(image), "--offset", "0", "--output", str(out),
            "--report", str(report), "--correlate-missing-text"]
    if reference:
        argv.extend(["--correlation-reference", reference])
    started = time.monotonic()
    calls = transferred = 0
    if broker:
        argv[2] = "broker"
        argv.extend(["--broker-size", str(image.stat().st_size)])
        parent, child = socket.socketpair()
        with parent, child, parent.makefile("rb") as requests, image.open("rb") as source:
            parent.settimeout(30)
            with subprocess.Popen(argv, stdin=child, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE) as process:
                child.close()
                try:
                    while header := requests.read(16):
                        assert len(header) == 16
                        offset, size = struct.unpack("=QQ", header)
                        assert 0 < size <= 1024**2 and offset + size <= image.stat().st_size
                        source.seek(offset)
                        data = source.read(size)
                        assert len(data) == size
                        parent.sendall(data)
                        calls += 1
                        transferred += size
                    assert process.wait(timeout=30) == 0, process.stderr.read().decode()
                except BaseException:
                    process.kill()
                    raise
    else:
        subprocess.run(argv, check=True, capture_output=True, timeout=30)
    seconds = time.monotonic() - started
    rows = json.loads(report.read_text())
    matches = [row for row in rows if row.get("method") == "content-correlated"]
    assert len(matches) <= 1, rows
    result = {"size": None, "name": None, "digest": None, "seconds": round(seconds, 4),
              "broker_calls": calls, "broker_bytes": transferred}
    files = [path for path in out.rglob("*") if path.is_file()]
    if matches:
        match, = matches
        file, = files
        assert match["status"] == "unverified" and match["recovered"] is False
        assert file.stat().st_size == match["size"] and sha(file) == match["sha256"]
        result.update(size=match["size"], name=match["path"], digest=match["sha256"])
    else:
        assert not files, rows
        assert any(row["path"] == NAME and row["status"] == "skipped" for row in rows), rows
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=lambda value: Path(value).resolve(strict=True))
    parser.add_argument("--baseline", type=lambda value: Path(value).resolve(strict=True))
    parser.add_argument("--baseline-only", action="store_true", help="measure the pre-fix executable")
    args = parser.parse_args()
    cases = [
        ("clean-1k", 1024, ORIGINAL, "clean", True, False),
        ("clean-4k", 4096, ORIGINAL, "clean", True, False),
        ("unrelated-name-mentions", 1024, ORIGINAL, "mentions", False, False),
        ("changed-same-size", 4096, ORIGINAL, "changed", False, False),
        ("stale-bytes-after-eof", 4096, ORIGINAL, "tail", True, False),
        ("trailing-zero-bytes-in-original", 1024, ORIGINAL + b"\0" * 7, "clean", True, False),
        ("duplicate-exact-block", 1024, ORIGINAL, "duplicate", False, False),
        ("allocated-exact-block", 4096, ORIGINAL, "allocated", False, False),
        ("no-independent-reference", 1024, ORIGINAL, "no-ref", False, False),
        ("sparse-block-groups", 1024, ORIGINAL, "clean", True, True),
    ]
    with tempfile.TemporaryDirectory(prefix="unearth-content-correlation-") as temp:
        base = Path(temp)
        for name, block_size, original, alteration, accepted, broker in cases:
            directory = base / name
            directory.mkdir()
            image, block = fixture(directory, block_size, 192 if broker else 24, original)
            if alteration == "mentions":
                write_block(image, block, block_size,
                            b"Backup inventory: orchid.txt\nListed orchid.txt in the index.\n")
            elif alteration == "changed":
                write_block(image, block, block_size, original.replace(b"white", b"black"))
            elif alteration == "tail":
                write_block(image, block, block_size, original + b"stale bytes")
            elif alteration == "duplicate":
                assert "not in use" in debugfs(image, f"testb {block + 1}")
                write_block(image, block + 1, block_size, original)
            elif alteration == "allocated":
                debugfs(image, f"setb {block}", write=True)
                assert "marked in use" in debugfs(image, f"testb {block}")
            image.chmod(0o400)
            before = sha(image)
            expected = hashlib.sha256(original).hexdigest()
            reference = f"{NAME}:{len(original)}:{expected}" if alteration != "no-ref" else None
            old = args.binary if args.baseline_only else args.baseline
            prior = compare(old, image, directory, "baseline", None, broker=broker) if old else None
            checked = None
            if not args.baseline_only:
                checked = compare(args.binary, image, directory, "candidate", reference, broker=broker)
                expected_match = (NAME, len(original), expected) if accepted else (None, None, None)
                assert (checked["name"], checked["size"], checked["digest"]) == expected_match, checked
                if broker and prior:
                    assert checked["broker_bytes"] < prior["broker_bytes"], (prior, checked)
            assert sha(image) == before
            print("CORRELATION_CASE", json.dumps({"case": name, "block_size": block_size,
                  "expected_size": len(original) if accepted else None, "baseline": prior,
                  "candidate": checked, "source_unchanged": True}), flush=True)


if __name__ == "__main__":
    main()
