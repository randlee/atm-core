"""Tests of ATM's schema export orchestration and release drift guard."""
from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import os
import shlex
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('schema_tbls_installer', ROOT / 'scripts/install-schema-tbls.py')
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)


class SchemaDocsTests(unittest.TestCase):
    def test_installer_selects_platform_and_verifies_archive_before_writing(self):
        hashes = {'linux_amd64': 'a', 'linux_arm64': 'b', 'darwin_amd64': 'c', 'darwin_arm64': 'd'}
        self.assertEqual(installer.artifact('Linux', 'x86_64', '1.97.0', hashes),
                         ('tbls_v1.97.0_linux_amd64.tar.gz', 'a'))
        self.assertEqual(installer.artifact('Linux', 'aarch64', '1.97.0', hashes),
                         ('tbls_v1.97.0_linux_arm64.tar.gz', 'b'))
        self.assertEqual(installer.artifact('Darwin', 'x86_64', '1.97.0', hashes),
                         ('tbls_v1.97.0_darwin_amd64.zip', 'c'))
        self.assertEqual(installer.artifact('Darwin', 'arm64', '1.97.0', hashes),
                         ('tbls_v1.97.0_darwin_arm64.zip', 'd'))
        with self.assertRaisesRegex(ValueError, 'Unsupported'):
            installer.artifact('Windows', 'arm64', '1.97.0', hashes)
        for extension in ('zip', 'tar.gz'):
            with self.subTest(extension=extension), tempfile.TemporaryDirectory() as directory:
                data = io.BytesIO()
                if extension == 'zip':
                    with zipfile.ZipFile(data, 'w') as bundle:
                        bundle.writestr('tbls', b'test executable')
                else:
                    with tarfile.open(fileobj=data, mode='w:gz') as bundle:
                        info = tarfile.TarInfo('tbls')
                        info.size = len(b'test executable')
                        bundle.addfile(info, io.BytesIO(b'test executable'))
                archive = data.getvalue()
                target = Path(directory) / 'tbls'
                target.write_bytes(b'existing')
                with self.assertRaisesRegex(ValueError, 'checksum mismatch'):
                    installer.install_archive(archive, '0' * 64, f'tbls.{extension}', target)
                self.assertEqual(target.read_bytes(), b'existing')
                installer.install_archive(archive, hashlib.sha256(archive).hexdigest(), f'tbls.{extension}', target)
                self.assertEqual(target.read_bytes(), b'test executable')

    @unittest.skipUnless(os.name == 'posix', 'shell tool fixture requires POSIX')
    def test_snapshot_generator_initializes_real_backend(self):
        # Controlled tbls substitute reads the actual database; this verifies ATM's
        # orchestration, not tbls's output format or docli rendering.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            executable = root / 'tbls'
            worker = root / 'tbls_fixture.py'
            version, _ = installer.read_pin(ROOT / 'release/docli-pin.toml')
            worker.write_text(
                'import json, sqlite3, sys\n'
                f'if sys.argv[1] == "version": print({version!r}); raise SystemExit(0)\n'
                'assert sys.argv[1] == "out"\n'
                'db = sqlite3.connect("file:mail.db?mode=ro", uri=True)\n'
                'tables = [dict(name=row[0]) for row in db.execute("SELECT name FROM sqlite_master WHERE type=\'table\' ORDER BY name")]\n'
                'print(json.dumps({"tables": tables}))\n', encoding='utf-8')
            executable.write_text(f'#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(worker))} "$@"\n', encoding='utf-8')
            executable.chmod(0o755)
            output = root / 'schema' / 'mail' / 'sqlite.tbls.json'
            # Build offline into a private target directory before invoking the
            # generator, avoiding Cargo's shared target lock during parallel suites.
            build_dir = root / 'cargo-target'
            env = os.environ | {'CARGO_TARGET_DIR': str(build_dir), 'CARGO_NET_OFFLINE': 'true'}
            subprocess.run(['cargo', 'build', '--offline', '--locked', '-p', 'atm-storage-rusqlite',
                            '--example', 'schema_docs'], cwd=ROOT, env=env, check=True)
            binary = build_dir / 'debug' / 'examples' / 'schema_docs'
            env.update({'TBLS_BIN': str(executable), 'SCHEMA_DOCS_BIN': str(binary)})
            subprocess.run(['bash', 'scripts/generate-schema-docs.sh', '--snapshot-only', str(output)],
                           cwd=ROOT, env=env, check=True)
            data = json.loads(output.read_text(encoding='utf-8'))
            self.assertIn('mail_messages', {table['name'] for table in data['tables']})

    @unittest.skipUnless(os.name == 'posix', 'shell tool fixture requires POSIX')
    def test_snapshot_generator_rejects_old_tbls(self):
        with tempfile.TemporaryDirectory() as directory:
            executable = Path(directory) / 'tbls'
            version, _ = installer.read_pin(ROOT / 'release/docli-pin.toml')
            major, minor, patch = map(int, version.split('.'))
            if patch:
                older = (major, minor, patch - 1)
            elif minor:
                older = (major, minor - 1, 0)
            elif major:
                older = (major - 1, 0, 0)
            else:
                self.skipTest('no nonnegative version below 0.0.0')
            executable.write_text(f'#!/bin/sh\necho {older[0]}.{older[1]}.{older[2]}\n', encoding='utf-8')
            executable.chmod(0o755)
            output = Path(directory) / 'sqlite.tbls.json'
            result = subprocess.run(['bash', 'scripts/generate-schema-docs.sh', '--snapshot-only', str(output)],
                                    cwd=ROOT, env=os.environ | {'TBLS_BIN': str(executable)},
                                    text=True, capture_output=True, check=False)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('does not meet required floor', result.stderr)
            self.assertFalse(output.exists())

    @unittest.skipUnless(os.name == 'posix', 'drift guard uses POSIX shell')
    def test_drift_guard_rejects_regenerated_changes(self):
        # A controlled generator creates drift inside an isolated real Git repo.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'scripts').mkdir()
            (root / 'schema/mail').mkdir(parents=True)
            (root / 'release').mkdir()
            shutil.copy(ROOT / 'scripts/check-schema-docs.sh', root / 'scripts/check-schema-docs.sh')
            (root / 'scripts/generate-schema-docs.sh').write_text(
                '#!/bin/sh\nif [ "$SCHEMA_FIXTURE_MODE" = changed ]; then\n'
                '  printf changed > schema/mail/sqlite.tbls.json\nfi\n', encoding='utf-8')
            snapshot = root / 'schema/mail/sqlite.tbls.json'
            snapshot.write_text('committed', encoding='utf-8')
            # Avoid outer worktree/index/config settings leaking into this repo.
            env = {key: value for key, value in os.environ.items() if not key.startswith('GIT_')}
            env.update({'GIT_CONFIG_GLOBAL': os.devnull, 'GIT_CONFIG_SYSTEM': os.devnull,
                        'GIT_CONFIG_NOSYSTEM': '1'})
            subprocess.run(['git', 'init', '-q'], cwd=root, env=env, check=True)
            subprocess.run(['git', 'add', '.'], cwd=root, env=env, check=True)
            subprocess.run(['git', '-c', 'user.name=Schema Test', '-c', 'user.email=schema@example.invalid',
                            '-c', 'commit.gpgsign=false', '-c', f'core.hooksPath={os.devnull}',
                            'commit', '-qm', 'fixture'], cwd=root, env=env, check=True)
            true_bin = shutil.which('true')
            if true_bin is None:
                self.skipTest('true executable is required')
            env.update({'TBLS_BIN': true_bin, 'DOCLI_BIN': true_bin, 'SCHEMA_FIXTURE_MODE': 'unchanged'})
            clean = subprocess.run(['bash', 'scripts/check-schema-docs.sh'], cwd=root, env=env,
                                   text=True, capture_output=True, check=False)
            self.assertEqual(clean.returncode, 0, clean.stderr)
            self.assertEqual(snapshot.read_text(encoding='utf-8'), 'committed')
            env['SCHEMA_FIXTURE_MODE'] = 'changed'
            result = subprocess.run(['bash', 'scripts/check-schema-docs.sh'], cwd=root, env=env,
                                    text=True, capture_output=True, check=False)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertEqual(result.stderr.splitlines()[0],
                             'Schema snapshots or site/schema are dirty; regenerate and commit them.')
            self.assertEqual(snapshot.read_text(encoding='utf-8'), 'changed')


if __name__ == '__main__':
    unittest.main()
