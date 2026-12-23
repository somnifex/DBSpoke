"""检查 Windows 长会话的内存采样。仅输出完整记录的分项数据，不判定泄漏。"""

import json
from math import isfinite


EXPORT_PHASES = ('cancelledCopy', 'exportedCsv', 'savedCopy')


def phases(rounds, idle_seconds, idle_every, *, observe_recovery=False, trace_export=False):
    yield 0, 'ready', 0
    for turn in range(1, rounds + 1):
        yield turn, 'loaded', 0
        if trace_export:
            for phase in EXPORT_PHASES:
                yield turn, phase, 0
        yield turn, 'closed', 2
        if turn == rounds or (idle_every and turn % idle_every == 0):
            if idle_seconds > 30:
                yield turn, 'idle30', 30
            yield turn, 'idle', idle_seconds
    if observe_recovery:
        for seconds in (120, 300, 600):
            yield rounds, f'idle{seconds}', seconds


def verify_memory(root, rows, rounds, idle_seconds, idle_every, mode='query', *, interrupted=False,
                  observe_recovery=False, trace_export=False):
    if trace_export and (mode != 'query' or rounds < 1):
        raise ValueError('导出分段检查需要至少一轮查询')
    if observe_recovery and (rounds < 1 or idle_seconds != 30):
        raise ValueError('末轮回落检查需要至少一轮操作，空闲基线为 30 秒')
    if mode not in ('query', 'files', 'blank', 'cancel'):
        raise ValueError('未知长会话操作类型')
    flags = {'filesOnly': mode != 'query', 'blankOnly': mode == 'blank', 'cancelOpen': mode == 'cancel'}
    if rounds < 0 or idle_seconds < 1 or idle_every < 0:
        raise ValueError('长会话采样参数无效')
    path = root / 'memory.jsonl'
    try:
        records = path.read_text(encoding='utf-8-sig').splitlines()
    except FileNotFoundError:
        if not interrupted:
            raise
        records = []
    schedule = list(phases(rounds, idle_seconds, idle_every, observe_recovery=observe_recovery,
                           trace_export=trace_export))
    export_changes = []
    check_load = observe_recovery or trace_export
    if len(records) > len(schedule) or (not interrupted and len(records) < len(schedule)):
        raise ValueError(f'内存采样缺失或多余，实际 {len(records)} 条，预期 {len(schedule)} 条')
    idle = []
    recovery = []
    free_kib = []
    build_samples = 0
    retries = []
    identity = None
    previous = 0
    closed = 0
    for line, (turn, phase, delay) in zip(records, schedule):
        label = f'第 {turn} 轮 {phase}'
        try:
            sample = json.loads(line)
        except json.JSONDecodeError as error:
            raise ValueError(f'{label} 采样 JSON 损坏') from error
        if (sample['round'], sample['phase'], sample['rows'], sample['idleSeconds'], sample['idleEvery']) != (
                turn, phase, rows, idle_seconds, idle_every) or any(
                sample.get(key) is not expected for key, expected in flags.items()):
            raise ValueError(f'{label} 采样顺序或参数不符')
        elapsed = sample['elapsed']
        # 所有空闲样本均从本轮 closed 开始算。允许系统时钟粒度造成的小幅误差。
        start = closed if phase.startswith('idle') else previous
        if type(elapsed) not in (int, float) or not isfinite(elapsed) or elapsed <= previous or elapsed - start < delay - 0.05:
            raise ValueError(f'{label} 采样时间不符')
        previous = elapsed
        if not turn:
            check_load = check_load or 'freeKiB' in sample or 'buildProcesses' in sample
        if check_load:
            free, builds = sample.get('freeKiB'), sample.get('buildProcesses')
            if type(free) is not int or free < 0 or type(builds) is not int or builds < 0:
                raise ValueError(f'{label} 系统可用内存或构建进程计数缺失或无效')
            free_kib.append(free)
            build_samples += int(builds > 0)
        if phase == 'closed':
            closed = elapsed
        if turn and (len(sample['exclusiveRead']) != 2 or not all(v is True for v in sample['exclusiveRead'])):
            raise ValueError(f'{label} 两个测试库未全部释放')
        handles, threads = sample.get('handles'), sample.get('threads')
        if any(type(n) is not int or n <= 0 for n in (handles, threads)):
            raise ValueError(f'{label} 桌面句柄或线程计数缺失或无效')
        views = sample['views']
        ids = [v['id'] for v in views]
        if len(ids) != len(set(ids)) or any(type(pid) is not int or pid <= 0 for pid in ids):
            raise ValueError(f'{label} 子进程编号错误或重复')
        if 'retry' in sample:
            retry = sample['retry']
            if (type(retry) is not dict or set(retry) != {'id', 'field'} or type(retry['id']) is not int
                    or retry['id'] <= 0 or retry['id'] in ids or retry['field'] not in ('CommandLine', 'PrivatePageCount')):
                raise ValueError(f'{label} 进程退出重采记录无效')
            retries.append(f"{label} 进程 {retry['id']} 退出后重采，缺少 {retry['field']}")
        browser = [v for v in views if v['role'] == 'browser']
        renderer = [v for v in views if v['role'] == 'renderer']
        if len(browser) != 1 or len(renderer) != 1:
            raise ValueError(f'{label} 缺少唯一的浏览器或渲染进程')
        current = browser[0]['id'], renderer[0]['id']
        if identity is not None and current != identity:
            raise ValueError(f'{label} 浏览器或渲染进程已更换')
        identity = current
        sizes = [sample['app'], *(v['bytes'] for v in views)]
        if any(type(n) is not int or n <= 0 for n in sizes) or sum(sizes) != sample['total']:
            raise ValueError(f'{label} 内存分项或合计错误')
        if trace_export and (phase == 'loaded' or phase in EXPORT_PHASES):
            current_bytes = (sum(sizes), sample['app'], renderer[0]['bytes'], browser[0]['bytes'])
            if phase != 'loaded':
                export_changes.append((turn, phase, [a - b for a, b in zip(current_bytes, previous_bytes)]))
            previous_bytes = current_bytes
        if phase == 'idle' or (observe_recovery and phase.startswith('idle')):
            gpu = sum(v['bytes'] for v in views if v['role'] == 'gpu-process')
            parts = (sample['app'], renderer[0]['bytes'], browser[0]['bytes'], gpu)
            values = (sum(sizes), *parts, sum(sizes) - sum(parts))
            if phase == 'idle':
                idle.append((turn, values, handles, threads))
            else:
                recovery.append((delay, values, handles, threads))
    for retry in retries:
        print(retry)
    if free_kib:
        print(f'系统可用内存 {min(free_kib) / 1024:.2f} 至 {max(free_kib) / 1024:.2f} MiB，'
              f'检测到构建进程的采样 {build_samples}/{len(free_kib)}')
    if interrupted:
        def describe(index):
            turn, phase, _ = schedule[index]
            return f'第 {turn} 轮 {phase}'

        last = describe(len(records) - 1) if records else '无'
        pending = describe(len(records)) if len(records) < len(schedule) else '无'
        print(f'中断诊断，采样 {len(records)}/{len(schedule)}，最后有效阶段 {last}，下一待采阶段 {pending}')
        return
    print(f'PASS {len(records)} 条长会话采样，操作 {mode}，浏览器与渲染进程编号 {identity}')
    if idle:
        print('空闲专用内存 MiB，轮次 / 总计 / 桌面 / 渲染 / 浏览器 / GPU / 其他')
        for turn, parts, handles, threads in idle:
            print(turn, *(f'{value / 1048576:.2f}' for value in parts), f'桌面句柄 {handles}，线程 {threads}')
    if export_changes:
        print('相对上一步的专用内存变化 MiB，轮次 / 阶段 / 总计 / 桌面 / 渲染 / 浏览器')
        for turn, phase, changes in export_changes:
            print(turn, phase, *(f'{n / 1048576:+.2f}' for n in changes))
    if len(idle) >= 2:
        changes = [end - begin for begin, end in zip(idle[0][1], idle[-1][1])]
        print(f'第 {idle[-1][0]} 轮减第 {idle[0][0]} 轮', *(f'{n / 1048576:+.2f}' for n in changes))
    if recovery:
        print('末轮相对空闲 30 秒的专用内存变化 MiB，秒数 / 总计 / 桌面 / 渲染 / 浏览器 / GPU / 其他')
        for seconds, parts, handles, threads in recovery:
            changes = [value - base for base, value in zip(idle[-1][1], parts)]
            print(seconds, *(f'{n / 1048576:+.2f}' for n in changes), f'桌面句柄 {handles}，线程 {threads}')
