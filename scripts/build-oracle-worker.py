"""在目标平台构建供 DBSpoke 安装包使用的 Oracle Thin 驱动。"""

from importlib.metadata import distribution
from pathlib import Path
from shutil import copy2
import ssl
import subprocess
import sys
import sysconfig

from cryptography.hazmat.backends.openssl.backend import backend


root = Path(__file__).resolve().parent.parent
build = root / "target" / "oracle-worker"
build.mkdir(parents=True, exist_ok=True)
if sys.version_info[:3] != (3, 13, 15):
    raise SystemExit("请使用 CPython 3.13.15 构建 Oracle Thin 驱动")

subprocess.run([
    sys.executable, "-m", "PyInstaller", "--noconfirm", "--onedir",
    "--collect-all", "cryptography", "--exclude-module", "bcrypt",
    "--name", "dbspoke-oracle", "--distpath", str(build),
    "--workpath", str(build / "work"), "--specpath", str(build),
    str(root / "crates/core/src/oracle_worker.py"),
], check=True)

worker = build / "dbspoke-oracle"
for name in ("oracledb", "cryptography", "cffi", "pyinstaller"):
    package = distribution(name)
    for entry in package.files:
        if "licenses" in entry.parts:
            destination = worker / "licenses" / name / entry.name
            destination.parent.mkdir(parents=True, exist_ok=True)
            copy2(package.locate_file(entry), destination)

runtime = Path(sys.base_prefix)
python_license = next(
    (path for path in (
        runtime / "LICENSE.txt",
        runtime / "LICENSE",
        Path(sysconfig.get_path("stdlib")) / "LICENSE.txt",
    ) if path.is_file()),
    None,
)
if python_license is None:
    raise SystemExit("找不到当前 CPython 的许可证文本")
copy2(python_license, worker / "licenses" / "CPython.txt")

openssl_versions = {
    "CPython": ssl.OPENSSL_VERSION,
    "cryptography": backend.openssl_version_text(),
}
for component, version in openssl_versions.items():
    if not version.startswith("OpenSSL ") or int(version.split()[1].split(".")[0]) < 3:
        raise SystemExit(f"请核对 {component} 使用的 TLS 库的分发许可：{version}")

copy2(root / "scripts" / "openssl-LICENSE.txt", worker / "licenses" / "OpenSSL.txt")
(worker / "licenses" / "OpenSSL-NOTICE.txt").write_text(
    "\n".join(f"{component}: {version}" for component, version in openssl_versions.items())
    + "\n\nCopyright (c) 1998-2026 The OpenSSL Project / The OpenSSL Project Authors\n"
    "Copyright (c) 1995-1998 Eric A. Young, Tim J. Hudson\n"
    "https://www.openssl.org/\n",
    encoding="utf-8",
)

internal = worker / "_internal"
if sys.platform == "linux":
    # Debian 安装包声明系统 GCC 运行库，桌面、MCP 和 Oracle Thin 共用。
    (internal / "libgcc_s.so.1").unlink(missing_ok=True)

if sys.platform == "win32":
    # Windows 的系统库及 Visual C++ 运行库由系统或开发环境提供。
    for pattern in ("api-ms-win-*.dll", "ucrtbase.dll", "vcruntime*.dll"):
        for binary in internal.glob(pattern):
            binary.unlink()
