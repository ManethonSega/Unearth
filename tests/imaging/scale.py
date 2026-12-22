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


def four_tb_ranges(binary):
    """High offsets, real periodic commits and stale-tail cleanup."""
    import signal
    size = 4 * 10**12
    mib = 1024**2
    length = 192*mib
    with tempfile.TemporaryDirectory(dir=".") as location:
        base = Path(location)
        source = base / "source"
        starts = (0, 2**41 - 64*mib, size - length)
        with source.open("xb") as f:
            f.truncate(size)
            for start in starts:
                for offset in range(0, length, mib):
                    f.seek(start + offset)
                    f.write(hashlib.shake_256(str(start + offset).encode()).digest(4096))
        source.chmod(0o400)
        before = source.stat()
        for index, start in enumerate(starts):
            output, journal = base / f"out{index}", base / f"map{index}"
            cmd = [binary, "image", source, output, "--map", journal,
                   "--start", str(start), "--end", str(start + length), "--quiet"]
            with subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE) as proc:
                deadline = time.monotonic() + 60
                while proc.poll() is None and time.monotonic() < deadline:
                    if journal.exists():
                        with journal.open("rb") as f:
                            f.seek(4096)
                            if f.read(32).startswith(b"unearth-journal-1 1 "):
                                proc.send_signal(signal.SIGSTOP)
                                break
                    time.sleep(0.001)
                if proc.poll() is not None or time.monotonic() >= deadline:
                    proc.kill() if proc.poll() is None else None
                    raise RuntimeError("missed durable checkpoint")
                proc.kill()
                if proc.wait(timeout=10) != -signal.SIGKILL:
                    raise RuntimeError("expected abrupt termination")
            # Deliberately dirty a hole beyond the committed first span.
            with output.open("r+b") as f:
                f.seek(64*mib + 8192)
                f.write(b"stale uncommitted tail")
            with source.open("rb") as f:
                f.seek(start)
                expected = hashlib.sha256(f.read(length)).hexdigest()
            subprocess.run(cmd + ["--resume"], check=True, stdout=subprocess.PIPE)
            if output.stat().st_size != length or digest(output) != expected:
                raise RuntimeError("resume failed byte comparison")
            with output.open("r+b") as f:
                f.seek(3)
                f.write(b"tamper")
            hashes = digest(output), digest(journal)
            result = subprocess.run(cmd + ["--resume"], capture_output=True)
            if result.returncode == 0 or hashes != (digest(output), digest(journal)):
                raise RuntimeError("committed tamper accepted or files changed")
            with source.open("rb") as f:
                f.seek(start)
                if hashlib.sha256(f.read(length)).hexdigest() != expected:
                    raise RuntimeError("source changed")
            print(f"4 TB offset={start} checked={length} abrupt-resume and tamper refusal passed", flush=True)
        after = source.stat()
        if (before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (after.st_size, after.st_mtime_ns, after.st_ctime_ns):
            raise RuntimeError("source metadata changed")


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve(strict=True)
    for amount in (10**9, 128*10**9, 10**12, 4*10**12, 8*10**12):
        exercise(binary, amount)
    four_tb_ranges(binary)
