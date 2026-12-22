"""One real dense copy plus sparse high-offset tests. No physical media."""
import hashlib
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def exercise(binary, size):
    with tempfile.TemporaryDirectory(dir=".") as location:
        base = Path(location)
        source, output, journal = (base / name for name in ("source", "out", "map"))
        dense = size == 10**9
        start = 0 if dense else size - 8 * 1024**2
        with source.open("xb") as f:
            f.truncate(size)
            f.seek(start)
            remaining = size - start
            expected = hashlib.sha256()
            while remaining:
                n = min(remaining, 1024**2)
                block = hashlib.shake_256(str(remaining).encode()).digest(n)
                f.write(block)
                expected.update(block)
                remaining -= n
        source.chmod(0o400)
        before = source.stat()
        cmd = [binary, "image", source, output, "--map", journal,
               "--start", str(start), "--end", str(size), "--quiet"]
        for resume in (False, True):
            t = time.monotonic()
            subprocess.run(cmd + (["--resume"] if resume else []), check=True,
                           stdout=subprocess.PIPE)
            elapsed = time.monotonic() - t
            if (output.stat().st_size != size-start or digest(output) != expected.hexdigest()
                    or source.stat().st_mtime_ns != before.st_mtime_ns
                    or source.stat().st_size != size):
                raise ValueError("range mismatch or changed input")
            with source.open("rb") as f:
                f.seek(start)
                if hashlib.file_digest(f, "sha256").hexdigest() != expected.hexdigest():
                    raise ValueError("source range changed")
            print(f"logical={size} bytes_checked={size-start} resume={resume} seconds={elapsed:.3f}", flush=True)
        if not journal.read_bytes().startswith(b"# unearth image map v3\n"):
            raise ValueError("expected final v3 snapshot")


if __name__ == "__main__":
    for amount in (10**9, 128*10**9, 10**12, 4*10**12, 8*10**12):
        exercise(Path(sys.argv[1]).resolve(strict=True), amount)
