"""Check reporting separately from the original Run 20 recovery score."""

import json
from pathlib import Path
import sys


def main(path):
    with Path(path).open() as report:
        rows = [json.loads(line.removeprefix("UNEARTH_CASE "))
                for line in report if line.startswith("UNEARTH_CASE ")]
    reference, clean, overwritten = rows
    for row in rows:
        assert row["returncode"] == 0 and row["source_unchanged"], row
        assert not row["unexpected_paths"], row
        for item in row["native_report"]:
            assert item["recovered"] is False, item
            assert item["status"] in {"unverified", "skipped"}, item
    assert reference["comparisons"] == {"Botein.txt": "absent"}
    assert clean["comparisons"] == {"b.txt": "exact", "gone.txt": "exact"}
    assert overwritten["comparisons"] == {"b.txt": "exact", "gone.txt": "different"}
    for row in (clean, overwritten):
        assert {item["path"] for item in row["native_report"]} == {"b.txt", "gone.txt"}
        for item in row["native_report"]:
            assert item["status"] == "unverified", item
            assert item["sha256"] == row["candidate_hashes"][item["path"]], item
    print("ORIGINAL_BENCHMARK_REPORTING passed")


if __name__ == "__main__":
    main(*sys.argv[1:])
