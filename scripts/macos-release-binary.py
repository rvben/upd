"""Stage the native upd executable from the wheel for the same macOS target."""
from pathlib import Path
import re
import sys
import zipfile


def stage(target, tag):
    arch = {"aarch64-apple-darwin": "arm64", "x86_64-apple-darwin": "x86_64"}[target]
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise SystemExit("Expected a stable v-prefixed release tag")
    version = tag[1:]
    pattern = f"upd-{version}-py3-none-macosx_*_{arch}.whl"
    wheels = list(Path("target/wheels").glob(pattern))
    if len(wheels) != 1:
        raise SystemExit(f"Expected one wheel matching {pattern}, found {len(wheels)}")
    member = f"upd-{version}.data/scripts/upd"
    with zipfile.ZipFile(wheels[0]) as wheel:
        if wheel.namelist().count(member) != 1:
            raise SystemExit(f"Expected one {member} in {wheels[0]}")
        payload = wheel.read(member)
    if not payload:
        raise SystemExit("Empty wheel executable")
    binary = Path("target") / target / "release" / "upd"
    binary.parent.mkdir(parents=True, exist_ok=True)
    # Cargo can hard-link the existing output to its build cache.
    staged = binary.with_suffix(".tmp")
    staged.write_bytes(payload)
    staged.chmod(0o755)
    staged.replace(binary)


if __name__ == "__main__":
    stage(*sys.argv[1:])
