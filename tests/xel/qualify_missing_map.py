"""Independent missing-map candidate check: public NIST data, no runtime constants."""
import bz2
import hashlib
import json
import shutil
import struct
from pathlib import Path
import subprocess
import sys
import tempfile

from qualify_unearth_candidate import ARCHIVE_SHA, IMAGE_SHA, EXPECTED_SHA, sha


def main(binary, archive):
    archive = Path(archive)
    assert sha(archive) == ARCHIVE_SHA
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        image = base / "ext4.dd"
        start, length = 1302472 * 512, 651236 * 512
        h = hashlib.sha256()
        pos = 0
        with bz2.open(archive, "rb") as src, image.open("xb") as dst:
            for data in iter(lambda: src.read(4 * 1024**2), b""):
                h.update(data)
                lo, hi = max(start, pos), min(start + length, pos + len(data))
                if lo < hi:
                    dst.write(data[lo-pos:hi-pos])
                pos += len(data)
        assert h.hexdigest() == IMAGE_SHA and image.stat().st_size == length
        image.chmod(0o400)
        before = sha(image)
        def recover(candidate, label, options=()):
            report, out = base / (label + ".json"), base / label
            stamp = sha(candidate)
            subprocess.run([binary, "undelete", str(candidate), "--offset", "0", "--output",
                            str(out), "--report", str(report), "--correlate-missing-text",
                            "--correlation-reference", f"Botein.txt:712:{EXPECTED_SHA}",
                            "--max-size", "16777216", *options], check=True, timeout=120)
            rows = json.loads(report.read_text())
            assert sha(candidate) == stamp
            return rows, out

        rows, out = recover(image, "exact")
        e, = [e for e in rows if e.get("method") == "content-correlated"]
        assert e["status"] == "unverified" and e["recovered"] is False
        assert e["path"] == "Botein.txt" and e["size"] == 712
        assert sha(out / e["path"]) == e["sha256"] == EXPECTED_SHA
        assert sha(image) == before
        print("NIST_CONTENT_CANDIDATE", json.dumps(dict(e, source_unchanged=True)), flush=True)

        # The public reference sector is only a TEST fixture location.
        # Mutate copies, not the original. Check allocation from the bitmap
        # independently; select a distinct bitmap-free block on the disposable copy.
        with image.open("rb") as f:
            f.seek(1024)
            sb = f.read(1024)
            bs = 1024 << struct.unpack_from("<I", sb, 24)[0]
            first, per = struct.unpack_from("<I", sb, 20)[0], struct.unpack_from("<I", sb, 32)[0]
            phys = (1319378 - 1302472) * 512 // bs
            group, bit = divmod(phys - first, per)
            f.seek((first+1)*bs + group*32)
            bitmap_block = struct.unpack("<I", f.read(4))[0]
            f.seek(bitmap_block*bs)
            bitmap=f.read(bs)
            assert not bitmap[bit//8] & (1 << (bit%8))
            f.seek(phys*bs)
            block=f.read(bs)
            assert hashlib.sha256(block[:712]).hexdigest()==EXPECTED_SHA
            target=None
            for b in range(per):
                if b==bit:continue
                if bitmap[b//8] & (1 << (b%8)):continue
                candidate=first+group*per+b
                f.seek(candidate*bs)
                if len(f.read(bs))==bs:
                    target=candidate;break
            assert target is not None
        for label in ("duplicate", "allocated", "erased"):
            altered=base/(label+".dd")
            shutil.copyfile(image,altered);altered.chmod(0o600)
            with altered.open("r+b") as f:
                if label=="duplicate":
                    f.seek(target*bs);f.write(block)
                elif label=="allocated":
                    f.seek(bitmap_block*bs+bit//8);f.write(bytes([bitmap[bit//8]|1<<(bit%8)]))
                else:
                    f.seek(phys*bs);f.write(b"X"*bs)
            altered.chmod(0o400)
            rows, out=recover(altered,label)
            assert not any(e["method"]=="content-correlated" for e in rows), rows
            assert not (out/"Botein.txt").exists()
            altered.unlink()
            print("NIST_CONTENT_NEGATIVE",label,"passed",flush=True)
        assert sha(image)==before


if __name__ == "__main__":
    main(*sys.argv[1:])
