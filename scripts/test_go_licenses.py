"""用合成驱动和许可复现跨平台打包时的缺件、混入和内容变化。"""

import hashlib
import json
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch


verifier = runpy.run_path(str(Path(__file__).with_name("verify-package.py")))
check_go_licenses = verifier["check_go_licenses"]
check_oracle_runtime = verifier["check_oracle_runtime"]


class RustLicenseTest(unittest.TestCase):
    def test_distinct_versions_duplicates_and_missing_entries(self):
        tree = 'dbspoke v0.1.0 (app)\ndbspoke-core v0.1.0 (core)\nfoo v1.0.0\nfoo v1.0.0 (*)\nfoo v2.0.0+build\n'
        with tempfile.TemporaryDirectory() as temp, patch('subprocess.check_output', return_value=tree):
            report = Path(temp) / 'report.html'
            for versions in (['1.0.0', '2.0.0+build'], ['1.0.0'], ['1.0.0', '2.0.0+build', '3.0.0'], []):
                with self.subTest(versions=versions):
                    report.write_text(''.join(f'<a href="https://crates.io/crates/foo/{v}">foo</a>'
                                              for v in versions), encoding='utf-8')
                    if len(versions) == 2:
                        verifier['check_rust_licenses'](report)
                    else:
                        with self.assertRaisesRegex(SystemExit, 'Rust 许可报告'):
                            verifier['check_rust_licenses'](report)


class NsisPluginsTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.package = self.root / 'package'
        self.plugins = self.package / '$PLUGINSDIR'
        self.plugins.mkdir(parents=True)
        artwork = self.root / 'src-tauri/installer'
        artwork.mkdir(parents=True)
        for name, source in [('modern-header.bmp', 'header.bmp'), ('modern-wizard.bmp', 'sidebar.bmp')]:
            (artwork / source).write_bytes(source.encode())
            (self.plugins / name).write_bytes(source.encode())
        self.entries = []
        for name in ['nsDialogs.dll', 'NSISdl.dll', 'nsis_tauri_utils.dll', 'StartMenu.dll', 'System.dll']:
            (self.plugins / name).write_bytes(name.encode())
            self.entries.append(f'SHA-256  {hashlib.sha256(name.encode()).hexdigest()}  {name}')
        self.source = self.root / 'scripts/nsis-3.13-NOTICES.txt'
        self.notice = self.package / 'licenses' / self.source.name
        for path in (self.source, self.notice):
            path.parent.mkdir()
            path.write_text('\n'.join(self.entries), encoding='utf-8')

    def check(self):
        check = verifier['check_nsis_plugins']
        with patch.dict(check.__globals__, ROOT=self.root):
            check(self.package)

    def test_plugin_and_image_inventory(self):
        self.check()
        for name, replacement in [('extra.dll', b'extra'), ('System.dll', None),
                                  ('nsis_tauri_utils.dll', b'changed'), ('modern-header.bmp', b'changed')]:
            with self.subTest(name=name):
                path = self.plugins / name
                before = path.read_bytes() if path.exists() else None
                if replacement is None:
                    path.unlink()
                else:
                    path.write_bytes(replacement)
                with self.assertRaisesRegex(SystemExit, name):
                    self.check()
                if before is None:
                    path.unlink()
                else:
                    path.write_bytes(before)

    def test_incomplete_or_substituted_notice(self):
        self.notice.write_bytes(self.source.read_bytes() + b'changed')
        with self.assertRaisesRegex(SystemExit, '许可声明'):
            self.check()
        # 即使声明和实际插件同时漏掉同一项也必须拒绝。
        (self.plugins / 'System.dll').unlink()
        for path in (self.source, self.notice):
            path.write_text('\n'.join(self.entries[:-1]), encoding='utf-8')
        with self.assertRaisesRegex(SystemExit, '插件摘要清单'):
            self.check()


class ResourceInventoryTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.expected = {}
        for driver, names in verifier['DRIVER_NOTICES'].items():
            for name in names:
                relative = f'{driver}/licenses/{name}'
                for side in ('build', 'package'):
                    file = self.root / side / relative
                    file.parent.mkdir(parents=True, exist_ok=True)
                    file.write_text(name, encoding='utf-8')
                self.expected[relative] = self.root / 'build' / relative

    def check(self):
        verifier['check_resource_inventory'](self.root / 'package', self.expected)

    def test_build_and_package_both_omit_notice(self):
        self.check()
        for path in ('oracle/licenses/oracledb/NOTICE.txt', 'gbase8s/licenses/nlohmann-json-MIT.txt'):
            with self.subTest(path=path):
                source = self.expected.pop(path)
                packaged = self.root / 'package' / path
                packaged.unlink()
                with self.assertRaisesRegex(SystemExit, path):
                    self.check()
                self.expected[path] = source
                packaged.write_bytes(source.read_bytes())

    def test_stale_files_in_managed_folders(self):
        for path in ('licenses/old.txt', 'gbase8s/lib/old.so', 'oracle/extra.dll',
                     'skills/old/SKILL.md', 'gaussdb/old.exe', 'gstreamer-1.0/other.so'):
            with self.subTest(path=path):
                extra = self.root / 'package' / path
                extra.parent.mkdir(parents=True, exist_ok=True)
                extra.touch()
                with self.assertRaisesRegex(SystemExit, path):
                    self.check()
                extra.unlink()

    def test_changed_license_text(self):
        path = 'oracle/licenses/cryptography/LICENSE.BSD'
        (self.root / 'package' / path).write_bytes(b'other')
        with self.assertRaisesRegex(SystemExit, path):
            self.check()


class OracleRuntimeTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.source = Path(temp.name) / 'build'
        self.package = Path(temp.name) / 'package'
        for worker in (self.source, self.package):
            folder = worker / '_internal' / 'library'
            folder.mkdir(parents=True)
            (folder / 'core.bin').write_bytes(b'original')
            (folder / 'py.typed').touch()
        self.installed = self.package / '_internal' / 'library'

    def test_preserves_empty_marker(self):
        check_oracle_runtime(self.source, self.package)

    def test_missing_marker(self):
        (self.installed / 'py.typed').unlink()
        with self.assertRaisesRegex(SystemExit, 'library/py[.]typed'):
            check_oracle_runtime(self.source, self.package)

    def test_stale_dependency(self):
        (self.installed / 'stale.bin').write_bytes(b'old')
        with self.assertRaisesRegex(SystemExit, 'library/stale[.]bin'):
            check_oracle_runtime(self.source, self.package)

    def test_same_length_change(self):
        (self.installed / 'core.bin').write_bytes(b'modified')
        with self.assertRaisesRegex(SystemExit, 'library/core[.]bin'):
            check_oracle_runtime(self.source, self.package)

    def test_both_missing(self):
        with self.assertRaises(SystemExit):
            check_oracle_runtime(self.source / 'absent', self.package / 'absent')

    def test_both_only_empty_files(self):
        for worker in (self.source, self.package):
            (worker / '_internal' / 'library' / 'core.bin').write_bytes(b'')
        with self.assertRaises(SystemExit):
            check_oracle_runtime(self.source, self.package)


class GoLicensesTest(unittest.TestCase):
    notice = "github.com_prometheus_procfs@v0.15.1-NOTICE"

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.source = Path(folder.name)
        self.packaged = self.source / "package/gaussdb"
        self.licenses = self.packaged / "licenses"
        self.licenses.mkdir(parents=True)
        self.driver = self.packaged / "dbspoke-gaussdb"
        self.driver.write_bytes(b"synthetic driver")
        self.manifest = self.source / "licenses.json"
        self.record = {
            "os": "linux", "arch": "amd64",
            "sha256": hashlib.sha256(self.driver.read_bytes()).hexdigest(), "licenses": {},
        }
        for name in ("Go-LICENSE", "Go-PATENTS", self.notice, self.notice.replace("NOTICE", "LICENSE")):
            content = name.encode()
            (self.licenses / name).write_bytes(content)
            self.record["licenses"][name] = hashlib.sha256(content).hexdigest()
        self.manifest.write_text(json.dumps(self.record), encoding="utf-8-sig")

    def check(self, system="linux", machine="x86_64"):
        with patch.object(sys, "platform", system), patch("platform.machine", return_value=machine):
            check_go_licenses(self.source, self.packaged)

    def test_matching_targets(self):
        self.check()
        self.manifest.write_text(json.dumps({**self.record, "os": "darwin", "arch": "arm64"}), encoding="utf-8")
        self.check("darwin", "aarch64")
        self.driver.rename(self.driver.with_suffix(".exe"))
        self.manifest.write_text(json.dumps({**self.record, "os": "windows"}), encoding="utf-8")
        self.check("win32", "AMD64")

    def test_missing_manifest(self):
        self.manifest.unlink()
        with self.assertRaisesRegex(SystemExit, "缺少 Go 驱动许可清单"):
            self.check()

    def test_wrong_target(self):
        for target in (("win32", "AMD64"), ("linux", "arm64")):
            with self.subTest(target=target), self.assertRaisesRegex(SystemExit, "构建目标"):
                self.check(*target)

    def test_changed_driver(self):
        self.driver.write_bytes(b"another build")
        with self.assertRaisesRegex(SystemExit, "二进制"):
            self.check()

    def test_missing_linux_notice(self):
        (self.licenses / self.notice).unlink()
        with self.assertRaisesRegex(SystemExit, "procfs@v0.15.1-NOTICE"):
            self.check()

    def test_stale_license(self):
        (self.licenses / "example@v0.1.0-LICENSE").write_bytes(b"old version")
        with self.assertRaisesRegex(SystemExit, "example@v0.1.0-LICENSE"):
            self.check()

    def test_changed_notice(self):
        (self.licenses / self.notice).write_bytes(b"another notice")
        with self.assertRaisesRegex(SystemExit, "procfs@v0.15.1-NOTICE"):
            self.check()

    def test_missing_go_license_from_both(self):
        del self.record["licenses"]["Go-LICENSE"]
        self.manifest.write_text(json.dumps(self.record), encoding="utf-8")
        (self.licenses / "Go-LICENSE").unlink()
        with self.assertRaisesRegex(SystemExit, "许可缺失"):
            self.check()


if __name__ == "__main__":
    unittest.main()
