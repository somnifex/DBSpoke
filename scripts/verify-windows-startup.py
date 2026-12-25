"""用独立工作区验证 Windows 调试版的启动失败提示，需要 pywin32 和 Windows PowerShell 或 PowerShell 7。"""

import argparse
import contextlib
import mmap
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess as sp
import sys
import tempfile
import time

import win32con
import win32gui
import win32process

from workspace_cases import REFUSALS, UNRECOGNIZED, create_fixture


def dialog_text(handle, pid):
    # 系统任务对话框的正文由 DirectUI 绘制，GetWindowText 只能读到标题和按钮。
    script = """
    $ErrorActionPreference = 'Stop'
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    Add-Type -AssemblyName UIAutomationClient
    $element = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$env:DBSPOKE_DIALOG_HANDLE)
    if ($element.Current.ProcessId -ne [int]$env:DBSPOKE_DIALOG_PID) { throw '提示窗口归属已变化' }
    $children = $element.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition)
    foreach ($item in $children) { $item.Current.Name }
    """
    return sp.check_output(
        [shutil.which("pwsh.exe") or "powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
        env=dict(os.environ, DBSPOKE_DIALOG_HANDLE=str(handle), DBSPOKE_DIALOG_PID=str(pid)),
        creationflags=sp.CREATE_NO_WINDOW, encoding="utf-8", timeout=8,
    )


def close_error(child, reason, work):
    def own(handle, windows):
        if not win32gui.IsWindowVisible(handle) or win32process.GetWindowThreadProcessId(handle)[1] != child.pid:
            return
        kind, title = win32gui.GetClassName(handle), win32gui.GetWindowText(handle)
        if (kind, title) != ("Tao Thread Event Target", ""):
            windows.append((handle, kind, title))

    deadline = time.monotonic() + 18
    while time.monotonic() < deadline and child.poll() is None:
        windows = []
        win32gui.EnumWindows(own, windows)
        if windows:
            assert len(windows) == 1 and windows[0][1] == "#32770", "出现意外窗口"
            handle, _, title = windows[0]
            if title == "DBSpoke 无法打开工作区":
                text = dialog_text(handle, child.pid)
                assert not any(s in text for s in ("private_sample", str(work), "panicked", "SqliteFailure"))
                if reason in text:
                    assert win32process.GetWindowThreadProcessId(handle)[1] == child.pid
                    win32gui.PostMessage(handle, win32con.WM_CLOSE, 0, 0)
                    return
        time.sleep(0.1)
    raise AssertionError(f"未显示预期系统提示 {reason}")


def check(exe, root, case, reason):
    work = root / case
    work.mkdir()
    path = work / "workspace.sqlite3"
    webview = work / "webview"
    with contextlib.ExitStack() as stack:
        if case == "directory":
            path.mkdir()
        elif case in ("marked", "future", "busy"):
            db = stack.enter_context(contextlib.closing(sqlite3.connect(path)))
            db.execute("CREATE TABLE private_sample(id INTEGER PRIMARY KEY)")
            if case in ("marked", "future"):
                db.execute("PRAGMA application_id=0x44425350")
                db.execute("PRAGMA user_version=3" if case == "marked" else "PRAGMA user_version=999")
            if case == "busy":
                db.execute("BEGIN EXCLUSIVE")
            else:
                db.close()
        else:
            create_fixture(path, case)
        before = path.read_bytes() if path.is_file() else None
        child = sp.Popen(
            [exe], cwd=work, creationflags=sp.CREATE_NO_WINDOW,
            env=dict(os.environ, DBSPOKE_TEST_WORKSPACE_DIR=str(work), WEBVIEW2_USER_DATA_FOLDER=str(webview)),
            stdout=sp.DEVNULL, stderr=sp.PIPE,
        )
        try:
            close_error(child, reason, work)
            _, stderr = child.communicate(timeout=12)
            assert child.returncode == 1 and b"panicked" not in stderr, case
            assert not webview.exists(), "启动失败时不应创建 WebView2 用户目录"
            if case == "directory":
                assert path.is_dir() and not list(path.iterdir())
            else:
                assert path.read_bytes() == before
            print("PASS 工作区错误提示、退出码 1 和原文件保护", case, reason, flush=True)
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("program", type=Path, help="调试版 dbspoke.exe")
    exe = parser.parse_args().program.resolve(strict=True)
    if not __debug__ or exe.name != "dbspoke.exe":
        sys.exit("请指定调试版 dbspoke.exe，且勿关闭 Python 断言")
    # 正式版忽略测试目录，必须在启动程序前排除。
    with exe.open("rb") as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as image:
        if image.find(b"DBSPOKE_TEST_WORKSPACE_DIR") == -1:
            sys.exit("程序不支持隔离工作区，停止测试")
    with tempfile.TemporaryDirectory(prefix="dbspoke-startup-") as directory:
        for case, reason in (
            *REFUSALS, ("marked", UNRECOGNIZED), ("future", UNRECOGNIZED),
            ("directory", "读写权限"), ("busy", "正被占用"),
        ):
            check(exe, Path(directory).resolve(), case, reason)
