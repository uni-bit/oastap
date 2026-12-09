"""Verify the documentation and license metadata in the actual release archives."""
import argparse
from pathlib import Path
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]


def verify(package_dir, crate, version):
    package = f"{crate}-{version}"
    with tarfile.open(package_dir / f"{package}.crate", "r:gz") as archive:
        def read(name):
            entry = archive.getmember(f"{package}/{name}")
            if not entry.isfile():
                raise ValueError(f"{package}/{name}: not a regular file")
            return archive.extractfile(entry).read()

        manifest = tomllib.loads(read("Cargo.toml").decode("utf-8"))["package"]
        if manifest.get("readme") != "README.md" or manifest.get("license") != "MIT OR Apache-2.0":
            raise ValueError(f"{crate}: normalized readme or license metadata differs")
        for name in ("README.md", "LICENSE-MIT", "LICENSE-APACHE"):
            if read(name) != (ROOT / name).read_bytes():
                raise ValueError(f"{crate}/{name}: differs from workspace copy")
        print(f"{package}: README, both licenses, and manifest verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package_dir", type=Path, help="Cargo's target/package directory")
    args = parser.parse_args()
    with (ROOT / "Cargo.toml").open("rb") as f:
        version = tomllib.load(f)["workspace"]["package"]["version"]
    for name in ("specwatch-core", "specwatch"):
        verify(args.package_dir, name, version)