"""仅操作本轮测试进程的系统文件窗口。需要 pywin32。"""

import sys
import time
from pathlib import Path

import win32con as wc
import win32gui as gui
import win32process


def choose(pid, operation):
    root = Path.cwd().resolve()
    if not root.name.startswith('windows-stress-') or root.parent.name != 'target' or pid <= 0:
        raise ValueError('仅允许独立工作区')
    expected, filename = {
        'create': ('DBSpoke-demo.sqlite', 'sample.sqlite'),
        'save': ('query.sql', '订单.sql'),
        'cancel': ('query.sql', None),
        'copy': ('订单.sql', '副本.sql'),
        'cancel-copy': ('订单.sql', None),
        'open': ('', '订单.sql'),
        'dismiss': ('', None),
        'csv': ('results.csv', 'visible.csv'),
    }[operation]
    path = root / filename if filename else None
    if path and (path.resolve().parent != root or path.exists() != (operation == 'open')):
        raise ValueError('目标文件状态不符')

    def own(handle):
        return gui.IsWindowVisible(handle) and win32process.GetWindowThreadProcessId(handle)[1] == pid

    def inspect(handle, windows):
        if own(handle) and gui.GetClassName(handle) == '#32770':
            windows.append(handle)

    def read_name(handle):
        size = gui.SendMessage(handle, wc.WM_GETTEXTLENGTH, 0, 0)
        if size > 256:
            return
        buf = bytearray((size + 1) * 2)
        length = gui.SendMessage(handle, wc.WM_GETTEXT, size + 1, buf)
        return bytes(buf)[:length * 2].decode('utf-16-le')

    accepted = {expected, Path(expected).stem}
    if path:
        accepted.add(str(path))
        # 打开时系统可能回填上次选中的夹具名。提交前仍须核对完整绝对路径。
        if operation == 'open':
            accepted.update((path.name, path.stem))

    def field(handle, fields):
        nonlocal candidates, disabled
        if not own(handle) or gui.GetClassName(handle) != 'Edit':
            return
        if gui.GetClassName(gui.GetParent(handle)) != 'ComboBox':
            return
        candidates += 1
        if not gui.IsWindowEnabled(handle):
            disabled += 1
        elif read_name(handle) in accepted:
            fields.append(handle)

    previous = None
    # 只记录候选控件的数量，避免把文件路径或窗口文本带入日志。
    samples = {}
    for _ in range(120):
        time.sleep(.08)
        windows = []
        gui.EnumWindows(inspect, windows)
        if len(windows) != 1:
            key = (len(windows), None, None, None)
            samples[key] = samples.get(key, 0) + 1
            previous = None
            continue
        dialog = windows[0]
        fields = []
        candidates = disabled = 0
        gui.EnumChildWindows(dialog, field, fields)
        key = (1, candidates, disabled, len(fields))
        samples[key] = samples.get(key, 0) + 1
        if len(fields) != 1:
            previous = None
            continue
        edit = fields[0]
        # 系统窗口初始化期间可能重新设置默认文件名。等待同一控件稳定，确认完整路径后只点击一次。
        if previous != (dialog, edit):
            previous = (dialog, edit)
            continue
        if not own(edit) or not gui.IsWindowEnabled(edit):
            previous = None
            continue
        current = read_name(edit)
        if current not in accepted:
            previous = None
            continue
        if path and current != str(path):
            gui.SendMessage(edit, wc.WM_SETTEXT, 0, str(path))
            continue
        button = gui.GetDlgItem(dialog, wc.IDOK if path else wc.IDCANCEL)
        if not own(dialog) or not own(button) or not gui.IsWindowEnabled(button):
            continue
        if not own(edit) or (path and read_name(edit) != str(path)):
            continue
        gui.PostMessage(button, wc.BM_CLICK, 0, 0)
        for _ in range(100):
            if not gui.IsWindow(dialog) or not gui.IsWindowVisible(dialog):
                return
            time.sleep(.08)
        raise TimeoutError('文件窗口未关闭')
    raise TimeoutError(f'{operation} 超时，(可见窗口数, 候选输入框数, 禁用数, 匹配数) 采样次数 {samples}')


if __name__ == '__main__':
    choose(int(sys.argv[1]), sys.argv[2])
