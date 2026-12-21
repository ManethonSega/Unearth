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
    superblock = read_at(image, 1024, 1024)
    compat, incompat, ro_compat = struct.unpack_from("<III", superblock, 0x5C)
    fs_seed = (struct.unpack_from("<I", superblock, 0x270)[0]
               if incompat & 0x2000 else crc32c(superblock[0x68:0x78]))
    root_stat = debugfs(image, "stat <2>")
    root_generation = int(re.search(r"Generation:\s+(\d+)", root_stat)[1])
    dir_seed = crc32c(struct.pack("<II", 2, root_generation), fs_seed)
    live_dir_crc, = struct.unpack_from("<I", kernel_directory, BLOCK_SIZE - 4)
    assert crc32c(kernel_directory[:-12], dir_seed) == live_dir_crc
    journal = verify_journal(
        journal_path.read_bytes(), inode_block, inode_offset, pre_inode,
        root_block, inode_number, dir_seed,
    )
    print("JOURNAL_FIXTURE " + json.dumps({
        **journal, "inode": inode_number, "inode_table_block": inode_block,
        "data_blocks": data_blocks, "original_sha256": digest(payload),
        "live_extent_entries": 0, "kernel_kept_name": False,
        "retained_name_control_directory_block": root_block,
        "ext_features": [compat, incompat, ro_compat, superblock[0x175]],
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
    # Model inode-number reuse leaving an unrelated name in directory slack.
    # Preserve the leaf checksum so that only filename provenance distinguishes
    # this stale entry from the committed name.
    conflict = base / "stale-name-conflict.dd"
    shutil.copyfile(retained_name, conflict)
    directory = bytearray(offline_directory)
    wrong_name = b"stale__.txt"
    assert len(wrong_name) == len(FILENAME.encode())
    directory[stale_name:stale_name + len(wrong_name)] = wrong_name
    struct.pack_into("<I", directory, BLOCK_SIZE - 4, crc32c(directory[:-12], dir_seed))
    with conflict.open("r+b") as output:
        output.seek(directory_offset)
        output.write(directory)
    return image, retained_name, conflict, payload, data_blocks, inode_number, journal


def crc32c(data, crc=0xFFFFFFFF):
    """Linux's running CRC32C convention, with no final XOR."""
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82F63B78 if crc & 1 else 0)
    return crc


def verify_journal(raw, inode_block, inode_offset, pre_inode, dir_block, inode_number, dir_seed):
    # This independent verifier covers the fixture's linear v3 journal.
    assert struct.unpack_from(">II", raw) == (JBD2_MAGIC, 4)
    size, length, first = struct.unpack_from(">III", raw, 0x0C)
    features = struct.unpack_from(">I", raw, 0x28)[0]
    assert size == BLOCK_SIZE and len(raw) >= length * size and features & 0x10
    j_super_crc, = struct.unpack_from(">I", raw, 0xFC)
    assert crc32c(raw[:0xFC] + bytes(4) + raw[0x100:1024]) == j_super_crc
    seed = crc32c(raw[0x30:0x40])

    def block(index):
        return raw[index * size:(index + 1) * size]

    directory_records = {}
    identity_records = set()
    extent_records = []
    for index in range(first, length):
        descriptor = block(index)
        magic, kind, sequence = struct.unpack_from(">III", descriptor)
        if (magic, kind) != (JBD2_MAGIC, 1):
            continue
        descriptor_crc = struct.unpack_from(">I", descriptor, size - 4)[0]
        assert crc32c(descriptor[:-4] + bytes(4), seed) == descriptor_crc
        position = 12
        data_index = index + 1
        matching_directory = None
        found_identity = False
        found_inode = False
        tags = []
        while position + 16 <= size - 4 and data_index < length:
            low, flags, high, checksum = struct.unpack_from(">IIII", descriptor, position)
            data = block(data_index)
            block_number = (high << 32) | low
            tags.append({
                "block": block_number, "flags": flags, "valid": crc32c(
                    data, crc32c(struct.pack(">I", sequence), seed)
                ) == checksum,
            })
            inode = data[inode_offset:inode_offset + len(pre_inode)]
            # Compare the live pre-deletion identity and extent root without
            # depending on mutable access timestamps or inode checksums.
            if (block_number == inode_block and not flags & 0x05
                    and inode[0:2] == pre_inode[0:2]
                    and inode[0x14:0x18] == bytes(4)
                    and inode[0x1A:0x1C] == pre_inode[0x1A:0x1C]
                    and inode[0x64:0x68] == pre_inode[0x64:0x68]):
                assert crc32c(data, crc32c(struct.pack(">I", sequence), seed)) == checksum
                found_identity = True
                found_inode = inode[4:8] == pre_inode[4:8] and inode[0x28:0x64] == pre_inode[0x28:0x64]
            if block_number == dir_block and not flags & 0x05 and has_name(data, inode_number):
                assert crc32c(data, crc32c(struct.pack(">I", sequence), seed)) == checksum
                assert crc32c(data[:-12], dir_seed) == struct.unpack_from("<I", data, size - 4)[0]
                matching_directory = data_index
            position += 16 + (0 if flags & 2 else 16)
            data_index += 1
            if flags & 8:
                break
        if not found_identity and matching_directory is None:
            continue
        for commit_index in range(data_index, length):
            commit = block(commit_index)
            header = struct.unpack_from(">III", commit)
            if header == (JBD2_MAGIC, 2, sequence):
                checksum = struct.unpack_from(">I", commit, 16)[0]
                assert crc32c(commit[:16] + bytes(4) + commit[20:], seed) == checksum
                assert all(tag["valid"] for tag in tags)
                if found_identity:
                    identity_records.add(sequence)
                if found_inode:
                    extent_records.append({"sequence": sequence, "descriptor": index, "commit": commit_index})
                if matching_directory is not None:
                    directory_records[sequence] = {
                        "sequence": sequence, "descriptor": index,
                        "directory_payload": matching_directory, "commit": commit_index, "tags": tags,
                    }
                break
            if header[0] == JBD2_MAGIC and header[2] != sequence:
                break
    matched = [record for seq, record in directory_records.items() if seq in identity_records]
    if not matched or not extent_records:
        raise ValueError(f"Missing committed history: {directory_records=}, {identity_records=}, {extent_records=}")
    return {
        "named_transactions": matched, "extent_transactions": extent_records,
        "directory_commits": sorted({record["commit"] for record in directory_records.values()}),
        "directory_payloads": sorted({record["directory_payload"] for record in directory_records.values()}),
        "journal_features": [features, raw[0x50]],
    }


def has_name(block, inode_number):
    position = 0
    name = FILENAME.encode()
    while position + 8 <= len(block):
        inode, length, name_len, filetype = struct.unpack_from("<IHBB", block, position)
        if length < 8 + name_len or position + length > len(block) or length % 4:
            return False
        if inode == inode_number and filetype == 1 and block[position + 8:position + 8 + name_len] == name:
            return True
        position += length
    return False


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
        kernel_image, retained_name, conflict, payload, data_blocks, inode, journal = make_fixture(base)
        changed = base / "overwritten.dd"
        allocated = base / "allocated.dd"
        no_journal = base / "no-journal.dd"
        uncommitted = base / "uncommitted.dd"
        corrupt_dir = base / "corrupt-dir.dd"
        reused_inode = base / "reused-inode.dd"
        for copy in (changed, allocated, no_journal, uncommitted, corrupt_dir, reused_inode):
            shutil.copyfile(kernel_image, copy)
        with changed.open("r+b") as output:
            for block in data_blocks:
                output.seek(block * BLOCK_SIZE)
                output.write(b"X" * BLOCK_SIZE)
        debugfs(allocated, f"setb {data_blocks[0]}", write=True)
        assert "marked in use" in debugfs(allocated, f"testb {data_blocks[0]}")
        journal_blocks = file_blocks(kernel_image, "<8>")
        with no_journal.open("r+b") as output:
            output.seek(journal_blocks[0] * BLOCK_SIZE)
            output.write(bytes(BLOCK_SIZE))
        with uncommitted.open("r+b") as output:
            for commit in journal["directory_commits"]:
                output.seek(journal_blocks[commit] * BLOCK_SIZE)
                output.write(bytes(BLOCK_SIZE))
        with corrupt_dir.open("r+b") as output:
            for directory_payload in journal["directory_payloads"]:
                output.seek(journal_blocks[directory_payload] * BLOCK_SIZE + 12)
                byte = output.read(1)[0]
                output.seek(-1, 1)
                output.write(bytes([byte ^ 1]))
        generation = int(re.search(r"Generation:\s+(\d+)", debugfs(kernel_image, f"stat <{inode}>"))[1])
        different = (generation + 1) & 0xFFFFFFFF
        debugfs(reused_inode, f"set_inode_field <{inode}> generation {different}", write=True)
        assert re.search(rf"Generation:\s+{different}\b", debugfs(reused_inode, f"stat <{inode}>"))

        truth = {FILENAME: digest(payload)}
        for path, case, comparison, status in (
            (kernel_image, "unmodified kernel deletion wiped directory entry", "exact", "unverified"),
            (retained_name, "retained directory entry control", "exact", "unverified"),
            (conflict, "committed filename outranks conflicting slack", "exact", "unverified"),
            (changed, "overwritten free extent", "different", "unverified"),
            (allocated, "currently allocated extent", "absent", "skipped"),
            (no_journal, "journal removed from test copy", "absent", None),
            (uncommitted, "directory transaction commit removed", "absent", None),
            (corrupt_dir, "journaled directory payload corrupted", "absent", None),
            (reused_inode, "live inode generation changed", "absent", None),
        ):
            path.chmod(0o444)
            assert_result(run_candidate(path, binary, case, truth,
                                        extra_args=("--export-unverified-ext4",)), comparison, status)
        for path, case in ((kernel_image, "intact free extent withheld by default"),
                           (changed, "overwritten free extent withheld by default")):
            assert_result(run_candidate(path, binary, case, truth), "absent", "unverified")
    print("JOURNAL_QUALIFICATION passed", flush=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
