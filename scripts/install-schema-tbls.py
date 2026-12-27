#!/usr/bin/env python3
"""Install the checksum-pinned tbls release into a caller-owned directory."""
import argparse
import hashlib
import io
import platform
import re
import tarfile
import urllib.request
import zipfile
from pathlib import Path


def read_pin(path):
    text = path.read_text(encoding='utf-8')
    versions = re.findall(r'^tbls_min\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"\s*$', text, re.MULTILINE)
    hashes = dict(re.findall(r'^(linux_amd64|linux_arm64|darwin_amd64|darwin_arm64)\s*=\s*"([0-9a-f]{64})"\s*$', text, re.MULTILINE))
    if len(versions) != 1 or len(hashes) != 4:
        raise ValueError(f'{path}: invalid tbls version or checksums')
    return versions[0], hashes


def artifact(system, machine, version, hashes):
    system = {'Linux': 'linux', 'Darwin': 'darwin'}.get(system)
    arch = {'x86_64': 'amd64', 'aarch64': 'arm64', 'arm64': 'arm64'}.get(machine)
    if not system or not arch:
        raise ValueError('Unsupported tbls platform; install tbls and set TBLS_BIN')
    extension = 'zip' if system == 'darwin' else 'tar.gz'
    name = f'tbls_v{version}_{system}_{arch}.{extension}'
    return name, hashes[f'{system}_{arch}']


def install_archive(data, expected, name, target):
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError(f'tbls archive checksum mismatch: {name}')
    if name.endswith('.zip'):
        with zipfile.ZipFile(io.BytesIO(data)) as bundle:
            binary = bundle.read('tbls')
    else:
        with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz') as bundle:
            member = bundle.extractfile('tbls')
            if member is None:
                raise ValueError(f'tbls binary missing from {name}')
            binary = member.read()
    target.write_bytes(binary)
    target.chmod(0o755)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('target', type=Path)
    args = parser.parse_args()
    version, hashes = read_pin(Path('release/docli-pin.toml'))
    name, digest = artifact(platform.system(), platform.machine(), version, hashes)
    url = f'https://github.com/k1LoW/tbls/releases/download/v{version}/{name}'
    with urllib.request.urlopen(url, timeout=60) as response:
        data = response.read()
    install_archive(data, digest, name, args.target)


if __name__ == '__main__':
    main()
