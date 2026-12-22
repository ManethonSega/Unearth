"""One-shot full-span virtual image benchmark; 4 TB requires a long-running lab.

The default 2 GiB is a bounded qualification of this procedure, not 4 TB.
Sparse source content is deterministic, including nonzero pages at each
64 MiB boundary. Both complete streams are independently hashed, including
holes. No physical devices or network access.
"""
import argparse
import hashlib
import json
from pathlib import Path
import resource
import subprocess
import tempfile
import time

MIB = 1024**2
SPAN = 64*MIB
FULL = 4*10**12


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def phase(name, **details):
    # Keep durable service logs useful even when an individual phase takes hours.
    print(json.dumps({"phase": name, **details}), flush=True)


def verify_checkpoint(checkpoint, size):
    text = checkpoint.read_bytes().decode("ascii")
    lines = text.splitlines()
    if not lines or lines[0] != "# unearth image map v3":
        raise RuntimeError("completed image must have a V3 checkpoint")
    body, separator, checksum = text.rpartition("checksum ")
    if not separator or checksum != hashlib.sha256(body.encode()).hexdigest()+"\n":
        raise RuntimeError("checkpoint checksum mismatch")
    expected_spans = (size + SPAN - 1)//SPAN
    hashes = [line[5:] for line in lines if line.startswith("hash ")]
    if (any([line for line in lines if line.startswith(key+" ")] != [expected]
            for key, expected in (("start", "start 0"), ("end", f"end {size}"),
                                  ("pos", f"pos {size}")))
            or len(hashes) != expected_spans
            or any(len(h) != 64 or any(c not in "0123456789abcdef" for c in h) for h in hashes)
            or any(line.startswith(("bad ", "pending ")) for line in lines)):
        raise RuntimeError("checkpoint does not cover the full readable range")
    return expected_spans


def exercise(binary, size, parent, dense=False):
    with tempfile.TemporaryDirectory(prefix="ue-k-scale-", dir=parent) as tmp:
        source, image, checkpoint = (Path(tmp)/name for name in ("source", "image", "map"))
        phase("creating_source", logical_bytes=size, dense=dense)
        with source.open("xb") as f:
            f.truncate(size)
            if dense:
                for start in range(0, size, MIB):
                    f.write(hashlib.shake_256(str(start).encode()).digest(min(MIB, size-start)))
            else:
                for start in range(0, size, SPAN):
                    f.seek(start)
                    f.write(hashlib.shake_256(str(start).encode()).digest(min(4096, size-start)))
                f.seek(size-4096)
                f.write(hashlib.shake_256(b"last page").digest(4096))
        source.chmod(0o400)
        before = source.stat()
        phase("hashing_source_before", logical_bytes=size, allocated_bytes=before.st_blocks*512)
        expected = digest(source)
        phase("source_digest_computed", sha256=expected)
        cmd = [binary, "image", source, image, "--map", checkpoint, "--quiet"]
        for resume in (False, True):
            phase("resuming" if resume else "acquiring", logical_bytes=size)
            begun = time.monotonic()
            subprocess.run(cmd + (["--resume"] if resume else []), check=True)
            elapsed = time.monotonic()-begun
            phase("hashing_image", resume=resume, logical_bytes=size)
            if image.stat().st_size != size or digest(image) != expected:
                raise RuntimeError("full logical image mismatch")
            spans = verify_checkpoint(checkpoint, size)
            stats = {"logical_bytes": size, "dense": dense, "resume": resume, "seconds": round(elapsed, 2),
                     "logical_mib_s": round(size/MIB/elapsed, 2),
                     "peak_child_rss_kib": resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
                     "allocated_output_bytes": image.stat().st_blocks*512,
                     "map_bytes": checkpoint.stat().st_size, "v3_spans": spans, "sha256": expected}
            print(json.dumps(stats), flush=True)
        after = source.stat()
        phase("hashing_source_after", logical_bytes=size)
        if (after.st_size, after.st_mtime_ns, after.st_ctime_ns) != (
                before.st_size, before.st_mtime_ns, before.st_ctime_ns) or digest(source) != expected:
            raise RuntimeError("source changed")
        print("PASS complete logical copy and resume; source unchanged", flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, required=True)
    p.add_argument("--work-dir", type=Path, default=Path("."))
    p.add_argument("--full-4tb", action="store_true", help="explicitly opt in to multi-hour full traversal")
    p.add_argument("--dense", action="store_true", help="non-sparse 2 GiB source and output")
    args = p.parse_args()
    if args.dense and args.full_4tb:
        p.error("dense multi-terabyte copying is not supported by this bounded lab")
    exercise(args.binary.resolve(strict=True), FULL if args.full_4tb else 2048*MIB,
             args.work_dir.resolve(strict=True), args.dense)
