"""Verify kernel-written ext4 history and check Unearth on disposable images."""

import json
from pathlib import Path
import re
import shutil
import struct
import sys
import tempfile

from qualify_unearth_candidate import cmd, digest, run_candidate


BLOCK_SIZE = 4096
JBD2_MAGIC = 0xC03B3998
FILENAME = "journal.txt"


def debugfs(image, command, write=False):
    return cmd(["debugfs", *(["-w"] if write else []), "-R", command, str(image)])


def file_blocks(image, path):
    return [int(number) for number in debugfs(image, f"blocks {path}").split()]


def read_at(image, offset, length):
    with image.open("rb") as source:
        source.seek(offset)
        data = source.read(length)
    if len(data) != length:
        raise ValueError(f"Short fixture read at {offset}")
    return data


def mount_operation(image, mountpoint, operation):
    # Runs on a disposable Linux runner. Only the newly generated regular image
    # is mounted, and the kernel writes its own journal before clean unmount.
    cmd([
        "sudo", "-n", "mount", "-t", "ext4",
        "-o", "loop,nodev,nosuid,noexec,data=ordered,journal_checksum",
        str(image), str(mountpoint),
    ])
    try:
        if not mountpoint.is_mount():
            raise ValueError("The disposable ext4 mount is missing")
        operation()
        cmd(["sudo", "-n", "sync", "-f", str(mountpoint)])
    finally:
        cmd(["sudo", "-n", "umount", str(mountpoint)])


def make_fixture(base):
    image = base / "journal.dd"
    with image.open("xb") as file:
        file.truncate(64 * 1024**2)
    cmd([
        "mkfs.ext4", "-q", "-F", "-b", str(BLOCK_SIZE),
        "-O", "64bit,metadata_csum,^fast_commit",
        "-E", "lazy_itable_init=0,lazy_journal_init=0,nodiscard", str(image),
    ])
    mountpoint = base / "mount"
    mountpoint.mkdir()
    payload = (b"known pre-deletion ext4 journal fixture\n" * 256)[:2 * BLOCK_SIZE]
    original = base / "original.bin"
    original.write_bytes(payload)

    def create_files():
        for name in ("anchor", FILENAME):
            cmd(["sudo", "-n", "install", "-m", "0644", str(original), str(mountpoint / name)])

    mount_operation(image, mountpoint, create_files)
    dump = base / "read-back.bin"
    debugfs(image, f"dump /{FILENAME} {dump}")
    assert dump.read_bytes() == payload
    location = debugfs(image, f"imap /{FILENAME}")
    match = re.search(r"Inode (\d+).*?block (\d+), offset (0x[0-9a-f]+)", location, re.S)
    if match is None:
        raise ValueError(f"Could not locate the pre-deletion inode: {location}")
    inode_number, inode_block = (int(value) for value in match.group(1, 2))
    inode_offset = int(match.group(3), 16)
    data_blocks = file_blocks(image, f"/{FILENAME}")
    assert len(data_blocks) == 2 and len(set(data_blocks)) == 2
    pre_inode = read_at(image, inode_block * BLOCK_SIZE + inode_offset, 128)
    assert struct.unpack_from("<H", pre_inode, 0x1A)[0] == 1
    assert struct.unpack_from("<I", pre_inode, 4)[0] == len(payload)
    root_block, = file_blocks(image, "/")
    offline_deleted = base / "offline-deleted.dd"
    shutil.copyfile(image, offline_deleted)
    debugfs(offline_deleted, f"rm /{FILENAME}", write=True)
    assert FILENAME not in debugfs(offline_deleted, "ls -l /")

    mount_operation(image, mountpoint, lambda: cmd([
        "sudo", "-n", "rm", "--", str(mountpoint / FILENAME),
    ]))
    assert FILENAME not in debugfs(image, "ls -l /")
    current = read_at(image, inode_block * BLOCK_SIZE + inode_offset, 128)
    assert struct.unpack_from("<H", current, 0x1A)[0] == 0
    assert struct.unpack_from("<I", current, 4)[0] == 0
    assert struct.unpack_from("<H", current, 0x2A)[0] == 0
    assert current[0x64:0x68] == pre_inode[0x64:0x68]
    for physical in data_blocks:
        assert "not in use" in debugfs(image, f"testb {physical}")

    assert file_blocks(image, "/") == [root_block]
    directory_offset = root_block * BLOCK_SIZE
    kernel_directory = read_at(image, directory_offset, BLOCK_SIZE)
    offline_directory = read_at(offline_deleted, directory_offset, BLOCK_SIZE)
    assert FILENAME.encode() not in kernel_directory
    stale_name = offline_directory.index(FILENAME.encode())
    assert struct.unpack_from("<I", offline_directory, stale_name - 8)[0] == inode_number

    journal_path = base / "kernel-journal.bin"
    debugfs(image, f"dump <8> {journal_path}")
    journal = verify_journal(journal_path.read_bytes(), inode_block, inode_offset, pre_inode)
    print("JOURNAL_FIXTURE " + json.dumps({
        **journal, "inode": inode_number, "inode_table_block": inode_block,
        "data_blocks": data_blocks, "original_sha256": digest(payload),
        "live_extent_entries": 0, "kernel_kept_name": False,
        "retained_name_control_directory_block": root_block,
    }, sort_keys=True), flush=True)
    # Build a paired control that models a filesystem that retains the name in
    # directory slack. Only the directory block comes from the offline deletion.
    # The deleted inode, surviving journal and allocation state are kernel-made.
    retained_name = base / "retained-name.dd"
    shutil.copyfile(image, retained_name)
    with retained_name.open("r+b") as output:
        output.seek(directory_offset)
        output.write(offline_directory)
    assert FILENAME not in debugfs(retained_name, "ls -l /")
    return image, retained_name, payload, data_blocks


def crc32c(data, crc=0xFFFFFFFF):
    """Linux's running CRC32C convention, with no final XOR."""
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82F63B78 if crc & 1 else 0)
    return crc


def verify_journal(raw, inode_block, inode_offset, pre_inode):
    # Verify a retained pre-deletion inode copy from the tagged payload of a
    # kernel transaction. This verifier covers the fixture's linear v3 journal.
    assert struct.unpack_from(">II", raw) == (JBD2_MAGIC, 4)
    size, length, first = struct.unpack_from(">III", raw, 0x0C)
    features = struct.unpack_from(">I", raw, 0x28)[0]
    assert size == BLOCK_SIZE and len(raw) >= length * size and features & 0x10
    seed = crc32c(raw[0x30:0x40])

    def block(index):
        return raw[index * size:(index + 1) * size]

    for index in range(first, length):
        descriptor = block(index)
        magic, kind, sequence = struct.unpack_from(">III", descriptor)
        if (magic, kind) != (JBD2_MAGIC, 1):
            continue
        descriptor_crc = struct.unpack_from(">I", descriptor, size - 4)[0]
        assert crc32c(descriptor[:-4] + bytes(4), seed) == descriptor_crc
        position = 12
        data_index = index + 1
        found_inode = False
        while position + 16 <= size - 4 and data_index < length:
            low, flags, high, checksum = struct.unpack_from(">IIII", descriptor, position)
            data = block(data_index)
            block_number = (high << 32) | low
            inode = data[inode_offset:inode_offset + len(pre_inode)]
            # Compare the live pre-deletion identity and extent root without
            # depending on mutable access timestamps or inode checksums.
            if (block_number == inode_block and not flags & 0x05
                    and inode[0:8] == pre_inode[0:8]
                    and inode[0x1A:0x1C] == pre_inode[0x1A:0x1C]
                    and inode[0x28:0x68] == pre_inode[0x28:0x68]):
                assert crc32c(data, crc32c(struct.pack(">I", sequence), seed)) == checksum
                found_inode = True
            position += 16 + (0 if flags & 2 else 16)
            data_index += 1
            if flags & 8:
                break
        if not found_inode:
            continue
        for commit_index in range(data_index, length):
            commit = block(commit_index)
            header = struct.unpack_from(">III", commit)
            if header == (JBD2_MAGIC, 2, sequence):
                checksum = struct.unpack_from(">I", commit, 16)[0]
                assert crc32c(commit[:16] + bytes(4) + commit[20:], seed) == checksum
                return {"sequence": sequence, "descriptor": index, "commit": commit_index}
            if header[0] == JBD2_MAGIC and header[2] != sequence:
                break
    raise ValueError("No matching committed pre-deletion inode in the kernel journal")


def assert_result(result, comparison, status):
    print("JOURNAL_CASE " + json.dumps(result, sort_keys=True), flush=True)
    assert result.get("returncode") == 0 and result["source_unchanged"]
    assert result["comparisons"] == {FILENAME: comparison}
    assert not result["unexpected_paths"]
    if status is None:
        assert not result["native_report"]
        return
    report, = result["native_report"]
    assert report["path"] == FILENAME and report["recovered"] is False
    assert report["status"] == status
    assert report["sha256"] == result["candidate_hashes"].get(FILENAME, "")


def main(binary):
    binary = Path(binary).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="unearth-journal-") as directory:
        base = Path(directory)
        base.chmod(0o755)
        kernel_image, image, payload, data_blocks = make_fixture(base)
        changed = base / "overwritten.dd"
        allocated = base / "allocated.dd"
        no_journal = base / "no-journal.dd"
        for copy in (changed, allocated, no_journal):
            shutil.copyfile(image, copy)
        with changed.open("r+b") as output:
            for block in data_blocks:
                output.seek(block * BLOCK_SIZE)
                output.write(b"X" * BLOCK_SIZE)
        debugfs(allocated, f"setb {data_blocks[0]}", write=True)
        assert "marked in use" in debugfs(allocated, f"testb {data_blocks[0]}")
        journal_first = file_blocks(image, "<8>")[0]
        with no_journal.open("r+b") as output:
            output.seek(journal_first * BLOCK_SIZE)
            output.write(bytes(BLOCK_SIZE))

        truth = {FILENAME: digest(payload)}
        for path, case, comparison, status in (
            (kernel_image, "kernel deletion wiped directory entry", "absent", None),
            (image, "retained directory entry and committed historical extent", "exact", "unverified"),
            (changed, "overwritten free extent", "different", "unverified"),
            (allocated, "currently allocated extent", "absent", "skipped"),
            (no_journal, "journal removed from test copy", "absent", "skipped"),
        ):
            path.chmod(0o444)
            assert_result(run_candidate(path, binary, case, truth), comparison, status)
    print("JOURNAL_QUALIFICATION passed", flush=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
