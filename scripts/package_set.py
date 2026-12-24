"""核对首发 Windows x64 NSIS。单包记录由 verify-package.py 写入。"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tomllib


ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = {".exe": "win32", ".dmg": "darwin", ".deb": "linux"}
# 首发只汇总 Windows x64。其他平台仍支持独立验包。
WORKFLOW_ARCH = {"win32": "amd64", "darwin": "arm64", "linux": "amd64"}
ARCHITECTURES = {"x64": "amd64", "amd64": "amd64", "x86_64": "amd64", "arm64": "arm64", "aarch64": "arm64"}
INPUTS = (
    "Cargo.lock",
    "package-lock.json",
    "drivers/gaussdb/go.mod",
    "drivers/gaussdb/go.sum",
    "drivers/gaussdb/third_party/go-irisnative/go.mod",
    "drivers/gaussdb/third_party/go-irisnative/go.sum",
    "scripts/oracle-worker-requirements.txt",
)


def check_source():
    try:
        revision = subprocess.check_output(
            ["git", "rev-parse", "--verify", "--quiet", "HEAD^{commit}"], cwd=ROOT, text=True
        ).strip()
        changes = subprocess.check_output(
            ["git", "status", "--porcelain=v1", "--untracked-files=normal", "--ignore-submodules=none"], cwd=ROOT
        )
    except (OSError, subprocess.CalledProcessError) as error:
        raise SystemExit("无法核对 Git 提交和工作区，请在已提交的检出目录中验证候选包") from error
    if os.environ.get("GITHUB_SHA", revision) != revision:
        raise SystemExit("当前提交和工作流提交不一致")
    if changes:
        raise SystemExit("工作区有未提交或未跟踪的文件，请用干净检出构建候选包")
    return revision


def release_version():
    def read(name):
        try:
            content = (ROOT / name).read_text(encoding="utf-8")
            return tomllib.loads(content) if name.endswith(".toml") else json.loads(content)
        except (ValueError, OSError) as error:
            raise SystemExit(f"无法读取版本文件 {name}，{error}") from error

    version = read("src-tauri/tauri.conf.json").get("version")
    if not isinstance(version, str) or not version.strip():
        raise SystemExit("src-tauri/tauri.conf.json 缺少版本号")
    lock = read("package-lock.json")
    workspace = read("Cargo.toml").get("workspace", {}).get("package", {}).get("version")
    versions = {
        "package.json": read("package.json").get("version"),
        "package-lock.json": lock.get("version"),
        "package-lock.json 根包": lock.get("packages", {}).get("", {}).get("version"),
        "Cargo.toml": workspace,
    }
    for name in ("src-tauri/Cargo.toml", "crates/core/Cargo.toml"):
        value = read(name).get("package", {}).get("version")
        versions[name] = workspace if value == {"workspace": True} else value
    for name, value in versions.items():
        if value != version:
            raise SystemExit(f"{name} 的版本 {value!r} 与 Tauri 版本 {version} 不一致")
    return version


def build_inputs():
    revision = check_source()
    version = release_version()
    # Git 在 Windows 检出文本时可能转换行尾，按仓库的 LF 内容比较。
    hashes = {}
    for name in INPUTS:
        content = (ROOT / name).read_bytes().replace(b"\r\n", b"\n")
        hashes[name] = hashlib.sha256(content).hexdigest()
    return {"revision": revision, "version": version, "inputs": hashes}


def prepare_build(tag=None):
    path = ROOT / "target/build-inputs.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    # 预检失败时，不能沿用上一次构建的记录。
    path.unlink(missing_ok=True)
    inputs = build_inputs()
    if tag is not None and tag != f"v{inputs['version']}":
        raise SystemExit("版本标签与项目版本不符")
    path.write_text(json.dumps(inputs, indent=2) + "\n", encoding="utf-8")
    return inputs["revision"]


def checked_inputs():
    try:
        expected = json.loads((ROOT / "target/build-inputs.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise SystemExit("缺少有效的构建前记录，请在构建前运行 scripts/package_set.py --check-source") from error
    inputs = build_inputs()
    if inputs != expected:
        raise SystemExit("提交、版本或依赖与构建前记录不符，请重新预检并构建")
    return inputs


def describe(package, inputs):
    if package.suffix not in PLATFORMS or not package.is_file():
        raise SystemExit(f"需要 NSIS、DMG 或 DEB 安装包文件 {package.name}")
    prefix = f"DBSpoke_{inputs['version']}_"
    if not package.name.startswith(prefix) or not package.stat().st_size:
        raise SystemExit(f"包名、版本或文件大小不符 {package.name}")
    target = package.stem.removeprefix(prefix)
    if package.suffix == '.exe':
        target = target.removesuffix('-setup')
    if target not in ARCHITECTURES:
        raise SystemExit(f"安装包文件名缺少可识别的目标架构 {package.name}")
    with package.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    return {**inputs, "platform": PLATFORMS[package.suffix], "arch": ARCHITECTURES[target],
            "file": package.name, "sha256": digest}


REQUIRED_STDIO_CLIENTS = ("Codex CLI", "MCP Inspector")


def record(package, version, arch, before, *, stdio_clients):
    if stdio_clients != REQUIRED_STDIO_CLIENTS:
        raise SystemExit("缺少完整的双客户端验收结果，无法登记安装包")
    inputs = checked_inputs()
    if inputs["version"] != version or PLATFORMS.get(package.suffix) != sys.platform:
        raise SystemExit("安装包和当前构建的版本或平台不符")
    details = describe(package, inputs)
    if details['arch'] != arch:
        raise SystemExit(f"包名与包内程序架构不符 {package.name}")
    if details != before:
        raise SystemExit("验包期间安装包或构建输入发生变化，请重新验证")
    package.with_name(package.name + ".sha256").write_text(
        f"{details['sha256']}  {package.name}\n", encoding="ascii", newline="\n"
    )
    details["stdioClients"] = list(stdio_clients)
    package.with_name(package.name + ".build.json").write_text(json.dumps(details, indent=2) + "\n", encoding="utf-8")


def verify_set(folder, *, expected=(".exe",)):
    inputs = build_inputs()
    packages = [path for path in folder.rglob("*") if path.suffix in PLATFORMS and path.is_file()]
    if sorted(p.suffix for p in packages) != sorted(expected):
        raise SystemExit(f"需要以下安装包各一份，且不得混入其他平台 {sorted(expected)}")
    for suffix in (".sha256", ".build.json"):
        if set(folder.rglob("*" + suffix)) != {p.with_name(p.name + suffix) for p in packages}:
            raise SystemExit(f"安装包和 {suffix} 文件未一一对应")
    results = []
    for package in sorted(packages):
        details = describe(package, inputs)
        expected_arch = WORKFLOW_ARCH[details["platform"]]
        if details["arch"] != expected_arch:
            raise SystemExit(f"{package.name} 与工作流目标架构 {expected_arch} 不符")
        actual = json.loads(package.with_name(package.name + ".build.json").read_text(encoding="utf-8"))
        details["stdioClients"] = list(REQUIRED_STDIO_CLIENTS)
        if not isinstance(actual, dict) or actual.get("stdioClients") != details["stdioClients"]:
            raise SystemExit(f"构建记录缺少双客户端验收，请重新验包 {package.name}")
        if actual != details:
            raise SystemExit(f"构建记录与本次源码、依赖或实际包不符 {package.name}")
        checksum = package.with_name(package.name + ".sha256").read_text(encoding="ascii")
        if checksum != f"{details['sha256']}  {package.name}\n":
            raise SystemExit(f"校验文件与实际包不符 {package.name}")
        results.append({key: details[key] for key in ("platform", "arch", "file", "sha256", "stdioClients")})
    return {**inputs, "packages": results}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check-source", action="store_true", help="构建前核对提交和工作区")
    mode.add_argument("folder", nargs="?", type=Path, help="Windows x64 候选安装包及核对记录所在目录")
    parser.add_argument("--tag", help="构建前核对的版本标签")
    args = parser.parse_args()
    if args.tag is not None and not args.check_source:
        parser.error("--tag 需与 --check-source 一起使用")
    print(prepare_build(args.tag) if args.check_source else json.dumps(verify_set(args.folder), indent=2))
