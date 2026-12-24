"""核对本平台安装包的程序及资源，并对随包 MCP 运行临时工作区测试。"""

import argparse
from contextlib import contextmanager
import hashlib
import json
import mmap
import os
from pathlib import Path
import platform
import plistlib
import re
import secrets
import shutil
import stat
import struct
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]


@contextmanager
def unpack(package, destination):
    if sys.platform == "win32" and package.suffix == ".exe":
        seven_zip = shutil.which("7z") or str(Path(os.environ["ProgramFiles"]) / "7-Zip/7z.exe")
        subprocess.run([seven_zip, "x", str(package), f"-o{destination}", "-y"], check=True)
        check_nsis_plugins(destination)
        yield destination / "dbspoke.exe", destination
    elif sys.platform == "linux" and package.suffix == ".deb":
        subprocess.run(["dpkg-deb", "-x", package, destination], check=True)
        yield destination / "usr/bin/dbspoke", destination / "usr/lib/DBSpoke"
    elif sys.platform == "darwin" and package.suffix == ".dmg":
        mount = destination / "volume"
        mount.mkdir()
        subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mount, package], check=True)
        try:
            contents = mount / "DBSpoke.app/Contents"
            with (contents / "Info.plist").open("rb") as info:
                executable = plistlib.load(info)["CFBundleExecutable"]
            yield contents / "MacOS" / executable, contents / "Resources"
        finally:
            subprocess.run(["hdiutil", "detach", mount], check=True)
    else:
        raise SystemExit(f"请在对应的目标系统上核对 {package.name}")


def digest(path, *, allow_empty=False):
    if not path.is_file() or (not allow_empty and not path.stat().st_size):
        raise SystemExit(f"缺少文件或文件为空 {path}")
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def check_frontend(dist, desktop):
    """检查 Tauri 嵌入的 Vite 资源名，避免旧程序与旧构建副本一起通过比对。"""
    assets = sorted(path for path in (dist / 'assets').rglob('*')
                    if path.is_file() and path.suffix in ('.js', '.css'))
    if not {'.js', '.css'}.issubset({path.suffix for path in assets}):
        raise SystemExit('前端构建缺少脚本或样式，请重新构建')
    for name in ('dbspoke.svg', 'dbspoke-full.svg', 'dbspoke-dark.svg'):
        path = dist / name
        if not path.is_file() or not path.stat().st_size:
            raise SystemExit(f'前端构建缺少标志 {name}')
        assets.append(path)
    with desktop.open('rb') as source, mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as image:
        for path in assets:
            name = path.relative_to(dist).as_posix()
            if not path.stat().st_size or image.find(name.encode('utf-8')) < 0:
                raise SystemExit(f'桌面程序与前端构建不一致，请核对 {name}')
    print(f'核对通过 {len(assets)} 个前端脚本、样式与标志的资源名', flush=True)


def check_programs(build, desktop, mcp, system):
    """核对未签名 NSIS 和 DEB 中的两份程序，允许 Tauri 写入包类型。"""
    marker = b'__TAURI_BUNDLE_TYPE_VAR_'
    bundle = {'win32': b'NSS', 'linux': b'DEB'}[system]
    if digest(build / mcp.name) != digest(mcp):
        raise SystemExit('包内 MCP 与本次构建不一致')

    original = build / desktop.name
    if not original.is_file() or not original.stat().st_size:
        raise SystemExit(f'缺少桌面构建产物 {original}')
    with original.open('rb') as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image:
        expected = hashlib.sha256(image)
        actual = digest(desktop)
        if actual != expected.hexdigest():
            # 仅允许一个完整的 UNK 标记变为本平台标记。其余字节均纳入摘要。
            offset = image.find(marker + b'UNK')
            if offset < 0 or image.find(marker + b'UNK', offset + 1) >= 0:
                raise SystemExit('桌面程序不同且无法唯一定位 Tauri 包类型标记')
            start = offset + len(marker)
            with memoryview(image) as view:
                expected = hashlib.sha256(view[:start])
                expected.update(bundle)
                expected.update(view[start + len(bundle):])
            if actual != expected.hexdigest():
                raise SystemExit('包内桌面程序与本次构建不一致')
    print('核对通过包内桌面程序和 MCP 与本次构建一致', flush=True)


def read_pe_header(desktop):
    with desktop.open("rb") as source:
        header = source.read(64)
        if len(header) != 64 or header[:2] != b"MZ":
            raise SystemExit(f"无法读取 {desktop.name} 的 DOS 头")
        source.seek(struct.unpack_from("<I", header, 60)[0])
        pe = source.read(104)
    if (len(pe) != 104 or pe[:4] != b"PE\0\0" or struct.unpack_from("<H", pe, 20)[0] < 80
            or struct.unpack_from("<H", pe, 24)[0] != 0x20B):
        raise SystemExit(f"{desktop.name} 缺少有效的 PE32+ 可选头")
    return pe


def check_windows_stack(desktop):
    # Windows x64 的 PE32+ 可选头在偏移 72 处记录入口线程栈预留。
    pe = read_pe_header(desktop)
    reserve = struct.unpack_from("<Q", pe, 24 + 72)[0]
    if reserve < 8 * 1024 * 1024:
        raise SystemExit(f"Windows 桌面程序主线程栈预留仅 {reserve} 字节，需至少 8 MiB")
    print(f"核对通过 Windows 桌面主线程栈预留 {reserve} 字节", flush=True)


def elf_machine(binary):
    # 中断的复制可能留下完整的文件头。启动程序前先核对表和各段的文件范围。
    with binary.open('rb') as source:
        size = os.fstat(source.fileno()).st_size
        header = source.read(64)
        if len(header) != 64 or header[:6] != b'\x7fELF\x02\x01':
            raise SystemExit(f'{binary.name} 缺少有效的 64 位小端 ELF 头')
        phoff, shoff = struct.unpack_from('<QQ', header, 32)
        ehsize, phsize, phnum, shsize, shnum = struct.unpack_from('<5H', header, 52)
        if ehsize != 64 or phsize != 56 or not phnum or phoff < 64 or phoff + phsize * phnum > size:
            raise SystemExit(f'{binary.name} 的 ELF 程序头表不完整')
        if (shoff or shnum) and (shoff < 64 or shsize != 64 or shoff + shsize * max(1, shnum) > size):
            raise SystemExit(f'{binary.name} 的 ELF 节头表不完整')
        for index in range(phnum):
            source.seek(phoff + index * phsize)
            segment = source.read(phsize)
            offset, length = struct.unpack_from('<Q16xQ', segment, 8)
            if length and offset + length > size:
                raise SystemExit(f'{binary.name} 的 ELF 程序段不完整')
            # 静态程序可以没有 PT_DYNAMIC。动态程序的首项不能直接是结束标记 DT_NULL。
            if struct.unpack_from('<I', segment)[0] == 2:
                source.seek(offset)
                if length < 16 or length % 16 or not int.from_bytes(source.read(8), 'little'):
                    raise SystemExit(f'{binary.name} 的 ELF 动态段为空或不完整')
        return struct.unpack_from('<H', header, 18)[0]


def check_architecture(binary, system, arch):
    if system == 'win32':
        machine = struct.unpack_from('<H', read_pe_header(binary), 4)[0]
        actual = {0x8664: 'amd64', 0xAA64: 'arm64'}.get(machine)
    elif system == 'linux':
        actual = {62: 'amd64', 183: 'arm64'}.get(elf_machine(binary))
    elif system == 'darwin':
        # 同时支持单架构程序和含当前原生架构的通用程序。
        slices = subprocess.check_output(['lipo', '-archs', binary], text=True).split()
        actual = arch if {'amd64': 'x86_64', 'arm64': 'arm64'}[arch] in slices else None
    else:
        raise SystemExit(f'未识别的平台 {system}')
    if actual != arch:
        raise SystemExit(f'{binary.name} 与目标架构 {arch} 不符')


def check_identity(package, desktop, resources, profile):
    config = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    if sys.platform == "win32":
        check_windows_stack(desktop)

        def product_version(path):
            return subprocess.check_output(
                ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
                 "(Get-Item -LiteralPath $env:DBSPOKE_PACKAGE_FILE).VersionInfo.ProductVersion"],
                env=dict(os.environ, DBSPOKE_PACKAGE_FILE=str(path)), text=True, timeout=20,
            ).strip()

        version = product_version(desktop)
        if product_version(package) != version or product_version(desktop.with_name("dbspoke-mcp.exe")) != version:
            raise SystemExit("安装程序、桌面程序和 MCP 版本不一致")
    elif sys.platform == "darwin":
        with (resources.parent / "Info.plist").open("rb") as info:
            metadata = plistlib.load(info)
        if metadata.get("CFBundleIdentifier") != config["identifier"]:
            raise SystemExit("macOS 应用标识与打包配置不一致")
        version = metadata["CFBundleShortVersionString"]
    else:
        def field(name):
            return subprocess.check_output(["dpkg-deb", "-f", package, name], encoding="utf-8").strip()

        if field("Package") != "db-spoke" or field("Architecture") != native_arch():
            raise SystemExit("DEB 软件包名或安装架构不符")
        version = field("Version")
        description = " ".join(field("Description").split())
        for key in ("shortDescription", "longDescription"):
            if config["bundle"][key] not in description:
                raise SystemExit(f"DEB 软件说明缺少 {key}")
        entry = resources.parents[1] / "share/applications/DBSpoke.desktop"
        lines = entry.read_text(encoding="utf-8").splitlines()
        required = {"Exec=dbspoke", "Type=Application", f"Name={config['productName']}",
                    f"Comment={config['bundle']['shortDescription']}"}
        if not required.issubset(lines) or not any(line.startswith("Categories=Development;") for line in lines):
            raise SystemExit("DEB 桌面入口或开发工具分类不符")
    if not version or not package.name.startswith(f"{config['productName']}_{version}_"):
        raise SystemExit("包名和应用版本不一致")
    if profile == "release" and version != config["version"]:
        raise SystemExit("正式包版本与打包配置不一致")
    print(f"核对通过 {config['productName']} {version} · {profile}", flush=True)
    return version


def check_profile(binary, profile):
    # 仅调试版编译了工作区覆盖路径。运行任何测试程序之前，先排除选错构建的情况。
    with binary.open("rb") as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as image:
        has_test_path = image.find(b"DBSPOKE_TEST_WORKSPACE_DIR") != -1
    if has_test_path != (profile == "debug"):
        raise SystemExit(f"{binary.name} 的调试工作区标记和 {profile} 不符")


def native_arch():
    machine = platform.machine().lower()
    return {'x86_64': 'amd64', 'aarch64': 'arm64'}.get(machine, machine)


def check_go_licenses(source, packaged):
    # 构建时根据实际链接的模块生成。交叉构建时清单、程序与许可必须来自同一目标。
    path = source / 'licenses.json'
    if not path.is_file():
        raise SystemExit('缺少 Go 驱动许可清单，请重新运行 scripts/build-gaussdb.ps1')
    record = json.loads(path.read_text(encoding='utf-8-sig'))
    system = 'windows' if sys.platform == 'win32' else sys.platform
    arch = native_arch()
    if (record['os'], record['arch']) != (system, arch):
        raise SystemExit('Go 驱动许可清单的构建目标与当前平台不一致')
    binary = 'dbspoke-gaussdb.exe' if system == 'windows' else 'dbspoke-gaussdb'
    if record['sha256'] != digest(packaged / binary):
        raise SystemExit('Go 驱动与生成许可清单时的二进制不一致')
    licenses = packaged / 'licenses'
    actual = {item.relative_to(licenses).as_posix(): digest(item) for item in licenses.rglob('*') if item.is_file()}
    expected = record['licenses']
    if not {'Go-LICENSE', 'Go-PATENTS'}.issubset(expected) or actual != expected:
        changed = sorted(k for k in actual.keys() | expected.keys() if actual.get(k) != expected.get(k))
        raise SystemExit(f'Go 驱动许可缺失、多余或内容不同 {changed}')
    print(f'核对通过 Go 驱动 {system}/{arch} 和 {len(actual)} 份许可', flush=True)


def check_oracle_runtime(source, packaged):
    def inventory(worker):
        root = worker / "_internal"
        files = {}
        for path in root.rglob("*"):
            if path.is_file():
                # PyInstaller 会保留空的 py.typed 等标记文件。逐字节核对，包含空文件。
                with path.open("rb") as stream:
                    files[path.relative_to(root).as_posix()] = hashlib.file_digest(stream, "sha256").digest()
            elif path.is_symlink() and not path.exists():
                raise SystemExit(f"Oracle 运行库链接失效 {path}")
        if not any((root / name).stat().st_size for name in files):
            raise SystemExit(f"缺少 Oracle 运行库或运行库为空 {root}")
        return files

    expected = inventory(source)
    actual = inventory(packaged)
    for name in sorted(expected.keys() | actual.keys()):
        if name not in actual:
            raise SystemExit(f"包内缺少 Oracle 运行库文件 {name}")
        if name not in expected:
            raise SystemExit(f"包内多出 Oracle 运行库文件 {name}")
        if expected[name] != actual[name]:
            raise SystemExit(f"Oracle 运行库内容不一致 {name}")
    print(f"核对通过 Oracle 运行库 {len(expected)} 个文件", flush=True)


# 独立于构建目录，避免构建和打包同时漏掉同一份许可。
DRIVER_NOTICES = {
    'oracle': (
        'CPython.txt', 'OpenSSL.txt', 'OpenSSL-NOTICE.txt', 'cffi/LICENSE',
        'cryptography/LICENSE', 'cryptography/LICENSE.APACHE', 'cryptography/LICENSE.BSD',
        'oracledb/LICENSE.txt', 'oracledb/NOTICE.txt', 'oracledb/THIRD_PARTY_LICENSES.txt',
        'pyinstaller/COPYING.txt',
    ),
    'gbase8s': ('informix-odbc-Apache-2.0.txt', 'nlohmann-json-MIT.txt', 'README.md'),
}


def check_resource_inventory(resources, expected):
    # Go 清单按链接模块生成，Oracle 的 _internal 已单独逐文件核对。
    for driver, names in DRIVER_NOTICES.items():
        for name in names:
            path = f'{driver}/licenses/{name}'
            if path not in expected:
                raise SystemExit(f'构建输入缺少驱动许可 {path}')
    for folder in ('licenses', 'skills', 'oracle', 'gaussdb', 'gbase8s', 'gstreamer-1.0'):
        for item in (resources / folder).rglob('*'):
            relative = item.relative_to(resources).as_posix()
            if sys.platform == 'linux' and relative == 'gstreamer-1.0/libgsttauriasset.so':
                continue  # 已按随包声明中的摘要核对。
            if relative.startswith('oracle/_internal/') or item.is_dir():
                continue
            if relative not in expected:
                raise SystemExit(f'包内多出未登记的资源 {relative}')
    for target, source in expected.items():
        if digest(resources / target) != digest(source):
            raise SystemExit(f'包内文件与构建输入不一致 {target}')


def check_rust_licenses(report):
    # 与生成许可报告时相同的原生目标与功能。排除测试依赖和两个自有包。
    tree = subprocess.check_output([
        'cargo', 'tree', '--locked', '--offline', '-p', 'dbspoke', '--features', 'tauri/custom-protocol',
        '--edges', 'normal,build', '--prefix', 'none', '--format', '{p}', '--color', 'never',
    ], cwd=ROOT, encoding='utf-8')
    expected = set()
    for line in tree.splitlines():
        match = re.fullmatch(r'(\S+) v(\S+)(?: .*)?', line)
        if not match:
            raise SystemExit(f'无法识别 Cargo 依赖行 {line}')
        if match[1] not in ('dbspoke', 'dbspoke-core'):
            expected.add(match.groups())
    actual = set(re.findall(r'href="https://crates.io/crates/([^/"\s]+)/([^/"\s]+)"',
                            report.read_text(encoding='utf-8')))
    if not expected or actual != expected:
        raise SystemExit(f'Rust 许可报告与依赖树不一致，缺少 {sorted(expected - actual)}，多出 {sorted(actual - expected)}')
    print(f'核对通过 Rust 许可报告的 {len(actual)} 个第三方包和版本组合', flush=True)


def check_nsis_plugins(resources):
    # 这些文件只在安装时展开，不属于安装目录清单。先核对声明，再使用其中的摘要。
    notice = resources / 'licenses/nsis-3.13-NOTICES.txt'
    if digest(notice) != digest(ROOT / 'scripts' / notice.name):
        raise SystemExit('NSIS 许可声明与构建输入不一致')
    entries = re.findall(r'^SHA-256  ([0-9a-f]{64})  (\S+\.dll)$',
                         notice.read_text(encoding='utf-8'), re.MULTILINE)
    expected = {name: sha for sha, name in entries}
    required = {'nsDialogs.dll', 'NSISdl.dll', 'nsis_tauri_utils.dll', 'StartMenu.dll', 'System.dll'}
    if expected.keys() != required or len(entries) != len(required):
        raise SystemExit('NSIS 插件摘要清单不完整或有重复项')
    artwork = ROOT / 'src-tauri/installer'
    expected['modern-header.bmp'] = digest(artwork / 'header.bmp')
    expected['modern-wizard.bmp'] = digest(artwork / 'sidebar.bmp')
    folder = resources / '$PLUGINSDIR'
    if not folder.is_dir() or folder.is_symlink() or folder.is_junction():
        raise SystemExit('缺少普通的 NSIS 插件目录')
    actual = {path.name for path in folder.iterdir()}
    if actual != expected.keys():
        raise SystemExit(f'NSIS 临时文件缺少 {sorted(expected.keys() - actual)}，多出 {sorted(actual - expected.keys())}')
    for name, sha in expected.items():
        path = folder / name
        if path.is_symlink() or digest(path) != sha:
            raise SystemExit(f'NSIS 临时文件与声明或素材不符 {name}')
    print(f'核对通过 NSIS 的 {len(entries)} 个插件和两张安装位图', flush=True)


def check_resources(resources, profile):
    expected = {}
    for config in ("tauri.conf.json", "tauri.licenses.conf.json"):
        source = ROOT / "src-tauri" / config
        bundle = json.loads(source.read_text(encoding="utf-8"))["bundle"]
        for name, target in bundle["resources"].items():
            expected[target] = source.parent / name
    for target in (
        "licenses/LICENSE", "licenses/NOTICE", "skills/dbspoke-read/SKILL.md",
        "licenses/third-party-frontend.md", "licenses/third-party-rust.html",
        "licenses/tauri-plugin-dialog-MIT.txt", "licenses/duckdb-2.0.1-NOTICES.txt",
        "licenses/tin-sqlx-dameng-0.1.1-NOTICES.md", "licenses/nsis-3.13-NOTICES.txt",
    ):
        if target not in expected:
            raise SystemExit(f"打包配置缺少必需资源 {target}")

    drivers = {
        "oracle": ROOT / "target/oracle-worker/dbspoke-oracle",
        "gaussdb": ROOT / "target" / profile / "gaussdb",
        "gbase8s": ROOT / "target" / profile / "gbase8s",
    }
    check_go_licenses(drivers['gaussdb'], resources / 'gaussdb')
    check_oracle_runtime(drivers["oracle"], resources / "oracle")
    for name, source in drivers.items():
        executable = f"dbspoke-{name}" + (".exe" if sys.platform == "win32" else "")
        expected[f"{name}/{executable}"] = source / executable
        licenses = [item for item in (source / "licenses").rglob("*") if item.is_file()]
        if not licenses:
            raise SystemExit(f"缺少驱动许可证 {source}")
        for item in licenses:
            expected[f"{name}/{item.relative_to(source).as_posix()}"] = item
    if sys.platform == "linux":
        notice = "gst-plugin-tauri-0.0.2-NOTICES.txt"
        path = ROOT / "scripts" / notice
        expected[f"licenses/{notice}"] = path
        hashes = [line.split()[1] for line in path.read_text(encoding="utf-8").splitlines() if line.startswith("SHA-256 ")]
        plugin = 'gstreamer-1.0/libgsttauriasset.so'
        if hashes != [digest(resources / plugin)]:
            raise SystemExit("GStreamer 插件与发布许可记录中的 SHA-256 不一致")
    check_resource_inventory(resources, expected)
    print(f"核对通过 {len(expected)} 份驱动程序、资源和许可证", flush=True)


def check_workspace_refusal(mcp):
    from workspace_cases import REFUSALS, create_fixture

    # 显式指定隔离路径，正式构建也不会访问默认工作区。
    with tempfile.TemporaryDirectory(prefix="dbspoke-unknown-") as directory:
        token = secrets.token_hex(32)
        for case, reason in (("missing", "未找到本机工作区"), *REFUSALS):
            path = Path(directory).resolve() / case / "workspace.sqlite3"
            path.parent.mkdir()
            if case != "missing":
                create_fixture(path, case)
            before = path.read_bytes() if path.exists() else None
            try:
                result = subprocess.run(
                    [mcp, path, "fixture"], env=dict(os.environ, DBSPOKE_AGENT_TOKEN=token),
                    stdin=subprocess.DEVNULL, capture_output=True, timeout=15,
                )
            except subprocess.TimeoutExpired:
                raise SystemExit(f"MCP 拒绝工作区超时 {case}") from None
            error = result.stderr.decode("utf-8", errors="replace")
            if result.returncode != 1 or result.stdout or reason not in error:
                raise SystemExit(f"MCP 未按预期拒绝工作区 {case}")
            if any(s in error for s in (token, str(path.parent), "private_sample", "panicked", "SqliteFailure")):
                raise SystemExit(f"工作区错误含敏感信息或崩溃详情 {case}")
            if (path.read_bytes() if path.exists() else None) != before:
                raise SystemExit(f"MCP 创建或更改了测试工作区 {case}")
        print(f"核对通过 MCP 拒绝 {1 + len(REFUSALS)} 种异常工作区，原文件未变", flush=True)


def verify(package, profile, external_clients=False, *, for_record=False):
    with tempfile.TemporaryDirectory(prefix="dbspoke-package-") as work:
        with unpack(package, Path(work)) as (desktop, resources):
            suffix = ".exe" if sys.platform == "win32" else ""
            mcp = desktop.with_name(f"dbspoke-mcp{suffix}")
            binaries = [desktop, mcp]
            for name in ("oracle", "gaussdb", "gbase8s"):
                binaries.append(resources / name / f"dbspoke-{name}{suffix}")
            arch = native_arch()
            if arch not in ('amd64', 'arm64'):
                raise SystemExit(f'未识别的构建架构 {arch}')
            for binary in binaries:
                if not binary.is_file() or not os.access(binary, os.X_OK) or not binary.stat().st_size:
                    raise SystemExit(f"缺少可执行程序 {binary}")
                check_architecture(binary, sys.platform, arch)
            print(f'核对通过桌面、MCP 与三个驱动的目标架构 {arch}', flush=True)
            check_profile(desktop, profile)
            check_profile(mcp, profile)
            if for_record and sys.platform in ('win32', 'linux'):
                check_programs(ROOT / 'target' / profile, desktop, mcp, sys.platform)
            if for_record:
                check_frontend(ROOT / 'dist', desktop)
            version = check_identity(package, desktop, resources, profile)
            check_resources(resources, profile)
            if for_record:
                check_rust_licenses(resources / 'licenses/third-party-rust.html')
            check_workspace_refusal(mcp)
            if for_record and sys.platform == "linux":
                # AT-SPI 和 GI 由系统包提供，使用解包出的程序和独立 XDG 目录。
                subprocess.run([
                    "/usr/bin/python3", "-B", "-u", ROOT / "scripts/verify-linux-desktop.py",
                    version, "--startup-only", desktop,
                ], check=True)
            command = ["cargo", "test", "-p", "dbspoke", "--locked", "-j", "2", "--test", "stdio_workflow"]
            if profile == "release":
                command.extend(["--release", "--features", "tauri/custom-protocol"])
            tests = ["enforces_scope_and_revocation_over_stdio", "restricts_duckdb_structure_over_stdio",
                     "client_policy_over_stdio"]
            if profile == "debug":
                tests.append("endpoint_and_key_over_stdio")
            command.extend(["--", "--test-threads=1", "--format=pretty", "--exact"])
            if external_clients or for_record:
                command.append("--include-ignored")
                tests.append("external_sqlite_clients")
            command.extend(tests)
            env = dict(os.environ, DBSPOKE_TEST_PACKAGED_MCP=str(mcp), RUST_MIN_STACK="16777216",
                       DBSPOKE_TEST_SKILL=str(resources / "skills/dbspoke-read/SKILL.md"))
            result = subprocess.run(command, env=env, cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8")
            print(result.stdout, end="")
            result.check_returncode()
            lines = result.stdout.splitlines()
            stdio_clients = ()
            for test in tests:
                outcomes = [line for line in lines if line.startswith(f"test {test} ... ")]
                if outcomes != [f"test {test} ... ok"]:
                    raise SystemExit(f"缺少包内 MCP 用例通过记录 {test}")
                if test == "external_sqlite_clients":
                    # 该用例同时核对两个客户端写入的独立结果。
                    stdio_clients = ("Codex CLI", "MCP Inspector")
    return version, stdio_clients


def windows_payload(root, *, unpacked):
    # NSIS 安装时生成根目录卸载器。插件目录仅存在于 7-Zip 解包结果中。
    files = {}

    def linked(path):
        info = path.lstat()
        return stat.S_ISLNK(info.st_mode) or bool(
            getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
        )

    def scan(folder):
        for path in folder.iterdir():
            name = path.relative_to(root).as_posix()
            if linked(path):
                raise SystemExit(f"目录包含链接 {name}")
            if path.is_dir():
                if not (unpacked and name == '$PLUGINSDIR'):
                    scan(path)
            elif path.is_file():
                if name != 'uninstall.exe':
                    files[name] = path
            else:
                raise SystemExit(f"无法核对的文件 {name}")

    if not root.is_dir() or linked(root):
        raise SystemExit(f"需要普通目录 {root}")
    scan(root)
    return files


def compare_windows_payload(reference, installed):
    if not installed.is_dir():
        raise SystemExit(f'找不到安装目录 {installed}')
    if reference.samefile(installed):
        raise SystemExit('不能用同一目录核对安装文件')
    expected = windows_payload(reference, unpacked=True)
    actual = windows_payload(installed, unpacked=False)
    if not {'dbspoke.exe', 'dbspoke-mcp.exe', 'skills/dbspoke-read/SKILL.md'} <= expected.keys():
        raise SystemExit('解包目录缺少桌面程序、MCP 或 Skill')
    missing = sorted(expected.keys() - actual.keys())
    extra = sorted(actual.keys() - expected.keys())
    if missing or extra:
        raise SystemExit(f'安装目录缺少 {missing}，多出 {extra}')
    for name in sorted(expected):
        # Oracle 运行库包含空的 REQUESTED 标记，仍须逐个核对路径及内容。
        if digest(expected[name], allow_empty=True) != digest(actual[name], allow_empty=True):
            raise SystemExit(f'安装文件摘要不符 {name}')
    return len(expected)


def verify_installed(package, installed, sha256):
    if sys.platform != 'win32' or package.suffix != '.exe':
        raise SystemExit('请在 Windows 上提供 NSIS 安装包')
    if digest(package) != sha256.lower():
        raise SystemExit('安装包 SHA-256 与指定候选不一致')
    with tempfile.TemporaryDirectory(prefix='dbspoke-compare-') as work:
        with unpack(package, Path(work)) as (desktop, resources):
            check_profile(desktop, 'release')
            check_profile(desktop.with_name('dbspoke-mcp.exe'), 'release')
            version = check_identity(package, desktop, resources, 'release')
            count = compare_windows_payload(resources, installed)
            if digest(package) != sha256.lower():
                raise SystemExit('比对期间安装包发生变化')
            print(f'{version} 目录比对通过 {count} 个文件，桌面 SHA-256 {digest(desktop)}')
            print('仅核对文件内容，未验证安装、卸载或客户端运行。')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path)
    parser.add_argument("--profile", choices=("debug", "release"), default="release")
    parser.add_argument("--external-clients", action="store_true", help="额外验证本机 Codex CLI 和 MCP Inspector")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--record", action="store_true", help="验证 Release 包及两款外部客户端，生成校验值和同版核对记录")
    mode.add_argument('--installed-dir', type=Path, help='仅核对 Windows Release 安装目录文件')
    parser.add_argument('--package-sha256', help='比对安装目录时指定已确认的安装包 SHA-256')
    args = parser.parse_args()
    if args.installed_dir is not None:
        if args.profile != 'release' or args.external_clients or not args.package_sha256:
            parser.error('目录比对只支持 Release，需提供 --package-sha256，不能同时运行外部客户端')
        return verify_installed(args.package.resolve(strict=True), args.installed_dir, args.package_sha256)
    if args.package_sha256 is not None:
        parser.error('--package-sha256 仅用于 --installed-dir')
    if args.record and args.profile != "release":
        parser.error("调试包不能生成 Release 构建记录")
    package = args.package.resolve(strict=True)
    if args.record:
        from package_set import checked_inputs, describe, record
        # 构建输入检查也可能失败。先归档上次结果，只有本轮登记成功才恢复汇总资格。
        previous = package.with_name(package.name + ".build.json")
        if previous.exists():
            archive = Path(tempfile.mkdtemp(prefix="recheck-", dir=package.parent))
            previous.rename(archive / (previous.name + ".previous"))
            checksum = package.with_name(package.name + ".sha256")
            if checksum.exists():
                checksum.rename(archive / (checksum.name + ".previous"))
        before = describe(package, checked_inputs())
    version, stdio_clients = verify(package, args.profile, args.external_clients, for_record=args.record)
    if args.record:
        record(package, version, native_arch(), before, stdio_clients=stdio_clients)


if __name__ == "__main__":
    main()
