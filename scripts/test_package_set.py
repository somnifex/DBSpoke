"""用临时合成文件验证构建记录，不需要操作系统安装器。"""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import package_set as packages


class CandidateSourceTest(unittest.TestCase):
    def test_git_checkout(self):
        with tempfile.TemporaryDirectory() as folder, patch.dict(os.environ):
            root = Path(folder)
            self.enterContext(patch.object(packages, "ROOT", root))
            for key in list(os.environ):
                if key.startswith("GIT_") or key == "GITHUB_SHA":
                    del os.environ[key]
            os.environ.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=root, text=True).strip()

            git("init", "--quiet")
            with self.assertRaisesRegex(SystemExit, "无法核对 Git"):
                packages.check_source()
            source = root / "main.rs"
            source.write_bytes(b"original")
            (root / ".gitignore").write_bytes(b"/target/")
            git("add", "main.rs", ".gitignore")
            git("-c", "user.name=fixture", "-c", "user.email=test@example.invalid", "commit", "-qm", "fixture")
            revision = git("rev-parse", "HEAD")
            os.environ["GITHUB_SHA"] = revision
            (root / "target").mkdir()
            (root / "target/package.deb").write_bytes(b"package")
            self.assertEqual(packages.check_source(), revision)
            extra = root / "extra.rs"
            extra.write_bytes(b"new")
            with self.assertRaisesRegex(SystemExit, "未跟踪"):
                packages.check_source()
            extra.unlink()
            source.write_bytes(b"changed")
            with self.assertRaisesRegex(SystemExit, "未提交"):
                packages.check_source()
            git("add", "main.rs")
            with self.assertRaisesRegex(SystemExit, "未提交"):
                packages.check_source()


class PackageSetTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.artifacts = self.root / "artifacts"
        self.enterContext(patch.object(packages, "ROOT", self.root))
        self.enterContext(patch.object(packages.subprocess, "check_output",
                                       side_effect=lambda args, **kw: "fixture" if args[1] == "rev-parse" else b""))
        self.enterContext(patch.dict(packages.os.environ, GITHUB_SHA="fixture"))
        config = self.root / "src-tauri/tauri.conf.json"
        config.parent.mkdir()
        config.write_text('{"version": "1.2.3"}', encoding="utf-8")
        (self.root / "package.json").write_bytes(b'{"version":"1.2.3"}')
        (self.root / "Cargo.toml").write_bytes(b'workspace.package.version = "1.2.3"')
        for name in ("src-tauri/Cargo.toml", "crates/core/Cargo.toml"):
            manifest = self.root / name
            manifest.parent.mkdir(parents=True, exist_ok=True)
            manifest.write_bytes(b'package.version.workspace = true')
        for name in packages.INPUTS:
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"test\r\n")
        (self.root / "package-lock.json").write_bytes(
            b'{"version":"1.2.3","packages":{"":{"version":"1.2.3"}}}\r\n'
        )
        packages.prepare_build()
        for ext, platform in packages.PLATFORMS.items():
            target = {'.exe': 'x64-setup', '.dmg': 'aarch64', '.deb': 'amd64'}[ext]
            package = self.artifacts / platform / f"DBSpoke_1.2.3_{target}{ext}"
            package.parent.mkdir(parents=True)
            package.write_bytes(platform.encode())
            with patch.object(packages.sys, "platform", platform):
                before = packages.describe(package, packages.checked_inputs())
                packages.record(package, "1.2.3", 'arm64' if platform == 'darwin' else 'amd64', before,
                                stdio_clients=packages.REQUIRED_STDIO_CLIENTS)
        self.deb = package

    def test_tag_must_match_before_recording_inputs(self):
        self.assertEqual(packages.prepare_build("v1.2.3"), "fixture")
        with self.assertRaisesRegex(SystemExit, "版本标签"):
            packages.prepare_build("v1.2.4")
        self.assertFalse((self.root / "target/build-inputs.json").exists())

    def test_v1_requires_only_windows_x64_with_complete_records(self):
        folder = self.artifacts / 'win32'
        with self.assertRaisesRegex(SystemExit, '各一份'):
            packages.verify_set(self.artifacts)
        with self.assertRaisesRegex(SystemExit, '各一份'):
            packages.verify_set(self.artifacts / 'linux')
        [record] = packages.verify_set(folder)['packages']
        self.assertEqual((record['platform'], record['arch']), ('win32', 'amd64'))
        self.assertEqual(record['stdioClients'], ['Codex CLI', 'MCP Inspector'])
        file = next(folder.glob('*.build.json'))
        details = json.loads(file.read_text(encoding='utf-8'))
        details['stdioClients'].pop()
        file.write_text(json.dumps(details), encoding='utf-8')
        with self.assertRaisesRegex(SystemExit, '双客户端'):
            packages.verify_set(folder)

    def test_complete_with_lf_or_crlf(self):
        (self.root / "Cargo.lock").write_bytes(b"test\n")
        result = packages.verify_set(self.artifacts, expected=packages.PLATFORMS)
        self.assertEqual({row["platform"] for row in result["packages"]}, {"darwin", "win32", "linux"})
        self.assertEqual(result["revision"], "fixture")
        self.assertEqual({p['platform']: p['arch'] for p in result['packages']},
                         {'win32': 'amd64', 'darwin': 'arm64', 'linux': 'amd64'})

    def test_client_evidence_required_on_each_platform(self):
        expected = ['Codex CLI', 'MCP Inspector']
        summary = packages.verify_set(self.artifacts, expected=packages.PLATFORMS)
        self.assertEqual([p['stdioClients'] for p in summary['packages']], [expected] * 3)
        for record in self.artifacts.rglob('*.build.json'):
            original = record.read_bytes()
            data = json.loads(original)
            try:
                for value in (None, [], expected[:1], expected[1:], ['Codex CLI'] * 2):
                    with self.subTest(record=record.name, clients=value):
                        if value is None:
                            data.pop('stdioClients')
                        else:
                            data['stdioClients'] = value
                        record.write_text(json.dumps(data), encoding='utf-8')
                        with self.assertRaisesRegex(SystemExit, '双客户端'):
                            packages.verify_set(self.artifacts, expected=packages.PLATFORMS)
            finally:
                record.write_bytes(original)

    def test_other_native_arch_cannot_replace_workflow_target(self):
        # 另一个架构的原生包可以独立验收，但不能替代工作流约定的目标。
        for ext, platform in packages.PLATFORMS.items():
            with self.subTest(platform=platform):
                original = next(self.artifacts.rglob('*' + ext))
                arch = 'amd64' if platform == 'darwin' else 'arm64'
                target = arch + ('-setup' if ext == '.exe' else '')
                replacement = original.with_name(f'DBSpoke_1.2.3_{target}{ext}')
                with tempfile.TemporaryDirectory() as temp:
                    folder = Path(temp)
                    for path in self.artifacts.rglob('*'):
                        if path.is_file() and not path.name.startswith(original.name):
                            (folder / path.name).write_bytes(path.read_bytes())
                    package = folder / replacement.name
                    package.write_bytes(arch.encode())
                    with patch.object(packages.sys, 'platform', platform):
                        before = packages.describe(package, packages.checked_inputs())
                        packages.record(package, '1.2.3', arch, before,
                                        stdio_clients=packages.REQUIRED_STDIO_CLIENTS)
                    with self.assertRaisesRegex(SystemExit, '工作流目标架构'):
                        packages.verify_set(folder, expected=packages.PLATFORMS)

    def test_mislabeled_binary(self):
        with patch.object(packages.sys, 'platform', 'linux'), self.assertRaisesRegex(SystemExit, '架构不符'):
            packages.record(self.deb, '1.2.3', 'arm64', packages.describe(self.deb, packages.checked_inputs()),
                            stdio_clients=packages.REQUIRED_STDIO_CLIENTS)

    def test_invalid_package_path(self):
        inputs = packages.checked_inputs()
        unknown = self.deb.with_suffix('.zip')
        unknown.write_bytes(b'fixture')
        directory = self.deb.parent / 'DBSpoke_1.2.3_x64.exe'
        directory.mkdir()
        for path in (unknown, directory, self.deb.with_suffix('.dmg')):
            with self.subTest(path=path), self.assertRaisesRegex(SystemExit, '安装包文件'):
                packages.describe(path, inputs)

    def test_unknown_architecture(self):
        unknown = self.deb.with_name('DBSpoke_1.2.3_unknown.deb')
        unknown.write_bytes(b'fixture')
        with self.assertRaisesRegex(SystemExit, '目标架构'):
            packages.describe(unknown, packages.build_inputs())

    def test_other_workflow_revision(self):
        with patch.dict(packages.os.environ, GITHUB_SHA="different"):
            with self.assertRaisesRegex(SystemExit, "工作流提交"):
                packages.verify_set(self.artifacts, expected=packages.PLATFORMS)

    def test_driver_module_changes_between_platforms(self):
        # 模拟某个平台的 Go 模块配置与汇总机不同，原有 go.sum 不变。
        for name in ("drivers/gaussdb/go.mod", "drivers/gaussdb/third_party/go-irisnative/go.mod"):
            with self.subTest(name=name):
                path = self.root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"module fixture/changed\n")
                try:
                    packages.prepare_build()
                    with patch.object(packages.sys, "platform", "linux"):
                        before = packages.describe(self.deb, packages.checked_inputs())
                        packages.record(self.deb, "1.2.3", "amd64", before,
                                        stdio_clients=packages.REQUIRED_STDIO_CLIENTS)
                finally:
                    path.write_bytes(b"test\n")
                    packages.prepare_build()
                with self.assertRaisesRegex(SystemExit, "构建记录"):
                    packages.verify_set(self.artifacts, expected=packages.PLATFORMS)

    def test_version_mismatch(self):
        for name, data in [
            ("package.json", b'{"version":"1.2.4"}'),
            ("package-lock.json", b'{"version":"1.2.4","packages":{"":{"version":"1.2.3"}}}'),
            ("package-lock.json", b'{"version":"1.2.3","packages":{"":{"version":"1.2.4"}}}'),
            ("Cargo.toml", b'workspace.package.version = "1.2.4"'),
            ("src-tauri/Cargo.toml", b'package.version = "1.2.4"'),
            ("crates/core/Cargo.toml", b'package.version = "1.2.4"'),
        ]:
            with self.subTest(name=name, data=data):
                path = self.root / name
                original = path.read_bytes()
                try:
                    path.write_bytes(data)
                    with self.assertRaisesRegex(SystemExit, "与 Tauri 版本"):
                        packages.verify_set(self.artifacts, expected=packages.PLATFORMS)
                finally:
                    path.write_bytes(original)

    def test_invalid_version_input(self):
        (self.root / "package-lock.json").write_bytes(b'invalid')
        with self.assertRaisesRegex(SystemExit, "无法读取版本文件 package-lock.json"):
            packages.build_inputs()

    def test_changed_lock(self):
        for name in packages.INPUTS:
            path = self.root / name
            original = path.read_bytes()
            path.write_bytes(original + b" ")
            with self.subTest(name=name), self.assertRaisesRegex(SystemExit, "构建记录"):
                packages.verify_set(self.artifacts, expected=packages.PLATFORMS)
            path.write_bytes(original)

    def test_mixed_records(self):
        record = self.deb.with_suffix(".deb.build.json")
        data = json.loads(record.read_text(encoding="utf-8"))
        for key in ("revision", "version", "platform", "arch", "file", "sha256"):
            record.write_text(json.dumps({**data, key: "different"}), encoding="utf-8")
            with self.subTest(key=key), self.assertRaisesRegex(SystemExit, "构建记录"):
                packages.verify_set(self.artifacts, expected=packages.PLATFORMS)

    def test_wrong_version(self):
        with self.assertRaisesRegex(SystemExit, "版本"):
            packages.record(self.deb, "1.2.4", "amd64", packages.describe(self.deb, packages.checked_inputs()),
                            stdio_clients=packages.REQUIRED_STDIO_CLIENTS)

    def test_preflight_is_required_and_invalidated_on_failure(self):
        path = self.root / "target/build-inputs.json"
        path.write_bytes(b"invalid")
        with self.assertRaisesRegex(SystemExit, "--check-source"):
            packages.checked_inputs()
        packages.prepare_build()
        with patch.dict(os.environ, GITHUB_SHA="another"), self.assertRaisesRegex(SystemExit, "工作流提交"):
            packages.prepare_build()
        with self.assertRaisesRegex(SystemExit, "--check-source"):
            packages.checked_inputs()

    def test_build_changes_before_verification(self):
        with patch.object(packages, 'check_source', return_value='another'), self.assertRaisesRegex(SystemExit, '构建前记录'):
            packages.checked_inputs()
        (self.root / 'Cargo.lock').write_bytes(b'changed')
        with self.assertRaisesRegex(SystemExit, '构建前记录'):
            packages.checked_inputs()

    def test_package_changes_during_verification(self):
        before = packages.describe(self.deb, packages.checked_inputs())
        files = [self.deb.with_name(self.deb.name + suffix) for suffix in ('.build.json', '.sha256')]
        for path in files:
            path.unlink()
        self.deb.write_bytes(b'replaced')
        with patch.object(packages.sys, 'platform', 'linux'), self.assertRaisesRegex(SystemExit, '验包期间'):
            packages.record(self.deb, '1.2.3', 'amd64', before,
                            stdio_clients=packages.REQUIRED_STDIO_CLIENTS)
        self.assertFalse(any(path.exists() for path in files))

    def test_changed_package(self):
        self.deb.write_bytes(b"changed")
        with self.assertRaisesRegex(SystemExit, "构建记录"):
            packages.verify_set(self.artifacts, expected=packages.PLATFORMS)

    def test_changed_or_missing_checksum(self):
        checksum = self.deb.with_suffix(".deb.sha256")
        checksum.write_text("changed", encoding="ascii")
        with self.assertRaisesRegex(SystemExit, "校验文件"):
            packages.verify_set(self.artifacts, expected=packages.PLATFORMS)
        checksum.unlink()
        with self.assertRaisesRegex(SystemExit, "一一对应"):
            packages.verify_set(self.artifacts, expected=packages.PLATFORMS)

    def test_extra_or_missing_package(self):
        duplicate = self.deb.with_name("another.deb")
        duplicate.write_bytes(b"extra")
        with self.assertRaisesRegex(SystemExit, "各一份"):
            packages.verify_set(self.artifacts, expected=packages.PLATFORMS)
        duplicate.unlink()
        self.deb.unlink()
        with self.assertRaisesRegex(SystemExit, "各一份"):
            packages.verify_set(self.artifacts, expected=packages.PLATFORMS)


if __name__ == "__main__":
    unittest.main()
