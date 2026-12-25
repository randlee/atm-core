#!/usr/bin/env python3
"""Install the checksum-pinned tbls release into a caller-owned directory."""
import hashlib
import io
import platform
import sys
import tarfile
import tomllib
import urllib.request
import zipfile
from pathlib import Path

pin = tomllib.loads(Path('release/docli-pin.toml').read_text())
system = {'Linux': 'linux', 'Darwin': 'darwin'}.get(platform.system())
arch = {'x86_64': 'amd64', 'aarch64': 'arm64', 'arm64': 'arm64'}.get(platform.machine())
if not system or not arch:
    raise SystemExit('Unsupported tbls platform; install tbls and set TBLS_BIN')
version = pin['tbls_min']
extension = 'zip' if system == 'darwin' else 'tar.gz'
archive = f'tbls_v{version}_{system}_{arch}.{extension}'
url = f'https://github.com/k1LoW/tbls/releases/download/v{version}/{archive}'
with urllib.request.urlopen(url, timeout=60) as response:
    data = response.read()
if hashlib.sha256(data).hexdigest() != pin['tbls_sha256'][f'{system}_{arch}']:
    raise SystemExit(f'tbls archive checksum mismatch: {archive}')
if extension == 'zip':
    with zipfile.ZipFile(io.BytesIO(data)) as bundle:
        binary = bundle.read('tbls')
else:
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz') as bundle:
        member = bundle.extractfile('tbls')
        if member is None:
            raise SystemExit(f'tbls binary missing from {archive}')
        binary = member.read()
target = Path(sys.argv[1])
target.write_bytes(binary)
target.chmod(0o755)
