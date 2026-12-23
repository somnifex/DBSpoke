"""在独立 Xvfb、D-Bus 和临时工作区内验收已安装的 Debian 包。"""

import argparse
import contextlib
import csv
import ctypes as ct
import errno
import hashlib
import http.client
import json
import os
import re
import select
import shutil
import sqlite3
import subprocess as sp
import sys
import tempfile
import time
import uuid
from pathlib import Path


def wait_for_document_portal(root):
    """等待隔离会话释放文档挂载，避免清理时遍历尚未卸载的 FUSE。"""
    path = root / "runtime" / "doc"
    deadline = time.monotonic() + 3
    while True:
        try:
            if not os.path.ismount(path):
                path.lstat()  # ismount 对已断开的挂载也可能返回 False
                return
        except FileNotFoundError:
            return
        except OSError as error:
            if error.errno != errno.ENOTCONN:
                raise
        if time.monotonic() >= deadline:
            raise TimeoutError(f"文档挂载未释放，无法清理临时工作区 {path}")
        time.sleep(0.05)


@contextlib.contextmanager
def isolated_desktop_home():
    # TemporaryDirectory 在异常退出时也会清理，无法在挂载未释放时保留现场。
    root = Path(tempfile.mkdtemp(prefix="dbspoke-v1-ui-"))
    try:
        yield root
    finally:
        wait_for_document_portal(root)
        shutil.rmtree(root)


def launch(args):
    if sys.platform != "linux" or os.geteuid() == 0 or not __debug__:
        sys.exit("请以 Linux 普通用户运行，且勿关闭 Python 断言")
    env = {"PATH": os.environ["PATH"]}
    if not (args.startup_only or args.pinyin or args.stress or args.orca or args.parallel_queries or args.http_access or args.http_write or args.catalog_tables):
        for k in ("DBSPOKE_TEST_CODEX", "DBSPOKE_TEST_MCPDO"):
            env[k] = os.environ[k]
    with isolated_desktop_home() as root:
        folder = str(root)
        (root / "runtime").mkdir(mode=0o700)
        env.update(
            HOME=folder,
            LANG="C.UTF-8",
            XDG_CONFIG_HOME=str(root / "config"),
            XDG_DATA_HOME=str(root / "data"),
            XDG_CACHE_HOME=str(root / "cache"),
            XDG_RUNTIME_DIR=str(root / "runtime"),
        )
        if args.pinyin:
            env.update(GDK_SCALE="2", GTK_IM_MODULE="fcitx", XMODIFIERS="@im=fcitx")
        # 在新的显示和会话总线内加载 AT-SPI，避免向现有桌面发送输入。
        cmd = [
            "xvfb-run",
            "-a",
            "-s",
            "-screen 0 2880x1920x24" if args.pinyin else "-screen 0 1440x960x24",
            "dbus-run-session",
            "--",
            "sh",
            "-ec",
            'dbus-update-activation-environment DISPLAY XAUTHORITY; exec "$@"',
            "dbspoke-test",
            sys.executable,
            "-u",
            str(Path(__file__).resolve()),
            args.version,
            "--isolated",
        ]
        if args.startup_only:
            cmd.extend(["--startup-only", str(args.startup_only.resolve(strict=True))])
        if args.pinyin:
            cmd.append("--pinyin")
        if args.orca:
            cmd.append("--orca")
        if args.parallel_queries:
            cmd.append("--parallel-queries")
        if args.http_access:
            cmd.append("--http-access")
        if args.http_write:
            cmd.append("--http-write")
        if args.http_program:
            cmd.extend(["--http-program", str(args.http_program.resolve(strict=True))])
        if args.catalog_tables:
            cmd.extend(["--catalog-tables", str(args.catalog_tables), "--catalog-rounds", str(args.catalog_rounds or 3)])
        if args.stress:
            cmd.extend(["--stress", str(args.stress)])
            if args.stress_edit_only:
                cmd.append("--stress-edit-only")
            if args.stress_paste:
                cmd.append("--stress-paste")
            if args.stress_idle_each_round:
                cmd.append("--stress-idle-each-round")
            if args.stress_program:
                cmd.extend(["--stress-program", str(args.stress_program.resolve(strict=True))])
            if args.stress_rows is not None:
                cmd.extend(["--stress-rows", str(args.stress_rows)])
            if args.stress_idle is not None:
                cmd.extend(["--stress-idle", str(args.stress_idle)])
        return sp.run(cmd, check=False, cwd=root, env=env).returncode


def read(query, path=None):
    with contextlib.closing(
        sqlite3.connect((path or workspace).as_uri() + "?mode=ro", uri=True)
    ) as db:
        return db.execute(query).fetchall()


def text(node):
    try:
        return node.queryText().getText(0, -1)
    except (NotImplementedError, GLib.GError):
        return ""


def walk(node):
    if node is not None:
        yield node
        for child in node:
            yield from walk(child)


def elements():
    return walk(pyatspi.Registry.getDesktop(0))


def find(name, role=None, partial=False):
    for node in elements():
        kind = node.getRoleName()
        if role and kind != role:
            continue
        if node.name == name or ((not role or partial) and name in (node.name or "")):
            return node
        if (
            not role
            and kind
            in (
                "notification",
                "status bar",
                "alert",
                "static",
                "paragraph",
                "label",
                "status",
                "table cell",
                "description term",
                "description value",
                "text",
                "heading",
                "section",
            )
            and name in text(node)
        ):
            return node
    return None


def wait(check, label, timeout=12):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        try:
            result = check()
            if result:
                return result
        except (GLib.GError, RuntimeError):
            pass  # WebKit 重新生成可访问性树时上一次的节点可能已消失。
        time.sleep(0.14)
    raise AssertionError(label)


def item(name, role=None, partial=False):
    return wait(lambda: find(name, role, partial), name)


def click(name, role="button", partial=False):
    assert item(name, role, partial).queryAction().doAction(0), name
    time.sleep(0.24)


def expect_button_focus(name):
    wait(
        lambda: item(name, "button").getState().contains(pyatspi.STATE_FOCUSED),
        "关闭后焦点应返回" + name,
    )


def key(*keys):
    sp.run(["xdotool", "key", "--clearmodifiers", *keys], check=True)
    time.sleep(0.19)


def replace(node, value, delay=11):
    assert node.queryComponent().grabFocus()
    time.sleep(0.15)
    key("ctrl+a")
    sp.run(["xdotool", "type", "--delay", str(delay), "--clearmodifiers", value], check=True)
    time.sleep(0.22)


def fill(name, value):
    node = item(name, "entry")
    replace(node, value, delay=35 if name == "SQL 编辑器" else 11)
    if name == "SQL 编辑器":
        wait(lambda: sql_matches(value), "填入 " + name)
    else:
        wait(lambda: text(node) == value, "填入 " + name)


def sql_matches(expected):
    # 输入期间 WebKit 可重建可访问性树。只读当前获得焦点的编辑器，绝不重发按键。
    editor = find("SQL 编辑器", "entry")
    return (editor is not None and editor.getState().contains(pyatspi.STATE_FOCUSED)
            and text(editor) == expected)


def choose(name, *keys):
    assert item(name, "combo box").queryComponent().grabFocus()
    time.sleep(0.2)
    key(*keys)


def export(button, default, filename, message, cancel=False, partial=False, shortcut=None):
    target = home / filename
    assert not target.exists()

    def file_entry():
        return next(
            (
                n
                for n in elements()
                if n.getRoleName() in ("entry", "text") and text(n) == default
            ),
            None,
        )

    # 首次打开文件选择器可能超过 AT-SPI 默认的 800 ms。只触发一次，等同一个窗口出现。
    Atspi.set_timeout(12000, 15000)
    start = time.monotonic()
    try:
        if shortcut:
            key(shortcut)
        else:
            click(button, partial=partial)
        entry = wait(file_entry, "系统保存窗口 " + default)
    finally:
        Atspi.set_timeout(800, 15000)
        print("文件选择窗口等待（含按键稳定时间）", button, round(time.monotonic() - start, 2), "s")
    replace(entry, str(target))
    wait(lambda: text(entry) == str(target), "保存路径")
    if cancel:
        key("Escape")
        wait(
            lambda: item(button, "button").getState().contains(pyatspi.STATE_ENABLED),
            "取消导出",
        )
        assert not target.exists() and not find(message)
    else:
        key("Return")
        item(message)
        assert target.is_file()
    return target


def csv_rows(path):
    with path.open(encoding="utf-8-sig", newline="") as file:
        return list(csv.reader(file))


def startup_failure(program=Path("/usr/bin/dbspoke")):
    from workspace_cases import REFUSALS, create_fixture

    # 每个进程单独指定 XDG 数据目录，不接触后续正常启动用的工作区。
    for case, reason in (*REFUSALS, ("readonly", "读写权限")):
        directory = home / case
        path = directory / workspace.relative_to(home / "data")
        path.parent.mkdir(parents=True)
        if case == "readonly":
            path.parent.chmod(0o500)
        else:
            create_fixture(path, case)
        before = path.read_bytes() if path.exists() else None
        child = sp.Popen(
            [program], env=dict(os.environ, XDG_DATA_HOME=str(directory)),
            stdout=sp.DEVNULL, stderr=sp.PIPE,
        )
        try:
            item(reason)
            assert not find("关于 DBSpoke", "button")
            for private in (str(directory), "private_sample", "panicked", "SqliteFailure"):
                assert not find(private)
            # Xvfb 没有窗口管理器，不能假定无父窗口的提示已获键盘焦点。
            item("DBSpoke 无法打开工作区")
            assert item("OK").queryAction().doAction(0)
            _, stderr = child.communicate(timeout=10)
            assert child.returncode == 1 and b"panicked" not in stderr, case
            assert (path.read_bytes() if path.exists() else None) == before, case
            print("PASS 工作区错误提示、退出码 1 和原文件保护", case, reason)
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=7)
            if case == "readonly":
                path.parent.chmod(0o700)
    assert not workspace.exists()


@contextlib.contextmanager
def desktop_helper(*cmd):
    helper = sp.Popen(cmd, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    try:
        yield helper
    finally:
        helper.terminate()
        try:
            helper.wait(timeout=4)
        except sp.TimeoutExpired:
            # Openbox 在无显示管理器的 Xvfb 中可能不响应 SIGTERM。
            helper.kill()
            helper.wait(timeout=4)


def check_orca(version):
    # 使用临时配置和无声输出，仅核对实际产生的播报文字，不接管已有读屏进程。
    config = home / "config/speech-dispatcher"
    shutil.copytree("/etc/speech-dispatcher", config)
    with (config / "speechd.conf").open("a", encoding="utf-8") as stream:
        stream.write('\nAudioOutputMethod "alsa"\nAudioALSADevice "null"\nDefaultModule espeak-ng\n')
    (home / ".asoundrc").write_text("pcm.!default { type null }\n")
    log = home / "orca.log"
    installed = sp.check_output(["dpkg-query", "-W", "-f=${Version}", "db-spoke"], text=True)
    assert installed == version, (installed, version)

    def spoken():
        return [line.split("'")[1] for line in log.read_text(encoding="utf-8").splitlines()
                if "SPEECH OUTPUT:" in line and "'" in line]

    def focus(label, role="button"):
        node = item(label, role)
        assert node.queryComponent().grabFocus(), label
        wait(lambda: node.getState().contains(pyatspi.STATE_FOCUSED), label)
        time.sleep(1)

    with desktop_helper("openbox", "--sm-disable"), desktop_helper("orca", "--debug", f"--debug-file={log}") as reader:
        wait(lambda: reader.poll() is not None or (log.exists() and "Screen reader on." in spoken()), "启动 Orca")
        assert reader.poll() is None, "请使用未运行 Orca 的独立测试用户"
        time.sleep(2)
        with app() as child:
            time.sleep(2)
            focus("新建连接")
            focus("查询历史")
            key("Return")
            item("隐私与存储", "heading")
            focus("管理历史")
            key("Return")
            item("暂无查询历史")
            time.sleep(1)
            key("Escape")
            expect_button_focus("管理历史")
            time.sleep(1.2)
            click("完成")
            expect_button_focus("查询历史")
            time.sleep(1)
            focus("MCP 与 AI")
            key("Return")
            item("全局默认权限")
            time.sleep(1)
            for name in ("本机 HTTP 服务", "禁止访问", "仅结构", "允许只读"):
                focus(name, "toggle button")
            focus("搜索设置", "entry")
            click("完成")
            expect_button_focus("MCP 与 AI")
            time.sleep(2)
            assert read("SELECT enabled FROM agent_http") == [(0,)]
            for table in ("agent_clients", "agent_credentials", "agent_grants"):
                assert read(f"SELECT count(*) FROM {table}") == [(0,)]
            key("alt+F4")
            assert child.wait(timeout=15) == 0
    # 日志可能按块写入，待本次读屏进程退出后检查完整的播报顺序。
    assert "speechdispatcherfactory" in log.read_text(encoding="utf-8")
    entries = spoken()
    phrases = iter(entries)
    for phrase in ("DBSpoke frame", "新建连接 button.", "查询历史 button.", "设置 dialog",
                   "管理历史 button.", "查询历史 dialog", "管理历史 button.", "MCP 与 AI button.",
                   "本机 HTTP 服务 off switch.", "禁止访问 toggle button not pressed.",
                   "仅结构 toggle button pressed.", "允许只读 toggle button not pressed.", "搜索设置 entry."):
        assert phrase in phrases, (phrase, entries)
    print("PASS Orca 工作台与历史弹窗、焦点返回、服务关闭、仅结构选中，其余权限未选中，授权仍为空")


def check_pinyin(version):
    profile = home / "config/fcitx5/profile"
    profile.parent.mkdir(parents=True, exist_ok=True)
    profile.write_text(
        "[Groups/0]\nName=Default\nDefault Layout=us\nDefaultIM=pinyin\n\n"
        "[Groups/0/Items/0]\nName=keyboard-us\nLayout=\n\n"
        "[Groups/0/Items/1]\nName=pinyin\nLayout=\n\n[GroupOrder]\n0=Default\n"
    )
    with contextlib.closing(sqlite3.connect(database)) as db:
        db.execute("CREATE TABLE items(id INTEGER PRIMARY KEY)")

    def remote(*args):
        return sp.check_output(["fcitx5-remote", *args], text=True, timeout=5).strip()

    def compose(node, before, after, commit="space", pinyin="zhongwen"):
        assert node.queryComponent().grabFocus()
        time.sleep(0.3)
        remote("-s", "pinyin")
        wait(lambda: remote("-n") == "pinyin", "启用拼音引擎")
        sp.run(["xdotool", "key", "--delay", "115", *pinyin], check=True)
        time.sleep(0.3)
        assert text(node) == before, "候选文字不应提前提交"
        key(commit)
        wait(lambda: text(node) == after, "输入法提交 " + after)
        remote("-c")
        wait(lambda: remote("-n") == "keyboard-us", "切回英文键盘")

    with contextlib.ExitStack() as stack:
        for cmd in (["openbox", "--sm-disable"], ["fcitx5"]):
            stack.enter_context(desktop_helper(*cmd))
        time.sleep(2)
        child = stack.enter_context(app())
        click("关于 DBSpoke")
        item(version)
        item("像素比 2")
        click("完成")
        click("新建连接")
        search = item("查找数据源", "entry")
        compose(search, "", "本", pinyin="ben")
        item("SQLite", "button")
        item("DuckDB", "button")
        assert not find("PostgreSQL", "button"), "选词后仍显示不匹配的数据源"
        print("PASS 拼音 ben 选词后按本地文件分类匹配 SQLite 与 DuckDB")
        replace(search, "sqlite")
        item("SQLite", "button")
        key("Return")
        name = item("连接名称", "entry")
        replace(name, "")
        compose(name, "", "中文")
        fill("数据库文件", str(database))
        click("测试连接")
        item("连接成功")
        click("保存")
        click("中文", "toggle button")
        print("PASS GTK 双倍缩放、Fcitx 5 拼音搜索、选词和保存中文连接名称")
        click("新建查询")
        editor = item("SQL 编辑器", "entry")
        assert editor.queryComponent().grabFocus()

        def hold(chord):
            # 先松开回车，避免松开 Ctrl 后仍有普通回车输入。
            release = ["keyup", "Return"]
            if chord == "ctrl+Return":
                release.extend(["keyup", "Control_L"])
            sp.run(["xdotool", "keydown", chord, "sleep", "1.3", *release], check=True)
            time.sleep(0.3)

        # 用空白编辑器确认当前 Xvfb 确实产生连发，随后全选替换为测试语句。
        hold("Return")
        lines = text(editor).count("\n")
        assert lines >= 3, "测试环境没有产生按键连发"
        print("PASS 按住普通回车，编辑器换行符数", lines)
        for commit, value in (("ctrl+Return", "zhongwen"), ("space", "中文")):
            key("ctrl+a")
            sp.run(["xdotool", "key", "--delay", "115", *"select", "space", "apostrophe"], check=True)
            wait(lambda: text(editor) == "select ''", "编辑器自动补齐引号")
            compose(editor, "select ''", f"select '{value}'", commit)
            assert read("SELECT count(*) FROM query_history") == [(0,)]
        key("End", "semicolon")
        wait(lambda: text(editor) == "select '中文';", "语句和标点")
        history = "SELECT status,returned_rows FROM query_history ORDER BY id"
        sql = "select '中文';"

        def check_result(count):
            assert child.poll() is None, ("窗口已退出", child.returncode)
            actual = read(history)
            print("历史条数", len(actual), "编辑器内容", repr(text(editor)))
            assert text(editor) == sql, "中文原稿改变"
            item("执行完成")
            assert actual == [("completed", 1)] * count, ("实际执行次数", len(actual), "预期", count)

        hold("ctrl+Return")
        check_result(1)
        print("PASS 组字中 Ctrl+Enter 未执行查询，完成选词后按住执行键只提交一次")
        for cancel in (lambda: click("取消"), lambda: key("Escape")):
            key("alt+F4")
            item("将丢弃未保存的查询内容")
            cancel()
            wait(lambda: not find("将丢弃未保存的查询内容"), "取消退出")
            check_result(1)
        export("另存为 SQL 文件", "query.sql", "cancel.sql", "已保存 cancel.sql", cancel=True)
        item("未保存")
        check_result(1)
        script = export("另存为 SQL 文件", "query.sql", "saved.sql", "已保存 saved.sql")
        assert script.read_text(encoding="utf-8") == sql
        check_result(1)
        print("PASS 点击和 Esc 取消退出、取消系统另存和保存中文 SQL 后均只有一次执行")
        assert editor.queryComponent().grabFocus()
        key("ctrl+Return")
        wait(lambda: len(read(history)) == 2, "再次主动执行")
        check_result(2)
        print("PASS 松开再按只新增一次查询")

        # 临时库使用自动行号，让每次重复执行都留下可直接核对的独立行。
        insert = "INSERT INTO items DEFAULT VALUES;"
        replace(editor, insert, delay=27)
        wait(lambda: text(editor) == insert, "执行前核对插入语句")

        def check_insert(count):
            rows = read("SELECT id FROM items ORDER BY id", database)
            assert rows == [(i + 1,) for i in range(count)], ("实际写入行", rows)
            assert read("SELECT target,status FROM query_history ORDER BY id") == [
                ("中文", "completed")
            ] * (2 + count)

        check_insert(0)
        hold("ctrl+Return")
        item("影响 1 行")
        check_insert(1)
        copy = export("另存为 SQL 文件", "saved.sql", "insert.sql", "已保存 insert.sql", shortcut="ctrl+s")
        assert copy.read_bytes() == insert.encode() and script.read_bytes() == sql.encode()
        check_insert(1)
        assert editor.queryComponent().grabFocus()
        key("ctrl+Return")
        wait(lambda: len(read(history)) >= 4, "再次主动插入")
        check_insert(2)
        key("End", "space")
        wait(lambda: text(editor) == insert + " ", "再次编辑")
        key("alt+F4")
        click("确认退出")
        assert child.wait(timeout=10) == 0
        check_insert(2)
        assert read("PRAGMA integrity_check", database) == [("ok",)]
        assert read("PRAGMA integrity_check") == [("ok",)]
        print("PASS 长按只插入一行，Ctrl+S 另存不写库，再按新增一行。退出后共两次查询、两次写入")


def sample_files():
    with app() as child:
        history = "select status,returned_rows from query_history order by id"
        before = read(history)
        sample = export(
            "创建示例数据库", "DBSpoke-demo.sqlite", "sample.sqlite", "示例文件已创建，关闭后仍保留。", partial=True
        )
        assert read("select count(*) from order_details", sample) == [(120,)]
        click("测试连接")
        item("连接成功")
        click("保存")
        item("运行当前语句", "button")
        script = export("另存为 SQL 文件", "query.sql", "orders.sql", "已保存 orders.sql")
        original = "SELECT * FROM order_details ORDER BY id LIMIT 20;"
        assert script.read_text(encoding="utf-8") == original
        print("PASS 创建 120 笔示例订单、保存连接与 SQL 文件")
        # 仅更改磁盘副本，确保新标签取自文件且保留旧标签内容。
        updated = "SELECT * FROM order_details ORDER BY id DESC LIMIT 20;"
        script.write_text(updated, encoding="utf-8")
        click("打开 SQL 文件")
        cell = item(script.name, "table cell")
        assert cell.queryComponent().grabFocus()
        wait(lambda: cell.getState().contains(pyatspi.STATE_SELECTED), "选中 SQL 文件")
        key("Return")
        label = f"示例订单 · {script.name}"
        item(label + " (2)", "button")
        wait(lambda: text(item("SQL 编辑器", "entry")) == updated, "读取磁盘脚本")
        assert read(history) == before
        click("运行当前语句")
        item("执行完成")
        click(label)
        wait(lambda: text(item("SQL 编辑器", "entry")) == original, "保留原标签内容")
        exit_app(child)
        assert read(history) == before + [("completed", 20)]
        print("PASS 同名 SQL 标签保留各自内容，打开不自动执行，手动执行一次返回 20 行")


@contextlib.contextmanager
def app(program="/usr/bin/dbspoke"):
    child = sp.Popen([program], stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    try:
        item("关于 DBSpoke", "button")
        yield child
    finally:
        if child.poll() is None:
            child.terminate()
            child.wait(timeout=7)


def exit_app(child, dirty=False):
    # Xvfb 无窗口管理器。向唯一的测试窗口发送正常关闭请求，让应用处理事务。
    windows = sp.check_output(
        [
            "xdotool",
            "search",
            "--all",
            "--onlyvisible",
            "--pid",
            str(child.pid),
            "--name",
            "DBSpoke",
        ],
        text=True,
    ).splitlines()
    assert len(windows) == 1, "退出目标不唯一"

    class ClientMessage(ct.Structure):
        _fields_ = [
            ("type", ct.c_int),
            ("serial", ct.c_ulong),
            ("send", ct.c_int),
            ("display", ct.c_void_p),
            ("window", ct.c_ulong),
            ("message", ct.c_ulong),
            ("format", ct.c_int),
            ("data", ct.c_long * 5),
            ("pad", ct.c_long * 24),
        ]

    lib = ct.CDLL("libX11.so.6")
    lib.XOpenDisplay.restype = ct.c_void_p
    display = ct.c_void_p(lib.XOpenDisplay(None))
    assert display
    try:
        event = ClientMessage(
            type=33, display=display, window=int(windows[0]), format=32
        )
        event.message = lib.XInternAtom(display, b"WM_PROTOCOLS", 0)
        event.data[0] = lib.XInternAtom(display, b"WM_DELETE_WINDOW", 0)
        assert lib.XSendEvent(display, ct.c_ulong(event.window), 0, 0, ct.byref(event))
        lib.XFlush(display)
    finally:
        lib.XCloseDisplay(display)
    if dirty:
        item("需回滚")
        click("确认退出")
    assert child.wait(timeout=9) == 0
    time.sleep(0.55)


def first_boot(version, program="/usr/bin/dbspoke"):
    print("SQLite fixture", sqlite3.sqlite_version)
    for name in ("DemoA", "DemoB"):
        with contextlib.closing(sqlite3.connect(home / (name + ".db"))) as db:
            db.executescript(
                "CREATE TABLE items(id INTEGER PRIMARY KEY, note TEXT);"
                "INSERT INTO items VALUES(1,'alpha'),(2,'beta');"
                "CREATE TABLE contacts(id INTEGER PRIMARY KEY, phone TEXT);"
            )
    with app(program) as child:
        click("关于 DBSpoke")
        item(version)
        click("完成")
        assert read("pragma application_id") == [(0x44425350,)]
        assert read("pragma user_version") == [(1,)]
        assert read("select count(*) from profiles") == [(0,)]
        print("PASS 空白首版工作区与版本", version)
        click("查询历史")
        item("隐私与存储", "heading")
        click("管理历史")
        item("暂无查询历史")
        key("Escape")
        expect_button_focus("管理历史")
        click("完成")
        print("PASS 查询历史经隐私设置打开，关闭后焦点恢复")
        click("设置")
        click("外观")
        choose("外观主题", "End")
        choose("数据行密度", "End")
        click("完成")
        for name in ("DemoA", "DemoB"):
            click("新建连接")
            click("SQLite")
            fill("连接名称", name)
            fill("数据库文件", str(home / (name + ".db")))
            fill("分组", "Lab")
            click("收藏", "check box")
            click("测试连接")
            item("连接成功")
            click("保存")
            item(name, "toggle button")
        exit_app(child)
    assert not (workspace.parent.parent / "workspace.sqlite3").exists()
    prefs = json.loads(read("select preferences from workspace_settings")[0][0])
    assert prefs["theme"] == "dark" and prefs["density"] == "comfortable"
    ids = dict(read("select name,id from profiles"))
    assert len(ids) == 2
    assert all(
        prefs["labels"][i]["group"] == "Lab" and prefs["labels"][i]["favorite"]
        for i in ids.values()
    )
    print("PASS 两个连接、主题、行高、分组与收藏持久化")
    return ids


def process_mappings(smaps):
    """按映射名称汇总匿名常驻页，不保留映射地址和文件路径。"""
    anonymous = swap = 0
    wk = None
    is_wk = False
    for line in smaps:
        if re.match(r"^[0-9a-f]+-[0-9a-f]+ ", line):
            fields = line.split(maxsplit=5)
            is_wk = len(fields) == 6 and fields[5].strip() == "[anon:WKFastMalloc]"
        elif line.startswith("Anonymous:"):
            value = int(line.split()[1])
            anonymous += value
            if is_wk:
                wk = (wk or 0) + value
        elif line.startswith("Swap:"):
            swap += int(line.split()[1])
    # 旧内核或其他 WebKit 版本可能没有命名映射，不能当作零分配。
    return anonymous, swap, wk


def report_mappings(pid, role, phase):
    try:
        with (Path("/proc") / str(pid) / "smaps").open(encoding="utf-8", errors="replace") as smaps:
            anonymous, swap, wk = process_mappings(smaps)
    except (ProcessLookupError, FileNotFoundError, PermissionError):
        print(f"{role}映射不可读，未取得分区数据（{phase}）")
    else:
        value = "无命名映射" if wk is None else str(wk)
        print(f"{role}映射 {phase} KiB，匿名 {anonymous}，其中 WKFastMalloc 匿名 {value}，换出 {swap}")


def sample_memory(pid, phase, *, expected_renderer=None):
    # 只统计本次应用及后代。RSS 会重复计算共享页，分别记录匿名常驻页。
    pending = [str(pid)]
    seen = set()
    samples = []
    renderers = []
    rss = anonymous = 0
    while pending:
        current = pending.pop()
        if current in seen:
            continue
        path = Path("/proc") / str(current)
        try:
            rows = (path / "status").read_text().splitlines()
            for children in path.glob("task/*/children"):
                pending.extend(children.read_text().split())
        except (ProcessLookupError, FileNotFoundError):
            continue
        seen.add(current)
        fields = dict(line.split(":", 1) for line in rows if ":" in line)
        resident = int(fields.get("VmRSS", "0").split()[0])
        private = int(fields.get("RssAnon", "0").split()[0])
        # Linux 的进程名可能被截到 15 字节。网络进程不能代替渲染进程。
        if fields["Name"].strip() in ("WebKitWebProces", "WebKitWebProcess") and resident > 0:
            renderers.append(current)
        rss += resident
        anonymous += private
        samples.append(f"{fields['Name'].strip()}({current}) {private/1024:.2f}")
    assert rss > 0 and len(renderers) == 1, f"{phase} 未取得唯一的 WebKit 渲染进程"
    if expected_renderer is not None:
        assert renderers[0] == expected_renderer, f"{phase} WebKit 渲染进程已更换"
    print(f"内存 {phase}，{len(seen)} 个进程，RSS 合计 {rss/1024:.2f} MiB，匿名常驻 {anonymous/1024:.2f} MiB")
    print("各进程匿名常驻 MiB", "、".join(sorted(samples)))
    report_mappings(pid, "桌面", phase)
    report_mappings(renderers[0], "渲染", phase)
    return renderers[0]


def readonly_orders(version, row_count):
    names = ("DemoA", "DemoB")
    click("关于 DBSpoke")
    item(version)
    click("完成")
    for i, name in enumerate(names):
        path = home / (name + ".db")
        with contextlib.closing(sqlite3.connect(path)) as db:
            db.execute("CREATE TABLE orders(id INTEGER PRIMARY KEY, note TEXT, status TEXT, source INTEGER)")
            db.execute(
                "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM s WHERE i<?) "
                "INSERT INTO orders SELECT i, ? || i || ?, CASE WHEN i%3=0 THEN '已确认' ELSE '待处理' END, ? FROM s",
                (row_count, name + "/", "/" + "测试文本" * 16, i * 100000),
            )
            db.commit()
        click("新建连接")
        click("SQLite")
        fill("连接名称", name)
        fill("数据库文件", str(path))
        click("只读连接", "check box")
        click("测试连接")
        item("连接成功")
        click("保存")
        item(name, "toggle button")
    assert read("SELECT count(*),sum(read_only) FROM profiles") == [(2, 2)]
    return names


def parallel_queries(version):
    history = "SELECT target,status,returned_rows FROM query_history ORDER BY id"
    first, second = "未保存 · DemoA · SQL 查询 1", "未保存 · DemoB · SQL 查询 2"
    fast = "SELECT source+id FROM orders ORDER BY id;"
    # 第一个结果完整返回后，第二条语句持续计算，给另一个标签留出操作时间。
    slow = "SELECT id FROM orders; SELECT count(*) FROM orders a, orders b, orders c;"
    with app() as child:
        readonly_orders(version, 5000)
        for name, sql in (("DemoA", slow), ("DemoB", fast)):
            click(name, "toggle button")
            click("新建查询")
            fill("SQL 编辑器", sql)
        click(first)
        click("运行全部")
        item("正在接收结果")
        grid = item("查询结果表格", "table")
        wait(lambda: grid.description == "正在接收结果，已加载 5000 行，显示 1 列", "第一项预览")
        assert not item("导出当前结果为 CSV", "button").getState().contains(pyatspi.STATE_ENABLED)
        click(second)
        click("运行全部")
        item("执行完成")
        assert item("查询结果表格", "table").queryComponent().grabFocus()
        key("ctrl+End")
        assert read(history) == [("DemoB", "completed", 5000)]
        assert not item("关闭 " + first, "button").getState().contains(pyatspi.STATE_ENABLED)
        click(first)
        assert text(item("SQL 编辑器", "entry")) == slow
        click("取消查询")
        item("已取消")
        item("脚本在第 2 条语句处停止")
        wait(lambda: item("查询结果表格", "table").description == "部分结果，已加载 5000 行，显示 1 列", "已完成的第一条结果")
        click(second)
        assert text(item("SQL 编辑器", "entry")) == fast
        click("查看单元格")
        assert text(item("单元格完整值")) == "105000"
        key("Escape")
        click(first)
        fill("SQL 编辑器", "SELECT source+id FROM orders WHERE id=7;")
        click("运行全部")
        item("执行完成")
        assert item("查询结果表格", "table").description == "已加载 1 行，显示 1 列"
        assert item("查询结果表格", "table").queryComponent().grabFocus()
        key("ctrl+End")
        click("查看单元格")
        assert text(item("单元格完整值")) == "7"
        key("Escape")
        for title in (first, second):
            click("关闭 " + title)
            click("确认关闭")
        assert not find("SQL 编辑器") and not find("查询结果表格")
        exit_app(child)
    assert read(history) == [("DemoB", "completed", 5000), ("DemoA", "cancelled", 5000), ("DemoA", "completed", 1)]
    assert read("PRAGMA integrity_check") == [("ok",)]
    print("PASS 两个只读连接并行，取消保留首条结果，另一标签末行 105000，重新执行返回 7，三条历史及退出完整性")


def stress_tabs(version, rounds, row_count, idle, *, edit_only=False, idle_each_round=False,
                paste=False, program="/usr/bin/dbspoke"):
    mode = "只编辑，不执行" if edit_only else "执行并检查结果"
    interval = "每轮" if idle_each_round else "末轮"
    print(f"多标签对照 {rounds} 轮，{mode}，每库 {row_count} 行，{interval}关闭后空闲 {idle} 秒")
    if paste:
        import gi
        gi.require_version("Gtk", "3.0")
        from gi.repository import Gtk, Gdk
        # 只在 launch 创建的独立 Xvfb 会话使用该显示的剪贴板。
        clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
        print("独立 Xvfb 剪贴板粘贴 SQL")
    with app(program) as child:
        names = readonly_orders(version, row_count)
        renderer = sample_memory(child.pid, "首次建连")
        history = []
        for turn in range(1, rounds + 1):
            tabs = []
            for i in range(16):
                number = (turn - 1) * 16 + i + 1
                name = names[i % 2]
                title = f"未保存 · {name} · SQL 查询 {number}"
                sql = f"SELECT id, note, status, source + id + {number} AS marker FROM orders ORDER BY id;"
                click(name, "toggle button")
                click("新建查询")
                editor = item("SQL 编辑器", "entry")
                wait(lambda: editor.getState().contains(pyatspi.STATE_FOCUSED), "新标签编辑器获得焦点")
                # 空的 CodeMirror 文档在 WebKitGTK 的可访问性树上可能只有换行。
                assert text(editor) in ("", "\n"), ("新标签应为空", number, repr(text(editor)))
                assert not find("查询结果表格"), ("新标签不应保留上一次的查询结果", number)
                if paste:
                    clipboard.set_text(sql, -1)
                    key("ctrl+v")
                else:
                    sp.run(["xdotool", "type", "--delay", "12", "--clearmodifiers", sql], check=True)

                def complete():
                    if paste:
                        # 让 GTK 向 WebKit 交付剪贴板内容。
                        while Gtk.events_pending():
                            Gtk.main_iteration_do(False)
                    return sql_matches(sql)

                try:
                    wait(complete, f"第 {turn} 轮第 {number} 条 SQL 输入不完整")
                except AssertionError:
                    print("输入诊断，桌面退出码、渲染进程、预期字符数", child.poll(), renderer, len(sql))
                    sample_memory(child.pid, "输入中断", expected_renderer=renderer)
                    current = find("SQL 编辑器", "entry")
                    if current is not None:
                        actual = text(current)
                        difference = next((i for i, (a, b) in enumerate(zip(actual, sql)) if a != b),
                                          min(len(actual), len(sql)))
                        print("当前编辑器焦点、实际字符数、共同前缀长度",
                              current.getState().contains(pyatspi.STATE_FOCUSED), len(actual), difference)
                    raise
                if edit_only:
                    item(title, "button")
                    tabs.append((title, sql, None))
                    continue
                click("运行全部")
                item("执行完成")
                last = read("SELECT target,status,returned_rows FROM query_history ORDER BY id DESC LIMIT 1")
                assert last == [(name, "completed", row_count)], (number, last)
                grid = item("查询结果表格", "table")
                wait(lambda: grid.description == f"已加载 {row_count} 行，显示 4 列", "辅助说明应含已加载行和可见列")
                assert grid.queryComponent().grabFocus()
                key("ctrl+End")
                item(title, "button")
                tabs.append((title, sql, str((i % 2) * 100000 + row_count + number)))
                history.append((name, "completed", row_count))
            sample_memory(child.pid, f"第 {turn} 轮满载", expected_renderer=renderer)
            for title, sql, marker in reversed(tabs):
                click(title)
                wait(lambda: text(item("SQL 编辑器", "entry")) == sql, "切回原 SQL")
                if edit_only:
                    assert not find("查询结果表格"), ("仅编辑时出现结果", title)
                    continue
                click("查看单元格")
                assert text(item("单元格完整值")) == marker, ("切回原目标和末行选区", title)
                key("Escape")
            for title, _, _ in reversed(tabs):
                click("关闭 " + title)
                click("确认关闭")
                wait(lambda: not find(title, "button"), "标签关闭")
            assert not find("SQL 编辑器") and not find("查询结果表格")
            assert read("SELECT target,status,returned_rows FROM query_history ORDER BY id") == history
            sample_memory(child.pid, f"第 {turn} 轮关闭", expected_renderer=renderer)
            if edit_only:
                print(f"PASS 第 {turn} 轮，16 标签，SQL 一致，无结果表格，查询历史为零")
            else:
                print(f"PASS 第 {turn} 轮，16 标签，已核对 {len(history)} 条历史、SQL、执行目标和末行选区")
            if idle_each_round or turn == rounds:
                prefix = f"第 {turn} 轮" if idle_each_round else ""
                for elapsed in range(30, idle + 1, 30):
                    time.sleep(30)
                    assert child.poll() is None, "空闲时应用已退出"
                    sample_memory(child.pid, f"{prefix}空闲 {elapsed} 秒", expected_renderer=renderer)
                assert read("SELECT target,status,returned_rows FROM query_history ORDER BY id") == history
        exit_app(child)
    assert read("PRAGMA integrity_check") == [("ok",)]
    assert read("SELECT count(*) FROM query_history") == [(len(history),)]
    print("PASS 多标签正常退出、工作区完整，历史无重复")


def transaction():
    with app() as child:
        click("编辑连接 DemoA")
        profile = export(
            "导出配置", "dbspoke-connection.json", "profile.json", "已导出连接配置"
        )
        assert json.loads(profile.read_bytes()) == {
            "version": 1,
            "adapter": "sqlite",
            "name": "DemoA",
            "readOnly": False,
            "settings": {"path": str(database)},
        }
        click("关闭")
        print("PASS 配置导出与字段核对")
        click("DemoA", "toggle button")
        click("重新连接")
        item("重连成功")
        click("新建查询")
        click("开始事务")
        item("回滚事务", "button")
        fill("SQL 编辑器", "INSERT INTO items VALUES (3, 'temporary');")
        click("运行全部")
        item("影响 1 行")
        fill(
            "SQL 编辑器",
            "SELECT note, sqlite_version() AS engine, 9223372036854775807 AS n, NULL AS n, "
            "x'00ff' AS b, 1.25 AS r, '' AS empty_text, char(27721,44,34,13,10,23383) AS quoted "
            "FROM items WHERE id = 3",
        )
        click("运行全部")
        item("temporary")
        # 首行可能来自预览。查询结束前导出按钮仍禁用，不能据此判断保存窗口失败。
        item("执行完成")
        wait(
            lambda: item("导出当前结果为 CSV", "button").getState().contains(pyatspi.STATE_ENABLED),
            "完成查询后允许导出结果",
        )
        export(
            "导出当前结果为 CSV",
            "results.csv",
            "cancelled.csv",
            "已导出当前结果",
            cancel=True,
        )
        result = export(
            "导出当前结果为 CSV", "results.csv", "query.csv", "已导出当前结果"
        )
        header, row = csv_rows(result)
        assert (
            header == ["note", "engine", "n", "n", "b", "r", "empty_text", "quoted"]
            and row[0] == "temporary"
            and row[1].startswith("3.")
            and row[2:] == ["9223372036854775807", "", "0x00ff", "1.25", "", '汉,"\r\n字']
        )
        print("PASS 重连、事务内读回、取消导出与结果 CSV，含重名列、空值、大整数、二进制、换行和引号，SQLite", row[1])
        exit_app(child, dirty=True)
    assert read("select * from items order by id", database) == [
        (1, "alpha"),
        (2, "beta"),
    ]
    assert read("select status,returned_rows from query_history order by id") == [
        ("completed", 0),
        ("completed", 0),
        ("completed", 1),
    ]
    print("PASS 退出回滚与三条历史")


def grid():
    click("DemoA", "toggle button")
    assert item("筛选已加载对象", "entry").queryComponent().grabFocus()
    key("Tab", "Right")
    item("items")
    key("End", "Return")
    field = "note，第 1 行"
    fill(field, "changed")
    click("预览变更")
    item("提交变更", "button")
    assert read("select note from items where id=1", database) == [("alpha",)]
    click("返回编辑")
    click("撤销")
    wait(lambda: text(item(field, "entry")) == "alpha", "撤销网格修改")
    fill(field, "checked")
    click("预览变更")
    click("提交变更")
    wait(
        lambda: read("select note from items where id=1", database) == [("checked",)],
        "网格提交",
    )
    time.sleep(0.45)
    if find("关闭并刷新", "button"):
        click("关闭并刷新")
    wait(lambda: text(item(field, "entry")) == "checked", "提交后刷新")
    page = export("导出当前页 CSV", "results.csv", "page.csv", "已导出当前页")
    assert csv_rows(page) == [["id", "note"], ["1", "checked"], ["2", "beta"]]
    click("关闭表数据")
    print("PASS 预览未写入、撤销、提交与当前页 CSV")


def grant(name):
    click("编辑连接 " + name)
    click("MCP 权限")
    item("MCP 权限 · " + name, "heading")
    click("查看 contacts")
    phone = item("phone", "check box")
    assert phone.description == "TEXT · 高风险", phone.description
    assert not phone.getState().contains(pyatspi.STATE_CHECKED)
    click("查看 items")
    assert item("id", "check box").description == "INTEGER"
    assert item("note", "check box").description == "TEXT"
    print("PASS 授权字段类型、高风险提示及对象切换", name)
    click("id", "check box")
    click("允许只读", "toggle button")
    assert item("允许结构化只读查询", "check box").getState().contains(pyatspi.STATE_CHECKED)
    assert not item("note", "check box").getState().contains(pyatspi.STATE_CHECKED)
    item("授权草稿 · 1 个对象 · 1 个字段")
    # WebKitGTK 可把 aria-describedby 的文字合入控件说明，不再单列静态文本。
    batch = item("勾选 items", "check box")
    assert not batch.getState().contains(pyatspi.STATE_CHECKED)
    assert batch.description == "勾选对象可批量设置", batch.description
    wait(lambda: (row := find("查看 items", "button")) and row.description == "草稿 · 只读 · 1 个字段", "对象草稿说明")
    click("前往确认按名称授权")
    confirm = item("按名称授权", "check box", partial=True)
    assert confirm.getState().contains(pyatspi.STATE_FOCUSED)
    assert not confirm.getState().contains(pyatspi.STATE_CHECKED)
    click("按名称授权", "check box", partial=True)
    click("预览并应用")
    item("items · id · 只读查询")
    click("确认应用")
    item("已保存所选对象和字段的权限")
    wait(lambda: (row := find("查看 items", "button")) and row.description == "已保存 · 只读 · 1 个字段", "对象保存说明")
    print("PASS 授权草稿与批量选择分开，保存后对象说明已更新", name)
    click("返回")
    expect_button_focus("MCP 权限")
    click("关闭")


def more():
    summary = item("更多选项")
    assert summary.queryAction().doAction(0)
    item("调用记录", "button")


def manage(stage):
    if stage == "add":
        grant("DemoB")
        assert read("select count(*) from agent_grants") == [(2,)]
        click("MCP 与 AI")
        more()
    else:
        action = {"pause":"暂停密钥", "resume":"恢复密钥", "revoke":"撤销密钥"}[stage]
        click(action)
        item("取消", "button")
        click("确认" + action)
        item("已完成" + action)
    print("PASS 桌面客户端操作", stage)


def catalog_fixture(version, count):
    print("SQLite 夹具", sqlite3.sqlite_version, "表数", count, "每表 200 列")
    with contextlib.closing(sqlite3.connect(database)) as db:
        fields = ["id INTEGER PRIMARY KEY", *(f"x{i} INTEGER" for i in range(1, 199)), "uxlastcolumn INTEGER"]
        db.execute("BEGIN")
        for n in range(1, count + 1):
            db.execute(f"CREATE TABLE ux_{n:04d}({','.join(fields)})")
        db.execute(f"INSERT INTO ux_{count:04d}(id,uxlastcolumn) VALUES(?,123)", (count,))
        db.commit()
    original = hashlib.sha256(database.read_bytes()).digest()
    with app() as child:
        click("关于 DBSpoke")
        item(version)
        click("完成")
        click("新建连接")
        click("SQLite")
        fill("连接名称", "DemoA")
        fill("数据库文件", str(database))
        click("只读连接", "check box")
        click("测试连接")
        item("连接成功")
        click("保存")
        item("DemoA", "toggle button")
        exit_app(child)
    ids = dict(read("SELECT name,id FROM profiles WHERE read_only=1"))
    assert list(ids) == ["DemoA"]
    return ids, original


def retained_objects(button, count, completed):
    # 末表已单独展开。停止时只计入随后读完的整批，最后一批不足 20 个。
    match = re.fullmatch(r"继续检索 (\d+) 个对象的字段", button)
    assert match, button
    remaining = int(match[1])
    retained = count - 1 - remaining
    assert remaining > 0 and retained >= completed > 0 and retained % 20 == 0, (
        f"停止前已读 {completed} 个对象，停止后保留 {retained} 个，剩余 {remaining} 个"
    )
    return retained


def catalog_scan(child, count, stop):
    last = f"ux_{count:04d}"
    stop_observed = False
    item("查看 ux_0001", "button")
    fill("搜索对象和已加载字段", last)
    click("查看 " + last)
    click("id", "check box")
    click("允许只读", "toggle button")
    item("授权草稿 · 1 个对象 · 1 个字段")
    fill("搜索对象和已加载字段", "uxlastcolumn")
    start_button = f"继续检索 {count - 1} 个对象的字段"
    item(start_button, "button")

    def released():
        # 仅读取本次桌面进程的符号链接，不打开数据库文件。
        for fd in Path(f"/proc/{child.pid}/fd").iterdir():
            try:
                if Path(os.readlink(fd)) == database:
                    return False
            except FileNotFoundError:
                continue
        return True

    if stop:
        assert item(start_button, "button").queryAction().doAction(0)
        stop_button = wait(
            lambda: find("停止加载", "button")
            or find("已检索全部候选对象的字段"),
            "扫描期间未出现可停止按钮或完成提示",
        )
        if not hasattr(stop_button, "queryAction"):
            # 小型 SQLite 夹具可能在辅助树轮询前完成，不能将未触发的停止操作记为通过。
            item("已检索全部候选对象的字段")
            print("SKIP 停止加载，本轮字段扫描在辅助树发现停止按钮前已完成")
            stop_button = None

        if stop_button is not None:
            def read_progress():
                # 只读取按钮所在的状态区，避免每次轮询都遍历整个目录。
                for node in walk(stop_button.parent):
                    match = re.search(rf"正在核对字段 (\d+) / {count - 1}\b", f"{node.name} {text(node)}")
                    if match:
                        return int(match[1])

            try:
                completed = wait(read_progress, "停止前未观察到已完成批次")
            except AssertionError:
                if find("已检索全部候选对象的字段"):
                    print("SKIP 停止操作的可访问进度观察，本轮扫描在状态节点可读前完成")
                    stop_button = None
                else:
                    raise
            if stop_button is not None:
                assert stop_button.queryAction().doAction(0), "停止加载"
                item("已停止，授权草稿保持不变")
                assert item("id", "check box").getState().contains(pyatspi.STATE_CHECKED)
                wait(released, "停止后只读连接未关闭")
                resume = item("继续检索", "button", True).name
                retained = retained_objects(resume, count, completed)
                item(f"匹配 {retained + 1}")
                print("PASS 已停止，草稿不变，句柄已关闭", resume, "已读", completed, "保留", retained, "个对象")
                stop_observed = True
    start = time.monotonic()
    if find("继续检索", "button", True):
        click("继续检索", "button", True)
        wait(lambda: find("已检索全部候选对象的字段"), "检索超时", timeout=90)
    else:
        item("已检索全部候选对象的字段")
    elapsed = (time.monotonic() - start) * 1000
    wait(released, "读取完成后只读连接未关闭")
    item(f"匹配 {count}")
    wait(lambda: not find("继续检索", "button", True), "仍有未加载的对象")
    fill("搜索字段", "uxlastcolumn")
    assert not item("uxlastcolumn", "check box").getState().contains(pyatspi.STATE_CHECKED)
    click("按名称授权", "check box", True)
    click("预览并应用")
    item(last + " · id · 只读查询")
    click("取消")
    mode = "停止后续查" if stop_observed else "扫描已完成后核验" if stop else "完整检索"
    print(f"PASS {count} 表，{mode} {elapsed:.1f} ms，匹配数正确，句柄已关闭")


def check_write_decisions(call, connection, *, timed=False, restore_confirmation=None):
    """只操作本次首次启动创建的临时 DemoA，独立核对两个文件。"""
    def verify_rows(note="alpha", second="beta"):
        sql = "SELECT id,note FROM items ORDER BY id"
        assert read(sql, database) == [(1, note), (2, second)], "DemoA 记录或写入时机不符"
        assert read(sql, home / "DemoB.db") == [(1, "alpha"), (2, "beta")], "DemoB 应保持原值"

    def check_receipt(receipt, request, expected):
        assert receipt["requestId"] == request["requestId"], "写入回执请求编号不匹配"
        assert receipt["state"] == expected, "写入回执状态不匹配"
        affected = receipt.get("affected")
        if expected == "succeeded":
            assert type(affected) is int and affected == 1, "成功回执应只影响一行"
        else:
            assert affected is None, "未执行的请求不应报告影响行数"

    def status(request, expected):
        receipt = call("write_request_status", {"request_id": request["requestId"]})
        check_receipt(receipt, request, expected)

    def repeat(request, expected):
        # data_version 只能在同一观察连接上前后比较，能发现改完又改回的提交。
        with contextlib.ExitStack() as stack:
            observers = [stack.enter_context(contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)))
                         for path in (database, home / "DemoB.db")]

            def versions():
                return [db.execute("PRAGMA data_version").fetchone()[0] for db in observers]

            before = versions()
            check_receipt(call("write_records", request), request, expected)
            status(request, expected)
            assert versions() == before, f"重复提交 {expected} 请求后发生了额外写入"

    def update(value, previous, row=1):
        return {
            "requestId": str(uuid.uuid4()), "connection": connection, "object": "items", "action": "update",
            "key": [{"field": "id", "value": {"type": "integer", "value": str(row)}}],
            "expected": [{"field": "note", "value": {"type": "text", "value": previous}}],
            "values": [{"field": "note", "value": {"type": "text", "value": value}}],
        }

    def pending(value, previous="alpha", second="beta"):
        request = update(value, previous)
        receipt = call("write_records", request)
        check_receipt(receipt, request, "pending")
        item(request["requestId"])
        item(value)
        item("本机 HTTP")
        item("无法核实应用名称")
        # WebKitGTK 可能将被引用的段落文本仅暴露在弹窗说明中。
        dialog = item("Agent 请求更新一行记录", "dialog")
        assert "未设置" in dialog.description and "无法在工作台撤销" in dialog.description, "缺少环境或撤销说明"
        expect_button_focus("拒绝")
        assert "限时授权" in item("拒绝", "button").description, "拒绝按钮缺少授权范围"
        assert not find("允许到本次会话结束", "button")
        verify_rows(previous, second)
        return request

    verify_rows()
    denied = pending("denied-note")
    key("Escape")
    wait(lambda: not find("拒绝", "button"), "拒绝后关闭确认窗口")
    repeat(denied, "denied")
    verify_rows()
    canceled = pending("canceled-note")
    click("此连接默认允许…")
    expect_button_focus("取消")
    result = call("cancel_write_request", {"request_id": canceled["requestId"]})
    check_receipt(result, canceled, "canceled")
    wait(lambda: not find("确认默认允许", "button"), "客户端取消后应关闭二次确认")
    repeat(canceled, "canceled")
    verify_rows()
    approved = pending("confirmed-note")
    click("仅允许本次")
    wait(lambda: not find("拒绝", "button"), "批准后关闭确认窗口")
    status(approved, "approved")
    verify_rows()
    result = call("write_records", approved)
    check_receipt(result, approved, "succeeded")
    status(approved, "succeeded")
    verify_rows("confirmed-note")
    repeat(approved, "succeeded")
    verify_rows("confirmed-note")
    print("PASS 拒绝、客户端取消、单次批准与原请求执行，三个终态重送均未产生额外提交，两个 SQLite 文件逐行核对")

    if restore_confirmation:
        # 默认允许仅限当前 Key 的此连接。核对选择、持久化与实际行为，再从连接编辑页恢复。
        request = pending("default-first", "confirmed-note")
        click("此连接默认允许…")
        expect_button_focus("取消")

        def has_warning():
            description = item("取消", "button").description
            return "所有 SQLite 写入都将免确认" in description and "恢复每次确认" in description

        wait(has_warning, "缺少免确认范围或恢复提示")
        key("Escape")
        expect_button_focus("拒绝")
        wait(lambda: "限时授权" in item("拒绝", "button").description, "取消后未恢复限时授权说明")
        status(request, "pending")
        verify_rows("confirmed-note")
        click("此连接默认允许…")
        expect_button_focus("取消")
        click("确认默认允许")
        wait(lambda: not find("确认默认允许", "button"), "默认批准后关闭确认窗口")
        status(request, "approved")
        verify_rows("confirmed-note")
        check_receipt(call("write_records", request), request, "succeeded")
        verify_rows("default-first")
        direct = update("default-second", "beta", 2)
        check_receipt(call("write_records", direct), direct, "succeeded")
        repeat(direct, "succeeded")
        verify_rows("default-first", "default-second")
        print("PASS 默认允许二次确认、取消返回、原请求批准后未提前执行、同连接新请求直接执行")
        restore_confirmation()
        restored = pending("confirmed-note", "default-first", "default-second")
        click("仅允许本次")
        wait(lambda: not find("拒绝", "button"), "恢复逐次确认后关闭审批窗口")
        status(restored, "approved")
        verify_rows("default-first", "default-second")
        check_receipt(call("write_records", restored), restored, "succeeded")
        reset = update("beta", "default-second", 2)
        check_receipt(call("write_records", reset), reset, "pending")
        item(reset["requestId"])
        expect_button_focus("拒绝")
        click("仅允许本次")
        wait(lambda: not find("拒绝", "button"), "第二行审批窗口未关闭")
        status(reset, "approved")
        verify_rows("confirmed-note", "default-second")
        check_receipt(call("write_records", reset), reset, "succeeded")
        verify_rows("confirmed-note")
        print("PASS 连接恢复逐次确认，两笔更新均重新弹窗并默认拒绝，全局与其他连接未变化")

    if timed:
        # 单次批准不得覆盖下一笔。用真实的一分钟窗口验证临时授权和自然到期。
        first = pending("timed-first", "confirmed-note")
        fill("授权分钟数，1 至 1440", "1")
        before = read("SELECT unixepoch()")[0][0]
        click("限时允许")
        wait(lambda: not find("拒绝", "button"), "限时批准后关闭确认窗口")
        status(first, "approved")
        [(owner, request, session, deadline, now)] = read(
            "SELECT connection,request_id,session,expires_at,unixepoch() FROM agent_write_leases"
        )
        assert (owner, request, session) == (connection, first["requestId"], None), "限时授权范围不符"
        assert before + 60 <= deadline <= now + 60, "授权期限未设为一分钟"
        verify_rows("confirmed-note")
        check_receipt(call("write_records", first), first, "succeeded")
        verify_rows("timed-first")
        second = update("timed-second", "beta", 2)
        check_receipt(call("write_records", second), second, "succeeded")
        repeat(second, "succeeded")
        verify_rows("timed-first", "timed-second")
        print("PASS 单次授权未延续，限时批准后原请求执行，同表同动作同字段另一行免确认，等待自然到期")
        remaining = deadline - read("SELECT unixepoch()")[0][0]
        assert 0 < remaining <= 60, "未在限时授权有效期内完成复用"
        time.sleep(remaining + 1)
        assert read("SELECT unixepoch()")[0][0] >= deadline, "尚未自然到期"
        expired = pending("after-expiry", "timed-first", "timed-second")
        key("Escape")
        wait(lambda: not find("拒绝", "button"), "授权到期后拒绝新请求")
        repeat(expired, "denied")
        verify_rows("timed-first", "timed-second")
        print("PASS 一分钟授权到期后新请求重新确认，默认拒绝，重送未提交，两库行值一致")


def http_access(version, count=None, rounds=3, write=False, program="/usr/bin/dbspoke"):
    """用本次窗口签发的临时密钥复核每次确认或取消后的实际访问范围。"""
    if count:
        ids, original = catalog_fixture(version, count)
    else:
        ids = first_boot(version, program)
    sequence = 0

    def check_key_summary(usable, total):
        expected = f"有效 · {usable} / {total} 个连接授权有效"
        wait(lambda: any(node.getRoleName() == "status bar" and text(node) == expected
                         for node in elements()), expected)

    def check_sources(independent):
        total = len(ids)
        item(f"当前密钥的策略来源 · 全局 {total - independent} · 分组 0 · 连接独立设置 {independent}")

    def policy(default, access, grants):
        settings = json.loads(read("SELECT settings FROM agent_policy")[0][0])
        assert settings["defaultAccess"] == default
        # 全局连接覆盖与每个 Key 的连接规则分别存储。
        assert settings["overrides"] == {}
        client = read("SELECT id FROM agent_clients ORDER BY rowid LIMIT 1")
        if client:
            row = [
                (settings, follows)
                for owner, connection, settings, follows in read(
                    "SELECT client,scope_id,settings,follows_parent "
                    "FROM agent_scope_policies WHERE scope_type='connection'"
                )
                if owner == client[0][0] and connection == ids["DemoA"]
            ]
            if access is None:
                # 无记录表示沿用上级策略。
                assert not row or row[0][1] == 1, row
            else:
                assert row and row[0][1] == 0, row
                assert json.loads(row[0][0])["defaultAccess"] == access, row
        assert read("SELECT count(*) FROM agent_grants") == [(grants,)]

    def call(name, args=None, expected="ok"):
        nonlocal sequence
        sequence += 1
        request = {
            "jsonrpc": "2.0", "id": sequence, "method": "tools/call",
            "params": {"name": name, "arguments": args or {}},
        }
        # 只向当前工作区的本机端口发请求，不使用代理、重定向或系统剪贴板。
        with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=7)) as client:
            client.request("POST", "/mcp", json.dumps(request), {
                "Content-Type": "application/json", "MCP-Protocol-Version": "2025-11-25",
                "Accept": "application/json, text/event-stream", "Authorization": "Bearer " + token,
            })
            reply = client.getresponse()
            data = reply.read().decode()
            assert token not in data
            if expected == "inactive":
                assert reply.status == 401
                return
            assert reply.status == 200, (sequence, name, reply.status)
        answer = json.loads(data)
        assert answer["id"] == sequence
        result = answer.get("result", {})
        denied = bool(answer.get("error") or result.get("isError"))
        assert denied == (expected == "denied"), (sequence, name, expected)
        if denied:
            assert "授权范围" in data and not any(value in data for value in ("DemoA", "DemoB", "alpha", "beta"))
            return
        return result.get("structuredContent") or json.loads(result["content"][0]["text"])

    def check_read():
        assert [p["name"] for p in call("list_connections")["connections"]] == ["DemoA"]
        target = {"connection": ids["DemoA"], "object": f"ux_{count:04d}" if count else "items"}
        assert [f["name"] for f in call("describe_object", target)["fields"]] == ["id"]
        query = dict(target, fields=["id"], limit=2, sort=[{"field": "id"}])
        expected = [str(count)] if count else ["1", "2"]
        assert [str(r[0]["value"]) for r in call("read_records", query)["rows"]] == expected
        call("read_records", dict(query, fields=["uxlastcolumn" if count else "note"]), "denied")
        other = dict(query, object="ux_0001") if count else dict(query, connection=ids["DemoB"])
        call("read_records", other, "denied")

    def edit():
        click("编辑连接 DemoA")
        click("MCP 权限")
        item("MCP 权限 · DemoA", "heading")
        item("连接规则")

    def leave():
        click("返回")
        expect_button_focus("MCP 权限")
        click("关闭")

    def apply_rule():
        click("预览并应用")
        click("确认应用")
        item("已保存连接规则")

    def change_default(label):
        click(label, "toggle button")
        item("确认权限变化")
        click("确认应用")
        item("全局设置已保存")

    def check_write():
        click("MCP 与 AI")
        choose("全局 Agent 写入默认行为", "Down")
        item("全局 Agent 写入策略从")
        click("确认应用")
        item("全局设置已保存")
        assert json.loads(read("SELECT settings FROM agent_policy")[0][0])["write"] == "confirm"
        click("完成")
        edit()
        click("查看 items")
        click("id", "check box")
        click("note", "check box")
        click("允许只读", "toggle button")
        choose("本连接写入确认方式", "Down")
        click("items 更新", "check box")
        click("items 可写字段 note", "check box")
        click("前往确认按名称授权")
        click("按名称授权", "check box", partial=True)
        click("预览并应用")
        item('"items" · 更新 · "note"')
        click("确认应用")
        item("已保存所选对象和字段的权限")
        leave()
        policy("structure", "query", 1)
        def policies():
            return {(client, scope, target): (json.loads(settings), follows)
                    for client, scope, target, settings, follows in read(
                        "SELECT client,scope_type,scope_id,settings,follows_parent FROM agent_scope_policies")}

        original = policies()
        [(client,)] = read("SELECT id FROM agent_clients")
        scope = (client, "connection", ids["DemoA"])
        current, follows = original[scope]
        assert current["write"] == "confirm" and not follows
        defaults = read("SELECT settings FROM agent_policy")

        def restore_confirmation():
            expected = {**original, scope: ({**current, "write": "allow"}, 0)}
            assert policies() == expected and read("SELECT settings FROM agent_policy") == defaults
            edit()
            choose("本连接写入确认方式", "Up")
            click("预览并应用")
            item("Agent 写入策略 · 每次确认")
            item('"items" · 更新 · "note"')
            click("确认应用")
            item("已保存连接规则")
            leave()
            assert policies() == original and read("SELECT settings FROM agent_policy") == defaults
            policy("structure", "query", 1)

        check_write_decisions(call, ids["DemoA"], timed=True, restore_confirmation=restore_confirmation)
        click("MCP 与 AI")

    def check_group():
        # DemoB 没有对象授权。桌面标签 Lab 与 MCP 分组独立。
        def membership():
            return read("SELECT group_id FROM profiles WHERE name='DemoB'")[0][0]

        def copied_policy(scope):
            rows = read("SELECT scope_type,scope_id,follows_parent,settings FROM agent_scope_policies "
                        "WHERE client=(SELECT id FROM agent_clients)")
            [(follow, settings)] = [(follow, settings) for kind, target, follow, settings in rows
                                    if kind == scope and target == (group if scope == 'group' else ids['DemoB'])]
            assert follow == 0, "复制策略后应为独立配置"
            return json.loads(settings)

        assert membership() is None and not read("SELECT id FROM agent_groups")
        global_policy = json.loads(read("SELECT settings FROM agent_policy")[0][0])
        more()
        fill("新分组名称", "  Review  ")
        click("新建分组")
        item("Review默认权限", "combo box")
        ((group,),) = read("SELECT id FROM agent_groups WHERE name='Review'")
        assert copied_policy("group") == global_policy
        assert global_policy["write"] == "disabled"
        click("恢复跟随全局")
        expect_button_focus("取消")
        click("取消")
        assert copied_policy("group") == global_policy
        click("恢复跟随全局")
        click("保存分组策略")
        item("跟随全局默认")
        # WebKitGTK 也可能把第二行只暴露在分组面板的文本接口中。
        def inherited_write():
            if find("Agent 写入策略 禁止"):
                return True
            for node in elements():
                if node.getRoleName() == "panel":
                    summary = text(node)
                    if "跟随全局默认" in summary and "Review" in summary:
                        return "Agent 写入策略 禁止" in summary.split("跟随全局默认", 1)[1]
            return False

        wait(inherited_write, "分组跟随全局后的禁写提示")
        assert not find("重新代入全局", "button") and not find("恢复跟随全局", "button")
        click("独立设置")
        expect_button_focus("取消")
        click("保存分组策略")
        item("Review默认权限", "combo box")
        assert copied_policy("group") == global_policy
        assert not read("SELECT 1 FROM agent_grants")
        print("PASS 分组跟随全局显示禁止写入，取消保留独立配置，恢复独立未产生实授")
        click("重命名")
        fill("Review分组名称", "Restricted")
        click("保存名称")
        item("分组已重命名为「Restricted」")
        assert read("SELECT id,name FROM agent_groups") == [(group, 'Restricted')]
        choose("Restricted默认权限", "Home")
        item("修改分组默认权限")
        expect_button_focus("取消")
        click("保存分组策略")
        item("Restricted 策略已保存")
        restricted = dict(global_policy, defaultAccess="deny")
        assert copied_policy("group") == restricted
        click("完成")
        click("编辑连接 DemoB")
        # WebKitGTK 会把嵌在同一 label 内的复制策略说明也放入可访问名称。
        selector = item("MCP 分组", "combo box", partial=True)
        assert selector.name.startswith("MCP 分组") and selector.queryComponent().grabFocus()
        key("End")
        click("保存")
        wait(lambda: membership() == group, "DemoB 加入指定分组")
        assert copied_policy("connection") == restricted
        click("MCP 与 AI")
        more()
        click("删除分组")
        expect_button_focus("取消")
        click("取消")
        assert membership() == group and copied_policy("group") == restricted
        click("删除分组")
        item("1 个连接将移出该分组")
        click("删除分组")
        wait(lambda: not read("SELECT id FROM agent_groups"), "删除分组")
        assert membership() is None and copied_policy("connection") == restricted
        assert not read("SELECT 1 FROM agent_scope_policies WHERE scope_type='group'")
        assert json.loads(read("SELECT settings FROM agent_policy")[0][0]) == global_policy
        policy("structure", None, 0)
        call("list_connections", expected="denied")
        click("完成")
        click("MCP 与 AI")
        check_sources(1)
        print("PASS 分组复制全局、改名、独立禁止、连接归组、取消删除、删除保留连接配置且无实授")

    def check_defaults():
        edit()
        click("代入默认")
        item("独立设置，不随全局默认变化")
        click("预览并应用")
        item("只更新此 Key 的连接级授权配置，不会新增对象或字段授权。")
        click("取消")
        policy("structure", None, 0)
        apply_rule()
        policy("structure", "structure", 0)
        leave()
        click("MCP 与 AI")
        check_sources(1)
        change_default("禁止访问")
        policy("deny", "structure", 0)
        call("list_connections", expected="denied")
        click("完成")
        print("PASS 代入默认，取消预览不保存，确认后独立于全局禁止，实际授权仍为空")

        grant("DemoA")
        policy("deny", "query", 1)
        check_read()
        print("PASS 允许只读仅开放 DemoA 的 items.id，note 与 DemoB 均被拒绝")
        before = read("SELECT id,client,connection,scope FROM agent_grants")
        click("MCP 与 AI")
        check_key_summary(1, 1)
        for keyword in ("missing", "demo"):
            fill("筛选授权连接", keyword)
            assert not item("前往连接授权", "button").getState().contains(pyatspi.STATE_ENABLED)
        fill("筛选授权连接", "demob")
        wait(lambda: item("前往连接授权", "button").getState().contains(pyatspi.STATE_ENABLED), "唯一匹配")
        click("前往连接授权")
        item("MCP 权限 · DemoB", "heading")
        item("连接规则")
        leave()
        assert read("SELECT id,client,connection,scope FROM agent_grants") == before
        assert read("SELECT count(*) FROM agent_write_requests") == [(0,)]
        check_read()
        print("PASS 连接筛选、打开第二库、返回后授权与 HTTP 字段范围不变")
        edit()
        click("禁止访问", "toggle button")
        click("预览并应用")
        item("对象授权将被撤销")
        click("取消")
        policy("deny", "query", 1)
        check_read()
        apply_rule()
        policy("deny", "deny", 0)
        call("list_connections", expected="denied")
        click("跟随上级", "toggle button")
        apply_rule()
        policy("deny", None, 0)
        leave()
        click("MCP 与 AI")
        check_sources(0)
        check_key_summary(0, 0)
        print("PASS 策略来源随连接独立设置和恢复跟随更新，授权计数 0/0、1/1、0/0")
        change_default("允许只读")
        policy("query", None, 0)
        call("list_connections", expected="denied")
        print("PASS 取消禁止预览保留只读，确认后收回授权，恢复跟随并放宽默认值不会恢复旧权限")

        change_default("仅结构")
        check_group()

    def check_catalog(child):
        renderer = sample_memory(child.pid, "签发后")
        for turn in range(rounds + 1):
            edit()
            catalog_scan(child, count, stop=turn == 0)
            policy("structure", None, 0)
            call("list_connections", expected="denied")
            if turn == rounds:
                click("预览并应用")
                click("确认应用")
                item("已保存所选对象和字段的权限")
                policy("structure", "query", 1)
                check_read()
                leave()
                print("PASS 仅末表 id 读到", count, "末列与首表均被拒绝")
            else:
                click("返回")
                click("放弃草稿")
                expect_button_focus("MCP 权限")
                click("关闭")
            sample_memory(child.pid, f"第 {turn} 轮关闭", expected_renderer=renderer)
        click("MCP 与 AI")

    with app(program) as child:
        click("MCP 与 AI")
        item("全局默认权限")
        policy("structure", None, 0)
        assert not find("连接规则") and not find("调用记录", "button")
        assert item("本机 HTTP 服务").queryAction().doAction(0)
        item("服务运行中")
        ((port,),) = read("SELECT port FROM agent_http WHERE enabled=1")
        endpoint = f"http://127.0.0.1:{port}/mcp"
        assert text(item("接入接口", "entry")) == endpoint
        click("生成密钥")
        item("本机密钥 · 接入信息", "heading")
        # WebKitGTK 可把 strong 的文字合并到所在面板。仅匹配签发弹窗内的完整标签。
        def issued_labels():
            dialog = find("本机密钥 · 接入信息", "dialog")
            if not dialog:
                return False
            labels = ("接入接口 · Streamable HTTP", "密钥 · Bearer")
            found = set()
            for node in walk(dialog):
                if node.getRoleName() != "entry":
                    value = text(node)
                    found.update(label for label in labels if label in value or label in (node.name or ""))
            return len(found) == len(labels)

        wait(issued_labels, "签发弹窗的 Streamable HTTP 与 Bearer 标签")
        assert text(item("接入接口", "entry")) == endpoint
        click("显示密钥")
        token = text(item("密钥", "entry"))
        assert len(token) == 64 and all(c in "0123456789abcdef" for c in token)
        click("已保存密钥")
        check_sources(0)
        check_key_summary(0, 0)
        click("检测接入")
        item("暂无有效授权，请在编辑连接时设置 MCP 权限")
        call("list_connections", expected="denied")
        print("PASS 首屏本机接口、密钥、自检和空授权，无需展开更多选项")
        click("完成")

        if count:
            check_catalog(child)
        elif write:
            check_write()
        else:
            check_defaults()
        more()
        manage("revoke")
        call("list_connections", expected="inactive")
        assert item("本机 HTTP 服务").queryAction().doAction(0)
        click("关闭接口")
        item("已关闭本机 HTTP 接口")
        click("完成")
        exit_app(child)
    policy("structure", "query" if count else None, 0)
    if count:
        assert hashlib.sha256(database.read_bytes()).digest() == original
        print("PASS 数据库文件未变")
    assert read("SELECT enabled,(SELECT count(*) FROM agent_credentials),(SELECT count(*) FROM agent_clients) FROM agent_http") == [(0, 0, 0)]
    assert read("PRAGMA integrity_check") == [("ok",)]
    assert token.encode() not in workspace.read_bytes()
    print("PASS 撤销后 HTTP 401，服务关闭，客户端、凭据与授权均清零，工作区完整，请求数", sequence)


def clients(ids):
    click("MCP 与 AI")
    item("全局默认权限")
    more()
    fill("本机端口", "65536")
    item("1024 到 65535")
    assert item("批量恢复与敏感字段提示").queryAction().doAction(0)
    fill("附加高风险词", "draft_field")
    fill("新密钥名称", "Draft")
    click("外观")
    key("Escape")
    expect_button_focus("取消")
    item("密钥名称、本机端口、附加敏感词")
    click("取消")
    click("MCP 与 AI")
    assert text(item("附加高风险词", "entry")) == "draft_field"
    assert text(item("新密钥名称", "entry")) == "Draft"
    assert text(item("本机端口", "entry")) == "65536"
    click("还原端口")
    click("还原敏感词")
    click("完成")
    click("放弃草稿")
    assert read("select count(*) from agent_clients") == [(0,)]
    click("MCP 与 AI")
    more()
    assert not text(item("新密钥名称", "entry"))
    print("PASS GTK 跨页草稿、退出取消、端口校验、还原和放弃")
    click("调用记录")
    item("暂无 Agent 调用记录")
    key("Escape")
    expect_button_focus("调用记录")
    print("PASS 调用记录关闭后焦点恢复")
    skill = export("导出 Agent Skill", "SKILL.md", "SKILL.md", "已导出 SKILL.md")
    assert skill.read_bytes() == Path("/usr/lib/DBSpoke/skills/dbspoke-read/SKILL.md").read_bytes()
    print("PASS Skill 与安装文件一致")
    assert item("程序接入 · stdio").queryAction().doAction(0)
    click("使用 stdio 签发密钥", "toggle button")
    fill("新密钥名称", "GTK Fixture")
    click("生成密钥")
    item("GTK Fixture · 接入信息", "heading")
    command = text(item("接入接口", "entry"))
    assert command == "/usr/bin/dbspoke-mcp"
    click("显示密钥")
    token = text(item("密钥", "entry"))
    assert len(token) == 64 and read("select count(*) from agent_grants") == [(0,)]
    ((client,),) = read("select id from agent_clients")
    click("已保存密钥")
    click("完成")
    grant("DemoA")
    assert read("select count(*) from agent_grants") == [(1,)]
    print("PASS 本机接口、空授权密钥和连接级只读字段选择")
    cmd = [
        "node",
        str(Path(__file__).with_name("verify-mcp-clients.mjs")),
        os.environ["DBSPOKE_TEST_CODEX"],
        os.environ["DBSPOKE_TEST_MCPDO"],
    ]
    request = {
        "command": command,
        "skill": str(skill),
        "workspace": str(workspace),
        "client": client,
        "xdgData": str(home / "data"),
        "token": token,
        "first": ids["DemoA"],
        "second": ids["DemoB"],
    }
    runner = sp.Popen(cmd, stdin=sp.PIPE, stdout=sp.PIPE, text=True, cwd=home)
    try:
        runner.stdin.write(json.dumps(request) + "\n")
        runner.stdin.flush()
        for stage in ("add", "pause", "resume", "revoke"):
            assert select.select([runner.stdout], [], [], 90)[0], stage
            assert runner.stdout.readline().strip() == stage, stage
            manage(stage)
            runner.stdin.write("done\n")
            runner.stdin.flush()
        runner.stdin.close()
        assert runner.wait(timeout=45) == 0
    finally:
        if runner.poll() is None:
            runner.terminate()
            runner.wait(timeout=5)
    for table in ("agent_grants", "agent_clients", "agent_credentials"):
        assert read(f"select count(*) from {table}") == [(0,)]
    assert read(
        "select succeeded,count(*) from agent_audit group by succeeded order by succeeded"
    ) == [(0, 6), (1, 16)]
    print("PASS Codex 和 Inspector，审计成功 16 条、拒绝 6 条，撤销后授权清零")
    click("完成")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version", help="关于页显示的安装包版本")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--startup-only", type=Path, nargs="?", const=Path("/usr/bin/dbspoke"),
                      metavar="程序", help="只核对工作区启动失败提示，可指定本地构建的桌面程序")
    mode.add_argument("--pinyin", action="store_true", help="单独验证 Fcitx 5 拼音和 GTK 双倍缩放")
    mode.add_argument("--orca", action="store_true", help="在无读屏进程的专用用户下验证 Orca 48.1 播报文本")
    mode.add_argument("--stress", type=int, metavar="轮数", help="单独验证两连接、每轮 16 个查询标签及内存采样")
    mode.add_argument("--parallel-queries", action="store_true", help="验证两个只读标签并行、部分结果、取消和再次执行")
    mode.add_argument("--http-access", action="store_true", help="验证本机接口和密钥、全局默认、连接权限与实际读取范围")
    mode.add_argument("--http-write", action="store_true", help="在临时 SQLite 库验证写入授权、拒绝、取消、批准与一分钟自然到期")
    parser.add_argument("--http-program", type=Path, help="HTTP 读写验收使用的解包桌面程序，默认使用安装版")
    mode.add_argument("--catalog-tables", type=int, choices=(500, 1000), help="SQLite 每表 200 列，首轮验证停止与续查，再完整检索并核对实际授权")
    parser.add_argument("--catalog-rounds", type=int, metavar="轮数", help="完整检索轮数，默认 3 次")
    parser.add_argument("--stress-edit-only", action="store_true", help="仅输入和切换 SQL，核对无查询历史")
    parser.add_argument("--stress-paste", action="store_true", help="用隔离显示的剪贴板粘贴 SQL，默认逐键输入")
    parser.add_argument("--stress-program", type=Path, help="多标签对照使用的解包桌面程序，默认使用安装版")
    parser.add_argument("--stress-rows", type=int, choices=(50, 5000), help="每库行数，默认 5000")
    parser.add_argument("--stress-idle", type=int, metavar="秒", help="关闭后每 30 秒采样一次，默认 30 秒")
    parser.add_argument("--stress-idle-each-round", action="store_true", help="每轮关闭后都空闲采样，默认仅末轮")
    parser.add_argument("--isolated", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.http_program and not (args.http_access or args.http_write):
        parser.error("--http-program 仅用于 --http-access 或 --http-write")
    if args.catalog_rounds is not None and (not args.catalog_tables or args.catalog_rounds < 1):
        parser.error("--catalog-rounds 仅用于 --catalog-tables，轮数必须为正整数")
    if args.stress is not None and args.stress < 1:
        parser.error("轮数必须为正整数")
    if not args.stress and (args.stress_rows is not None or args.stress_idle is not None
                            or args.stress_edit_only or args.stress_program or args.stress_idle_each_round or args.stress_paste):
        parser.error("多标签对照参数只用于 --stress")
    if args.stress_idle is not None and (args.stress_idle <= 0 or args.stress_idle % 30):
        parser.error("空闲秒数必须是 30 的正整数倍")
    if not args.isolated:
        sys.exit(launch(args))
    home = Path.home()
    if (
        not __debug__
        or os.geteuid() == 0
        or not home.name.startswith("dbspoke-v1-ui-")
        or home != Path.cwd()
        or Path(os.environ["XDG_DATA_HOME"]) != home / "data"
        or any((home / p).exists() for p in ("data", "DemoA.db", "DemoB.db"))
    ):
        sys.exit("需要隔离的空白用户目录")
    import pyatspi
    from gi.repository import Atspi, GLib

    workspace = home / "data/com.dbspoke.desktop/v1/workspace.sqlite3"
    database = home / "DemoA.db"
    if args.startup_only:
        startup_failure(args.startup_only)
        sys.exit(0)
    if args.orca:
        check_orca(args.version)
        sys.exit(0)
    if args.pinyin:
        check_pinyin(args.version)
        sys.exit(0)
    if args.parallel_queries:
        parallel_queries(args.version)
        sys.exit(0)
    if args.http_access or args.http_write or args.catalog_tables:
        http_access(args.version, args.catalog_tables, args.catalog_rounds or 3, write=args.http_write,
                    program=args.http_program or "/usr/bin/dbspoke")
        sys.exit(0)
    if args.stress:
        stress_tabs(args.version, args.stress, args.stress_rows or 5000, args.stress_idle or 30,
                    edit_only=args.stress_edit_only, idle_each_round=args.stress_idle_each_round,
                    paste=args.stress_paste, program=args.stress_program or "/usr/bin/dbspoke")
        sys.exit(0)
    startup_failure()
    profile_ids = first_boot(args.version)
    transaction()
    with app() as process:
        grid()
        clients(profile_ids)
        exit_app(process)
    sample_files()
    print("PASS 安装版工作台与外部客户端")
