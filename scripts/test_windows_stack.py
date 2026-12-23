"""离线检查包内程序架构和 Windows 主线程栈约束。"""

import json
from pathlib import Path
import runpy
import struct
import tempfile
import unittest
from unittest.mock import patch


verifier = runpy.run_path(str(Path(__file__).with_name("verify-package.py")))
check_stack = verifier['check_windows_stack']
check_arch = verifier['check_architecture']


class PackagedProgramTest(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.build = root / 'build'
        self.build.mkdir()
        self.desktop = root / 'dbspoke'
        self.mcp = root / 'dbspoke-mcp'
        self.mcp.write_bytes(b'mcp')
        (self.build / self.mcp.name).write_bytes(b'mcp')
        self.original = self.build / self.desktop.name
        self.original.write_bytes(b'prefix__TAURI_BUNDLE_TYPE_VAR_UNKsuffix')

    def check(self, system):
        verifier['check_programs'](self.build, self.desktop, self.mcp, system)

    def test_old_program_and_old_build_must_match_current_lazy_chunks(self):
        assets = self.build / 'assets'
        assets.mkdir()
        self.desktop.write_bytes(b'/assets/index-a.js /assets/index-b.css /assets/AgentSettings-old.js')
        self.original.write_bytes(self.desktop.read_bytes())
        self.check('win32')
        check = verifier['check_frontend']
        with self.assertRaisesRegex(SystemExit, '缺少脚本或样式'):
            check(self.build, self.desktop)
        for name in ('index-a.js', 'index-b.css', 'AgentSettings-old.js'):
            (assets / name).write_bytes(b'fixture')
        with self.assertRaisesRegex(SystemExit, '缺少标志'):
            check(self.build, self.desktop)
        for name in ('dbspoke.svg', 'dbspoke-full.svg', 'dbspoke-dark.svg'):
            (self.build / name).write_bytes(b'fixture')
            with self.desktop.open('ab') as output:
                output.write(b' /' + name.encode())
        check(self.build, self.desktop)
        (assets / 'AgentSettings-old.js').rename(assets / 'AgentSettings-new.js')
        with self.assertRaisesRegex(SystemExit, 'AgentSettings-new'):
            check(self.build, self.desktop)

    def test_original_and_platform_marker(self):
        source = self.original.read_bytes()
        for system, marker in [('win32', b'NSS'), ('linux', b'DEB')]:
            with self.subTest(system=system):
                self.desktop.write_bytes(source)
                self.check(system)
                self.desktop.write_bytes(source.replace(b'UNK', marker))
                self.check(system)
                self.assertEqual(self.original.read_bytes(), source)

    def test_reject_other_changes(self):
        source = self.original.read_bytes()
        patched = source.replace(b'UNK', b'NSS')
        for change in (source.replace(b'UNK', b'DEB'), patched + b'!', patched[:-1],
                       b'X' + patched[1:], patched[:-1] + b'X'):
            with self.subTest(change=change), self.assertRaisesRegex(SystemExit, '桌面程序'):
                self.desktop.write_bytes(change)
                self.check('win32')

    def test_no_guessing_at_marker_location(self):
        for source in (b'abcUNKdef', self.original.read_bytes() * 2):
            self.original.write_bytes(source)
            self.desktop.write_bytes(source.replace(b'UNK', b'NSS', 1))
            with self.assertRaisesRegex(SystemExit, '唯一定位'):
                self.check('win32')


class UnixArchitectureTest(unittest.TestCase):
    def elf(self, machine):
        image = bytearray(256)
        image[:6] = b'\x7fELF\x02\x01'
        struct.pack_into('<H', image, 18, machine)
        struct.pack_into('<QQ', image, 32, 64, 192)
        struct.pack_into('<HHHHH', image, 52, 64, 56, 1, 64, 1)
        struct.pack_into('<IIQQQQQQ', image, 64, 1, 5, 0, 0, 0, 192, 192, 4096)
        return image

    def test_elf_machine(self):
        binary = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'dbspoke-mcp'
        for machine, arch in ((62, 'amd64'), (183, 'arm64')):
            header = self.elf(machine)
            binary.write_bytes(header)
            check_arch(binary, 'linux', arch)
            with self.assertRaisesRegex(SystemExit, '架构'):
                check_arch(binary, 'linux', 'amd64' if arch == 'arm64' else 'arm64')
        for invalid in (header[:20], bytes(64), header[:4] + b'\x01' + header[5:]):
            binary.write_bytes(invalid)
            with self.assertRaisesRegex(SystemExit, 'ELF'):
                check_arch(binary, 'linux', 'arm64')

    def test_truncated_elf(self):
        binary = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'dbspoke-mcp'
        image = self.elf(62)
        for length in (64, 119, 191, 255):
            binary.write_bytes(image[:length])
            with self.subTest(length=length), self.assertRaisesRegex(SystemExit, 'ELF'):
                check_arch(binary, 'linux', 'amd64')
        # 允许无节表的程序，但加载段仍须完整。
        struct.pack_into('<Q', image, 40, 0)
        struct.pack_into('<HH', image, 58, 0, 0)
        binary.write_bytes(image[:192])
        check_arch(binary, 'linux', 'amd64')
        binary.write_bytes(image[:191])
        with self.assertRaisesRegex(SystemExit, 'ELF'):
            check_arch(binary, 'linux', 'amd64')

    def test_zero_filled_dynamic_segment(self):
        binary = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'dbspoke-mcp'
        image = self.elf(62)
        struct.pack_into('<H', image, 56, 2)
        struct.pack_into('<IIQQQQQQ', image, 120, 2, 4, 256, 0, 0, 32, 32, 8)
        image.extend(struct.pack('<QQQQ', 1, 42, 0, 0))
        binary.write_bytes(image)
        check_arch(binary, 'linux', 'amd64')
        binary.write_bytes(image[:256] + bytes(32))
        with self.assertRaisesRegex(SystemExit, '动态段'):
            check_arch(binary, 'linux', 'amd64')

    def test_deb_install_identity(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        config = json.loads((verifier['ROOT'] / 'src-tauri/tauri.conf.json').read_text(encoding='utf-8'))
        bundle = config['bundle']
        package = root / f"DBSpoke_{config['version']}_amd64.deb"
        entry = root / 'usr/share/applications/DBSpoke.desktop'
        entry.parent.mkdir(parents=True)
        entry.write_text('Exec=dbspoke\nType=Application\nName=DBSpoke\nCategories=Development;\n'
                         f"Comment={bundle['shortDescription']}\n", encoding='utf-8')
        fields = {'Version': config['version'], 'Architecture': 'amd64', 'Package': 'db-spoke',
                  'Description': bundle['shortDescription'] + ' ' + bundle['longDescription']}
        check = verifier['check_identity']
        args = (package, root / 'usr/bin/dbspoke', root / 'usr/lib/DBSpoke', 'release')
        with patch('sys.platform', 'linux'), patch('platform.machine', return_value='x86_64'), \
                patch('subprocess.check_output', side_effect=lambda cmd, **kw: fields[cmd[-1]]):
            self.assertEqual(check(*args), config['version'])
            for key, value in [('Architecture', 'arm64'), ('Architecture', 'all'), ('Package', 'other')]:
                with self.subTest(key=key, value=value), patch.dict(fields, {key: value}):
                    with self.assertRaisesRegex(SystemExit, 'DEB'):
                        check(*args)

    def test_macos_native_slice(self):
        binary = Path('DBSpoke.app/Contents/MacOS/dbspoke')
        with patch('subprocess.check_output', return_value='x86_64 arm64\n') as lipo:
            check_arch(binary, 'darwin', 'arm64')
            lipo.assert_called_once_with(['lipo', '-archs', binary], text=True)
            check_arch(binary, 'darwin', 'amd64')
            lipo.return_value = 'x86_64\n'
            with self.assertRaisesRegex(SystemExit, '架构'):
                check_arch(binary, 'darwin', 'arm64')


class WindowsStackTest(unittest.TestCase):
    def setUp(self):
        self.desktop = Path(self.enterContext(tempfile.TemporaryDirectory())) / "dbspoke.exe"
        self.header = bytearray(128 + 104)
        self.header[:2] = b"MZ"
        struct.pack_into("<I", self.header, 60, 128)
        self.header[128:132] = b"PE\0\0"
        struct.pack_into("<H", self.header, 128 + 20, 240)
        struct.pack_into("<H", self.header, 128 + 24, 0x20B)
        struct.pack_into("<Q", self.header, 128 + 96, 8 * 1024 * 1024)

    def test_desktop_reserve(self):
        self.desktop.write_bytes(self.header)
        check_stack(self.desktop)

    def test_pe_machine(self):
        for machine, arch in ((0x8664, 'amd64'), (0xAA64, 'arm64')):
            struct.pack_into('<H', self.header, 128 + 4, machine)
            self.desktop.write_bytes(self.header)
            check_arch(self.desktop, 'win32', arch)
            with self.assertRaisesRegex(SystemExit, '架构'):
                check_arch(self.desktop, 'win32', 'amd64' if arch == 'arm64' else 'arm64')

    def test_default_reserve(self):
        struct.pack_into("<Q", self.header, 128 + 96, 1024 * 1024)
        self.desktop.write_bytes(self.header)
        with self.assertRaisesRegex(SystemExit, "1048576"):
            check_stack(self.desktop)

    def test_invalid_headers(self):
        for offset in (0, 60, 128, 148, 152):
            with self.subTest(offset=offset):
                header = self.header.copy()
                header[offset] = 0
                self.desktop.write_bytes(header)
                with self.assertRaises(SystemExit):
                    check_stack(self.desktop)
        for end in (63, 128 + 103):
            with self.subTest(end=end):
                self.desktop.write_bytes(self.header[:end])
                with self.assertRaises(SystemExit):
                    check_stack(self.desktop)
