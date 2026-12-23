"""只读核对 Windows 长会话的隔离测试库和查询历史。"""

import argparse
import csv
import json
import sqlite3
from collections import Counter
from contextlib import closing
from pathlib import Path
from math import ceil, isfinite
from statistics import median


class FailedQuery(ValueError):
    def __init__(self, index, target):
        super().__init__(f'查询历史不符，第 {index} 条 Result-{index} 已登记失败，目标 {target}')
        self.index = index


def verify_sql_checks(root, rounds, *, interrupted=False, history_count=None, failed_query=None):
    if rounds < 1:
        raise ValueError('SQL 全文核对需要至少一轮查询')
    path = root / 'sql-checks.jsonl'
    try:
        records = path.read_text(encoding='utf-8-sig').splitlines()
    except FileNotFoundError:
        if not interrupted:
            raise
        records = []
    expected_count = rounds * 32
    if len(records) > expected_count or (not interrupted and len(records) != expected_count):
        raise ValueError(f'SQL 核对记录缺失或多余，实际 {len(records)} 条，预期 {expected_count} 条')
    previous = 0
    waits = []
    for index, line in enumerate(records):
        marker = index // 2 + 1
        stage = '结果后' if index % 2 else '执行前'
        label = f'SQL 核对第 {index + 1} 条'
        try:
            sample = json.loads(line)
        except json.JSONDecodeError as error:
            raise ValueError(f'{label} JSON 损坏') from error
        expected = ((marker - 1) // 16 + 1, (marker - 1) % 8 + 1, marker, stage)
        if not isinstance(sample, dict):
            raise ValueError(f'{label} 缺少记录对象')
        actual = tuple(sample.get(key) for key in ('round', 'fileIndex', 'marker', 'stage'))
        sql = f"SELECT id,note,status,'Result-{marker}-' || id AS marker FROM orders ORDER BY id;"
        if not all(type(value) is int for value in actual[:3]) or actual != expected:
            raise ValueError(f'{label} 顺序或阶段不符')
        # 同一文件会被下一条查询覆盖，只能比对采样时读取的原文。
        connection = 'DemoA' if (marker - 1) % 16 < 8 else 'DemoB'
        number = expected[1]
        tab = f'{connection} · 订单.sql' + (f' ({number})' if number > 1 else '')
        if sample.get('tab') != tab or sample.get('clean') is not True:
            raise ValueError(f'{label} 标签名称或保存状态不符')
        if sample.get('disk') != sql + '\n':
            raise ValueError(f'{label} 磁盘文件不符')
        if sample.get('sql') != sample['disk'] or sample.get('matches') is not True:
            raise ValueError(f'{label} 顺序、阶段或 SQL 正文不符')
        elapsed = sample.get('elapsed')
        if type(elapsed) not in (int, float) or not isfinite(elapsed) or elapsed <= previous:
            raise ValueError(f'{label} 时间无效或未递增')
        # 配对时间包括 UIA 操作和读回开销，排除两次查询之间的文件打开、切换与空闲时间。
        if index % 2:
            waits.append((elapsed - previous) * 1000)
        previous = elapsed
    if interrupted:
        # 串行执行。最后一次执行前取样后，历史可能尚未落库，也可能已落库但结果未显示。
        if failed_query is not None:
            if len(records) != failed_query * 2 - 1:
                raise ValueError(f'Result-{failed_query} 失败与 SQL 进度不符，读回 {len(records)} 条')
            print(f'中断诊断，Result-{failed_query} 执行前文本一致，历史已登记失败')
        elif history_count is not None:
            after = len(records) // 2
            before = len(records) - after
            if not after <= history_count <= before:
                raise ValueError(f'SQL 进度与历史不符，执行前 {before}，结果后 {after}，历史 {history_count}')
            if before > after:
                state = '已有完成历史，缺结果后读回' if history_count == before else '尚无对应历史'
                print(f'中断诊断，Result-{before} {state}')
        print(f'中断诊断，SQL 核对 {len(records)}/{expected_count} 条为有效前缀')
    else:
        print(f'PASS {len(records)} 条执行前后 SQL 全文核对，共 {rounds * 16} 次查询')
        ordered = sorted(waits)
        print(f'UIA 执行前至首行读回间隔（毫秒），中位数 {median(waits):.2f}，'
              f'P95 {ordered[ceil(len(waits) * .95) - 1]:.2f}，最大 {ordered[-1]:.2f} '
              f'（Result-{waits.index(ordered[-1]) + 1}）')


def verify_fixture(root, name, rows, *, large_catalog=False):
    path = (root / (name + '.db')).resolve()
    with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as fixture:
        if fixture.execute('PRAGMA quick_check').fetchall() != [('ok',)]:
            raise ValueError(f'{name} 完整性检查失败')
        if large_catalog:
            for table in range(100):
                columns = fixture.execute(f'PRAGMA table_info(extra{table})').fetchall()
                if [(col[1], col[2]) for col in columns] != [
                        (f'{name}_field_{table}_{i}', 'TEXT') for i in range(200)]:
                    raise ValueError(f'{name} 大目录夹具 extra{table} 缺失或字段不符')
            print(f'PASS {name} 大目录夹具 100 张附加表，每表 200 列')
        count = 0
        for count, row in enumerate(fixture.execute('SELECT id,note,status FROM orders ORDER BY id'), 1):
            expected = (count, f'{name}/{count}/' + '测试文本' * 16, '已确认' if count % 3 == 0 else '待处理')
            if row != expected:
                raise ValueError(f'{name} 第 {count} 行内容不符')
        if count != rows:
            raise ValueError(f'{name} 期望 {rows} 行，实际 {count} 行')


def verify_export(root, rows, turn, filename_prefix=''):
    # 退出探针会重用订单.sql。按本轮 DemoB 的最后一个标签还原预期内容。
    prefix = f'Result-{16 * turn}-'
    sql = f"SELECT id,note,status,'{prefix}' || id AS marker FROM orders ORDER BY id;\n"
    if (root / f'{filename_prefix}副本.sql').read_text(encoding='utf-8') != sql:
        raise ValueError('另存的 SQL 副本与最后一条查询不符')
    with (root / f'{filename_prefix}visible.csv').open(encoding='utf-8-sig', newline='') as stream:
        records = csv.reader(stream, strict=True)
        if next(records, None) != ['id', 'note', 'status', 'marker']:
            raise ValueError('CSV 列名或列顺序不符')
        for i in range(1, rows + 1):
            expected = [str(i), f'DemoB/{i}/' + '测试文本' * 16,
                        '已确认' if i % 3 == 0 else '待处理', prefix + str(i)]
            if next(records, None) != expected:
                raise ValueError(f'CSV 第 {i} 行内容或顺序不符')
        if next(records, None) is not None:
            raise ValueError('CSV 存在多余记录')


def inspect_session(root, rows, rounds, check_exit=False, files_only=False, interrupted=False, check_export=False,
                    check_every_export=False, large_catalog=False):
    check_export = check_export or check_every_export
    if check_export and (files_only or interrupted or rounds < 1):
        raise ValueError('导出复验需要至少一轮完整查询')
    for name in ('DemoA', 'DemoB'):
        verify_fixture(root, name, rows, large_catalog=large_catalog)
    workspace = root / 'work' / 'workspace.sqlite3'
    with closing(sqlite3.connect(workspace.resolve().as_uri() + '?mode=ro', uri=True)) as db:
        if db.execute('PRAGMA integrity_check').fetchall() != [('ok',)]:
            raise ValueError('工作区完整性检查失败')
        if db.execute('PRAGMA foreign_key_check').fetchone() is not None:
            raise ValueError('工作区存在外键错误')
        entries = db.execute('''
            SELECT q.target, p.name, q.status, q.returned_rows
            FROM query_history q LEFT JOIN profiles p ON p.id = q.connection
            ORDER BY q.id
        ''').fetchall()
        history = Counter((target, status, count) for target, _, status, count in entries)
        summary = [(*key, count) for key, count in history.items()]
    if check_exit:
        probe_path = root / 'ExitDemo.db'
        with closing(sqlite3.connect(probe_path.resolve().as_uri() + '?mode=ro', uri=True)) as probe:
            if probe.execute('PRAGMA integrity_check').fetchall() != [('ok',)]:
                raise ValueError('退出测试库完整性检查失败')
            if probe.execute('SELECT count(*) FROM exit_probe').fetchone() != (0,):
                raise ValueError('退出测试的未提交行已落库')
    # 桌面脚本每轮串行执行两组各八次查询，退出探针最后执行。
    expected = [] if files_only else [
        (name, name, 'completed', rows)
        for _ in range(rounds) for name in ('DemoA', 'DemoB') for _ in range(8)
    ]
    if check_exit:
        expected.extend(('ExitDemo', 'ExitDemo', 'completed', count) for count in (0, 0, 0, 1))
    if interrupted:
        # 允许最后一条尚未提交，已有记录仍须是合法前缀。
        print('中断诊断，两库内容及完整性检查通过，实际历史', summary)
        expected = expected[:len(entries)]
    if len(entries) != len(expected):
        raise ValueError(f'查询历史不符，实际 {len(entries)} 条，预期 {len(expected)} 条')
    for index, (actual, wanted) in enumerate(zip(entries, expected), 1):
        if actual != wanted:
            if index <= rounds * 16 and not files_only and actual[:2] == wanted[:2] and actual[2] == 'failed':
                raise FailedQuery(index, wanted[0])
            raise ValueError(f'查询历史不符，第 {index} 条的连接、目标、状态或返回行数错误，预期 {wanted}')
    if interrupted:
        # 退出探针不产生 Result 标记，单独排除其历史。
        return sum(entry[0] != 'ExitDemo' for entry in entries)
    if check_every_export:
        for turn in range(1, rounds):
            verify_export(root, rows, turn, f'{turn}-')
    if check_export:
        verify_export(root, rows, rounds)
        print(f'PASS {rounds if check_every_export else 1} 轮 SQL 副本、CSV 列名和 DemoB 每轮 {rows} 行数据')
    print('PASS 测试库逐行内容、工作区完整性、外键与查询历史', summary)
    if check_exit:
        print('PASS 事务退出后未提交行未落库')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', type=Path)
    parser.add_argument('rows', type=int, choices=(50, 5000))
    parser.add_argument('rounds', type=int)
    parser.add_argument('--check-exit', action='store_true')
    parser.add_argument('--large-catalog', action='store_true', help='核对两库各 100 张、每表 200 列的附加表')
    parser.add_argument('--check-export', action='store_true', help='复查末轮 SQL 副本及 CSV 全部记录')
    parser.add_argument('--check-every-export', action='store_true', help='逐轮复查 SQL 副本及 CSV 全部记录')
    workload = parser.add_mutually_exclusive_group()
    workload.add_argument('--files-only', dest='mode', action='store_const', const='files')
    workload.add_argument('--blank-only', dest='mode', action='store_const', const='blank')
    workload.add_argument('--cancel-open', dest='mode', action='store_const', const='cancel')
    parser.set_defaults(mode='query')
    parser.add_argument('--interrupted', action='store_true')
    parser.add_argument('--sql-checks', action='store_true', help='核对合成查询执行前后的完整 SQL 记录')
    parser.add_argument('--memory', nargs=2, type=int, metavar=('IDLE_SECONDS', 'IDLE_EVERY'),
                        help='核对 Windows 内存采样，中断时仅诊断已有记录。指定空闲秒数和间隔轮次')
    parser.add_argument('--observe-recovery', action='store_true', help='核对末轮空闲 120、300、600 秒的回落采样')
    parser.add_argument('--trace-export', action='store_true', help='逐轮核对取消另存、CSV 导出和 SQL 副本三个阶段的内存')
    args = parser.parse_args()
    if args.trace_export:
        if not args.memory or args.rounds < 1 or args.mode != 'query':
            parser.error('导出分段检查需要 --memory 和至少一轮查询')
        if not args.interrupted:
            args.check_every_export = True
    if args.observe_recovery and not args.memory:
        parser.error('末轮回落检查需要 --memory')
    if args.sql_checks and (args.mode != 'query' or args.rounds < 1):
        parser.error('SQL 全文核对需要至少一轮查询')
    # 依次保留历史、SQL 和内存的首个错误，某一项异常时其余项仍可独立诊断。
    failure = None
    count = None
    try:
        count = inspect_session(args.root, args.rows, args.rounds, check_exit=args.check_exit,
                                large_catalog=args.large_catalog,
                                files_only=args.mode != 'query', interrupted=args.interrupted,
                                check_export=args.check_export, check_every_export=args.check_every_export)
    except Exception as error:
        failure = error
    if args.sql_checks:
        try:
            verify_sql_checks(args.root, args.rounds, interrupted=args.interrupted or failure is not None,
                              history_count=count,
                              failed_query=failure.index if isinstance(failure, FailedQuery) else None)
        except Exception as error:
            if failure is not None:
                print(f'SQL 全文核对也失败，{error}')
            else:
                failure = error
    if args.memory:
        from verify_session_memory import verify_memory
        try:
            verify_memory(args.root, args.rows, args.rounds, *args.memory, mode=args.mode,
                          observe_recovery=args.observe_recovery, trace_export=args.trace_export,
                          interrupted=args.interrupted or failure is not None)
        except Exception as error:
            if failure is not None:
                print(f'内存采样核对也失败，{error}')
            else:
                failure = error
    if failure is not None:
        raise failure
