#!/usr/bin/env python3
"""Install the pinned Linux rcodesign binary for cross-built macOS packages."""
import hashlib
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from urllib.request import urlopen

VERSION = '0.29.0'


def install(destination):
    destination = Path(destination).resolve()
    binary = destination / 'rcodesign'
    if binary.is_file():
        if subprocess.check_output([str(binary), '--version'], text=True).strip() != f'apple-codesign {VERSION}':
            raise RuntimeError('Installed rcodesign does not match the pinned version')
        return
    machine = {'AMD64': 'x86_64', 'arm64': 'aarch64'}.get(platform.machine(), platform.machine())
    if platform.system() != 'Linux' or machine not in ('x86_64', 'aarch64'):
        raise RuntimeError('The signing tool installer requires Linux amd64 or arm64')
    name = f'apple-codesign-{VERSION}-{machine}-unknown-linux-musl.tar.gz'
    url = f'https://github.com/indygreg/apple-platform-rs/releases/download/apple-codesign%2F{VERSION}/{name}'
    with urlopen(url + '.sha256', timeout=60) as response:
        checksum = response.read(1024).decode().strip()
    if not re.fullmatch(r'[0-9a-f]{64}', checksum):
        raise RuntimeError('Invalid rcodesign checksum')
    with tempfile.TemporaryDirectory(prefix='focus-rcodesign-') as temporary:
        package = Path(temporary) / name
        with urlopen(url, timeout=60) as response, package.open('wb') as output:
            shutil.copyfileobj(response, output)
        if hashlib.sha256(package.read_bytes()).hexdigest() != checksum:
            raise RuntimeError('rcodesign archive checksum mismatch')
        with tarfile.open(package) as archive:
            binaries = [m for m in archive.getmembers() if Path(m.name).name == 'rcodesign' and m.isfile()]
            if len(binaries) != 1 or binaries[0].size > 128 * 1024 * 1024:
                raise RuntimeError('Invalid rcodesign archive')
            destination.mkdir(parents=True, exist_ok=True)
            with archive.extractfile(binaries[0]) as source, binary.open('wb') as output:
                shutil.copyfileobj(source, output)
        binary.chmod(0o755)


if __name__ == '__main__':
    if len(sys.argv) != 2:
        raise SystemExit('Usage: python3 scripts/ci/install-rcodesign.py DESTINATION')
    install(sys.argv[1])
