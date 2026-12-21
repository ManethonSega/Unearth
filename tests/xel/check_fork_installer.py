"""Check the installer's fork selection without fetching or executing a release."""
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile


def main():
    with tempfile.TemporaryDirectory(prefix="unearth-install-") as directory:
        root = Path(directory)
        tools = root / "tools"
        tools.mkdir()
        destination = root / "bin"
        archive = root / "release.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            info = tarfile.TarInfo("unearth")
            binary = b"fork release fixture"
            info.size = len(binary)
            tar.addfile(info, io.BytesIO(binary))

        cargo = tools / "cargo"
        cargo.write_text("""#!/bin/sh
set -eu
printf '%s\n' "$@" > "$INSTALL_TEST_ROOT/cargo-arguments"
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--root" ]; then
    mkdir -p "$2/bin"
    printf 'fork source fixture' > "$2/bin/unearth"
    exit 0
  fi
  shift
done
exit 1
""")
        curl = tools / "curl"
        curl.write_text("""#!/bin/sh
printf '%s\n' "$*" > "$INSTALL_TEST_ROOT/curl-arguments"
cat "$INSTALL_TEST_ROOT/release.tar.gz"
""")
        for tool in (cargo, curl):
            tool.chmod(0o700)
        env = os.environ | {
            "PATH": f"{tools}:{os.environ['PATH']}",
            "INSTALL_TEST_ROOT": str(root),
            "UNEARTH_BIN_DIR": str(destination),
            "UNEARTH_VERSION": "",
            "UNEARTH_REF": "",
        }

        def run(**overrides):
            subprocess.run(["sh", "install.sh"], env=env | overrides, check=True, timeout=15)

        run()
        arguments = (root / "cargo-arguments").read_text().splitlines()
        assert "https://github.com/ManethonSega/Unearth.git" in arguments
        assert arguments[arguments.index("--branch") + 1] == "xel/ext4-recovery-0.4.1"
        assert "--locked" in arguments
        assert (destination / "unearth").read_bytes() == b"fork source fixture"

        run(UNEARTH_REF="256d3db44d61e20511b33475a41da5ca2b2d9012")
        arguments = (root / "cargo-arguments").read_text().splitlines()
        assert arguments[arguments.index("--rev") + 1] == "256d3db44d61e20511b33475a41da5ca2b2d9012"

        run(UNEARTH_VERSION="v0.4.1")
        assert "https://github.com/ManethonSega/Unearth/releases/download/v0.4.1/" in (root / "curl-arguments").read_text()
        assert (destination / "unearth").read_bytes() == binary


if __name__ == "__main__":
    main()
