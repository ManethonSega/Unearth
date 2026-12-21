"""Check reporting separately from the original Run 20 recovery score."""

import json
from pathlib import Path
import sys


def main(path):
    prefixes = ("UNEARTH_CASE ", "UNEARTH_SUMMARY ")
    with Path(path).open() as report:
        lines = list(report)
    rows = [json.loads(line.removeprefix(prefixes[0]))
            for line in lines if line.startswith(prefixes[0])]
    summary, = [json.loads(line.removeprefix(prefixes[1]))
                for line in lines if line.startswith(prefixes[1])]
    assert summary["overwrite_negative_gate"] is True
    assert summary["positive_gate"] is False
    reference, clean, overwritten = rows
    for row in rows:
        assert row["returncode"] == 0 and row["source_unchanged"], row
        assert not row["unexpected_paths"] and not row["candidate_hashes"], row
        for item in row["native_report"]:
            assert item["recovered"] is False and item["sha256"] == "", item
            assert item["method"] == "metadata", item
    assert reference["comparisons"] == {"Botein.txt": "absent"}
    item, = reference["native_report"]
    assert item["path"] == "Botein.txt" and item["status"] == "skipped" and item["size"] == 0
    for row in (clean, overwritten):
        assert row["comparisons"] == {"b.txt": "absent", "gone.txt": "absent"}
        assert {item["path"] for item in row["native_report"]} == {"b.txt", "gone.txt"}
        assert all(item["status"] == "unverified" for item in row["native_report"])
    print("ORIGINAL_BENCHMARK_REPORTING passed")


if __name__ == "__main__":
    main(*sys.argv[1:])
