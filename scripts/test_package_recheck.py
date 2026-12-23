"""复验失败时，同版汇总必须拒绝上次的成功记录。"""
from pathlib import Path
from contextlib import nullcontext, redirect_stderr
import io
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

import package_set as packages


class InstalledPayload(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.reference = root / 'reference'
        self.app = root / 'app'
        self.package = root / 'DBSpoke_1.2.3_x64-setup.exe'
        self.package.write_bytes(b'fixture')
        self.module = runpy.run_path(str(Path(__file__).with_name('verify-package.py')))
        for folder in (self.reference, self.app):
            for name in ('dbspoke.exe', 'dbspoke-mcp.exe', 'skills/dbspoke-read/SKILL.md',
                         'oracle/_internal/worker.dll'):
                path = folder / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(name.encode())
        (self.reference / '$PLUGINSDIR').mkdir()
        (self.reference / '$PLUGINSDIR/System.dll').write_bytes(b'plugin')
        (self.reference / 'uninstall.exe').write_bytes(b'')
        (self.app / 'uninstall.exe').write_bytes(b'generated')

    def compare(self):
        return self.module['compare_windows_payload'](self.reference, self.app)

    def test_only_root_installer_artifacts_are_ignored(self):
        self.assertEqual(self.compare(), 4)
        (self.app / 'oracle/uninstall.exe').write_bytes(b'extra')
        with self.assertRaisesRegex(SystemExit, '多出.*oracle/uninstall.exe'):
            self.compare()

    def test_same_count_different_files(self):
        (self.app / 'dbspoke-mcp.exe').rename(self.app / 'other.exe')
        with self.assertRaisesRegex(SystemExit, '缺少.*dbspoke-mcp.exe.*多出.*other.exe'):
            self.compare()

    def test_empty_runtime_marker_must_match(self):
        marker = 'oracle/_internal/REQUESTED'
        (self.reference / marker).touch()
        (self.app / marker).touch()
        self.assertEqual(self.compare(), 5)
        with self.assertRaises(SystemExit):
            self.module['digest'](self.app / marker)
        (self.app / marker).write_bytes(b'changed')
        with self.assertRaisesRegex(SystemExit, '摘要不符.*REQUESTED'):
            self.compare()

    def test_same_size_driver_change(self):
        driver = self.app / 'oracle/_internal/worker.dll'
        driver.write_bytes(b'x' * driver.stat().st_size)
        with self.assertRaisesRegex(SystemExit, '摘要不符.*worker.dll'):
            self.compare()

    def test_invalid_digest_stops_before_unpack(self):
        verify = self.module['verify_installed']
        with patch.object(sys, 'platform', 'win32'), patch.dict(verify.__globals__, unpack=self.fail):
            with self.assertRaisesRegex(SystemExit, 'SHA-256'):
                verify(self.package, self.app, '0' * 64)

    def test_version_mismatch_stops_before_comparison(self):
        verify = self.module['verify_installed']
        def unpack(*args):
            return nullcontext((self.reference / 'dbspoke.exe', self.reference))
        with patch.object(sys, 'platform', 'win32'), patch.dict(
            verify.__globals__, unpack=unpack, check_windows_stack=lambda _: None,
            check_profile=lambda *_: None, compare_windows_payload=self.fail,
        ), patch('subprocess.check_output', side_effect=['1.2.3', '1.2.4']):
            with self.assertRaisesRegex(SystemExit, '版本不一致'):
                verify(self.package, self.app, self.module['digest'](self.package))

    def test_cli_refuses_record_without_invalidating_evidence(self):
        marker = self.package.with_name(self.package.name + '.build.json')
        marker.write_bytes(b'original')
        argv = ['verify-package.py', str(self.package), '--installed-dir', str(self.app),
                '--package-sha256', self.module['digest'](self.package), '--record']
        with patch.object(sys, 'argv', argv), redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as error:
                self.module['main']()
        self.assertEqual(error.exception.code, 2)
        self.assertEqual(marker.read_bytes(), b'original')


class PackageRecheck(unittest.TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        inputs = {'revision': 'fixture', 'version': '1.2.3', 'inputs': {}}
        self.enterContext(patch.object(packages, 'checked_inputs', return_value=inputs))
        self.enterContext(patch.object(packages, 'build_inputs', return_value=inputs))
        self.main = runpy.run_path(str(Path(__file__).with_name('verify-package.py')))['main']
        self.enterContext(patch.dict(self.main.__globals__, native_arch=lambda: 'amd64'))
        self.enterContext(patch.object(sys, 'platform', 'linux'))
        for filename in ('x64-setup.exe', 'aarch64.dmg', 'amd64.deb'):
            package = self.folder / ('DBSpoke_1.2.3_' + filename)
            package.write_bytes(b'fixture')
            details = packages.describe(package, inputs)
            with patch.object(sys, 'platform', details['platform']):
                packages.record(package, '1.2.3', details['arch'], details, stdio_clients=packages.REQUIRED_STDIO_CLIENTS)
        self.package = package
        self.files = [package.with_name(package.name + suffix) for suffix in ('.build.json', '.sha256')]
        self.assertEqual(len(packages.verify_set(self.folder, expected=packages.PLATFORMS)['packages']), 3)

    def invoke(self, verify, *flags):
        args = ['verify-package.py', str(self.package), '--external-clients', *flags]
        with patch.object(sys, 'argv', args), patch.dict(self.main.__globals__, verify=verify):
            self.main()

    def test_input_failure_invalidates_previous_success(self):
        saved = [path.read_bytes() for path in self.files]
        with patch.object(packages, 'checked_inputs', side_effect=SystemExit('构建输入已变更')):
            with self.assertRaisesRegex(SystemExit, '构建输入已变更'):
                self.invoke(self.fail, '--record')
        # 恢复构建输入后，也必须重新验包才能汇总。
        with self.assertRaisesRegex(SystemExit, '一一对应'):
            packages.verify_set(self.folder, expected=packages.PLATFORMS)
        self.assertCountEqual([p.read_bytes() for p in self.folder.rglob('*.previous')], saved)
        self.invoke(lambda *a, **kw: ('1.2.3', packages.REQUIRED_STDIO_CLIENTS), '--record')
        self.assertEqual(len(packages.verify_set(self.folder, expected=packages.PLATFORMS)['packages']), 3)

    def test_failed_recheck_blocks_summary_until_success(self):
        saved = [path.read_bytes() for path in self.files]

        def refuse(*args, **kwargs):
            raise SystemExit('external_sqlite_clients')

        with self.assertRaisesRegex(SystemExit, 'external_sqlite_clients'):
            self.invoke(refuse, '--record')
        with self.assertRaisesRegex(SystemExit, '一一对应'):
            packages.verify_set(self.folder, expected=packages.PLATFORMS)
        self.assertEqual(self.package.read_bytes(), b'fixture')
        self.invoke(lambda *a, **kw: ('1.2.3', packages.REQUIRED_STDIO_CLIENTS), '--record')
        self.assertEqual(len(packages.verify_set(self.folder, expected=packages.PLATFORMS)['packages']), 3)
        self.assertCountEqual([p.read_bytes() for p in self.folder.rglob('*.previous')], saved)

    def test_preview_preserves_previous_record(self):
        before = {p: p.read_bytes() for p in self.folder.iterdir()}
        self.invoke(lambda *a, **kw: ('1.2.3', ()))
        self.assertEqual({p: p.read_bytes() for p in self.folder.iterdir()}, before)

    def test_incomplete_results_cannot_restore_record(self):
        for clients in (None, (), ('Codex CLI',), ('MCP Inspector',), ('Codex CLI',) * 2):
            with self.subTest(clients=clients), self.assertRaisesRegex(SystemExit, '双客户端'):
                self.invoke(lambda *a, **kw: ('1.2.3', clients), '--record')
            self.assertFalse(any(path.exists() for path in self.files))

    def test_interruption_invalidates_summary(self):
        def interrupt(*args, **kwargs):
            raise KeyboardInterrupt

        with self.assertRaises(KeyboardInterrupt):
            self.invoke(interrupt, '--record')
        with self.assertRaisesRegex(SystemExit, '一一对应'):
            packages.verify_set(self.folder, expected=packages.PLATFORMS)
