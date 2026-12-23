"""用独立 SQLite 文件验证长会话的退出与中断检查。"""

import csv
import copy
import io
import json
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from contextlib import closing, redirect_stdout
from pathlib import Path

from verify_session_data import inspect_session, verify_sql_checks


def sql_record(marker, stage, elapsed):
    sql = f"SELECT id,note,status,'Result-{marker}-' || id AS marker FROM orders ORDER BY id;\n"
    connection = 'DemoA' if (marker - 1) % 16 < 8 else 'DemoB'
    number = (marker - 1) % 8 + 1
    title = f'{connection} · 订单.sql' + (f' ({number})' if number != 1 else '')
    return dict(round=(marker - 1) // 16 + 1, fileIndex=number, marker=marker, stage=stage,
                matches=True, elapsed=elapsed, sql=sql, disk=sql, tab=title, clean=True)


class SqlChecksTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.records = []
        for marker in range(1, 33):
            for stage in ('执行前', '结果后'):
                self.records.append(sql_record(marker, stage, len(self.records) + 1))

    def check(self, records, *, interrupted=False, history_count=None):
        (self.root / 'sql-checks.jsonl').write_text(
            ''.join(json.dumps(record, ensure_ascii=False) + '\n' for record in records), encoding='utf-8')
        with redirect_stdout(io.StringIO()) as output:
            verify_sql_checks(self.root, 2, interrupted=interrupted, history_count=history_count)
        return output.getvalue()

    def test_both_connections_and_rounds(self):
        self.assertIn('64 条', self.check(self.records))
        self.assertIn('32 次查询', self.check(self.records))
        for end in (0, 1, 17, 32, 63, 64):
            with self.subTest(end=end):
                output = self.check(self.records[:end], interrupted=True)
                self.assertIn(f'{end}/64', output)
                self.assertNotIn('PASS', output)

    def test_uia_intervals_are_paired_and_only_reported_for_complete_sessions(self):
        for index, record in enumerate(self.records):
            marker = record['marker']
            record['elapsed'] = 100 * marker + (marker if index % 2 else 0)
        self.assertIn('中位数 16500.00，P95 31000.00，最大 32000.00 （Result-32）', self.check(self.records))
        self.assertNotIn('P95', self.check(self.records[:-1], interrupted=True))

    def test_missing_duplicate_reordered_or_corrupt_records(self):
        cases = [self.records[:-1], self.records + self.records[-1:],
                 [self.records[0], self.records[0], *self.records[2:]],
                 [self.records[1], self.records[0], *self.records[2:]]]
        for records in cases:
            with self.subTest(records=len(records)), self.assertRaises(ValueError):
                self.check(records)
        path = self.root / 'sql-checks.jsonl'
        path.write_text('{', encoding='utf-8')
        with self.assertRaisesRegex(ValueError, 'JSON 损坏'):
            verify_sql_checks(self.root, 2, interrupted=True)

    def test_true_flag_does_not_replace_sql_or_context_check(self):
        for field, value in [('sql', 'SELECT 0;'), ('marker', 1), ('round', 1), ('fileIndex', 1),
                             ('stage', '执行前'), ('matches', 'true'), ('matches', False),
                             ('elapsed', float('nan')), ('elapsed', 1), ('elapsed', True)]:
            records = copy.deepcopy(self.records)
            records[-1][field] = value
            with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                self.check(records)

    def test_file_editor_and_tab_are_checked_separately(self):
        for field, value in [('sql', self.records[0]['sql'] + '\n'), ('disk', self.records[0]['disk'].strip()),
                             ('tab', 'DemoB · 订单.sql'), ('clean', False), ('clean', 1), ('round', True),
                             ('marker', 1.0), ('fileIndex', True)]:
            with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                self.check([{**self.records[0], field: value}], interrupted=True)

    def test_interruption_bounds_history_by_readbacks(self):
        for count, expected in [(8, '尚无对应历史'), (9, '已有完成历史')]:
            report = self.check(self.records[:17], interrupted=True, history_count=count)
            self.assertIn('Result-9 ' + expected, report)
        for end, count in [(0, 1), (16, 7), (16, 9), (17, 7), (17, 10)]:
            with self.subTest(end=end, count=count), self.assertRaisesRegex(ValueError, '进度与历史'):
                self.check(self.records[:end], interrupted=True, history_count=count)

    def test_missing_file_is_only_a_valid_interrupted_prefix(self):
        with self.assertRaises(FileNotFoundError):
            verify_sql_checks(self.root, 2)
        with redirect_stdout(io.StringIO()) as output:
            verify_sql_checks(self.root, 2, interrupted=True)
        self.assertIn('0/64', output.getvalue())
        with self.assertRaisesRegex(ValueError, '至少一轮'):
            verify_sql_checks(self.root, 0)

    def test_cli_rejects_invalid_modes_before_reading_fixture(self):
        script = Path(__file__).with_name('verify_session_data.py')
        for rounds, extra in [('0', []), ('2', ['--files-only']), ('2', ['--blank-only']),
                              ('2', ['--cancel-open'])]:
            with self.subTest(rounds=rounds, extra=extra):
                result = subprocess.run(
                    [sys.executable, '-X', 'utf8', '-B', str(script), str(self.root), '50', rounds,
                     '--sql-checks', *extra], capture_output=True, text=True, encoding='utf-8')
                self.assertEqual(result.returncode, 2)
                self.assertIn('至少一轮查询', result.stderr)
                self.assertFalse(list(self.root.iterdir()))


class SessionDataTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.workspace = self.root / 'work' / 'workspace.sqlite3'
        self.workspace.parent.mkdir()
        self.execute(self.workspace, '''
            CREATE TABLE profiles(id TEXT PRIMARY KEY, name TEXT);
            INSERT INTO profiles VALUES ('a','DemoA'),('b','DemoB'),('e','ExitDemo');
            CREATE TABLE query_history(id INTEGER PRIMARY KEY, connection, target, status, returned_rows);
        ''')
        for name in ('DemoA', 'DemoB'):
            with closing(sqlite3.connect(self.root / (name + '.db'))) as db:
                db.execute('CREATE TABLE orders(id INTEGER PRIMARY KEY, note, status)')
                db.executemany('INSERT INTO orders VALUES(?,?,?)', [
                    (i, f'{name}/{i}/' + '测试文本' * 16, '已确认' if i % 3 == 0 else '待处理')
                    for i in range(1, 51)
                ])
                db.commit()
            with closing(sqlite3.connect(self.workspace)) as db:
                db.executemany("INSERT INTO query_history VALUES(NULL, ?, ?, 'completed', 50)",
                               [(name[-1].lower(), name)] * 8)
                db.commit()

    def execute(self, path, sql):
        with closing(sqlite3.connect(path)) as db:
            db.executescript(sql)

    def check(self, **options):
        with redirect_stdout(io.StringIO()) as output:
            inspect_session(self.root, 50, 1, **options)
        return output.getvalue()

    def test_large_catalog_checks_both_databases_and_column_identity(self):
        with self.assertRaisesRegex(ValueError, 'DemoA 大目录夹具 extra0'):
            self.check(large_catalog=True)
        for name in ('DemoA', 'DemoB'):
            with closing(sqlite3.connect(self.root / (name + '.db'))) as db:
                db.execute('BEGIN')
                for table in range(100):
                    columns = ','.join(f'{name}_field_{table}_{i} TEXT' for i in range(200))
                    db.execute(f'CREATE TABLE extra{table}({columns})')
                db.commit()
        self.assertIn('PASS DemoB 大目录夹具', self.check(large_catalog=True))
        self.execute(self.root / 'DemoB.db', 'ALTER TABLE extra99 RENAME COLUMN DemoB_field_99_199 TO DemoA_field_99_199')
        with self.assertRaisesRegex(ValueError, 'DemoB 大目录夹具 extra99'):
            self.check(large_catalog=True)

    def test_export_after_exit_probe(self):
        # 原路径已被退出探针覆盖。导出的副本和实际结果必须仍指向末轮末次查询。
        (self.root / '订单.sql').write_text('SELECT 0;', encoding='utf-8')
        copy = self.root / '副本.sql'
        sql = "SELECT id,note,status,'Result-16-' || id AS marker FROM orders ORDER BY id;\n"
        copy.write_text(sql, encoding='utf-8')
        with closing(sqlite3.connect(self.root / 'DemoB.db')) as db:
            result = db.execute(sql)
            header = [column[0] for column in result.description]
            data = list(result)

        def export(columns, records):
            with (self.root / 'visible.csv').open('w', encoding='utf-8-sig', newline='') as stream:
                writer = csv.writer(stream)
                writer.writerow(columns)
                writer.writerows(records)

        export(header, data)
        self.assertIn('50 行数据', self.check(check_export=True))
        copy.write_text(sql.replace('16-', '15-'), encoding='utf-8')
        with self.assertRaisesRegex(ValueError, 'SQL 副本'):
            self.check(check_export=True)
        copy.write_text(sql, encoding='utf-8')
        first = data[0]
        cases = [
            ('列顺序', header[::-1], data),
            ('错库', header, [(1, first[1].replace('DemoB', 'DemoA'), *first[2:]), *data[1:]]),
            ('错轮次', header, [(*first[:3], 'Result-15-1'), *data[1:]]),
            ('缺末行', header, data[:-1]),
            ('重复行', header, [first, *data]),
            ('顺序变化', header, [data[1], first, *data[2:]]),
            ('多余记录', header, [*data, data[-1]]),
        ]
        for name, columns, records in cases:
            with self.subTest(case=name):
                export(columns, records)
                with self.assertRaisesRegex(ValueError, 'CSV'):
                    self.check(check_export=True)

    def test_each_export_checks_earlier_files_even_with_a_good_last_round(self):
        self.execute(self.workspace, '''
            INSERT INTO query_history(connection,target,status,returned_rows)
            SELECT connection,target,status,returned_rows FROM query_history ORDER BY id;
        ''')
        for turn, name in ((1, '1-'), (2, '')):
            sql = f"SELECT id,note,status,'Result-{16 * turn}-' || id AS marker FROM orders ORDER BY id;\n"
            (self.root / f'{name}副本.sql').write_text(sql, encoding='utf-8')
            with closing(sqlite3.connect(self.root / 'DemoB.db')) as db, \
                    (self.root / f'{name}visible.csv').open('w', encoding='utf-8-sig', newline='') as stream:
                writer = csv.writer(stream)
                writer.writerow(['id', 'note', 'status', 'marker'])
                writer.writerows(db.execute(sql))
        with redirect_stdout(io.StringIO()):
            inspect_session(self.root, 50, 2, check_every_export=True)
            first = self.root / '1-visible.csv'
            first.write_bytes((self.root / 'visible.csv').read_bytes())
            inspect_session(self.root, 50, 2, check_export=True)
            with self.assertRaisesRegex(ValueError, 'CSV 第 1 行'):
                inspect_session(self.root, 50, 2, check_every_export=True)
            first.unlink()
            with self.assertRaises(FileNotFoundError):
                inspect_session(self.root, 50, 2, check_every_export=True)

    def test_export_requires_complete_queries(self):
        for options in ({'interrupted': True}, {'files_only': True}):
            with self.subTest(options=options), self.assertRaisesRegex(ValueError, '完整查询'):
                self.check(check_export=True, **options)
        with self.assertRaisesRegex(ValueError, '完整查询'):
            inspect_session(self.root, 50, 0, check_export=True)
        with self.assertRaises(FileNotFoundError):
            self.check(check_export=True)

    def test_partial_history_is_only_diagnostic(self):
        self.assertIn('PASS', self.check())
        self.execute(self.workspace, 'DELETE FROM query_history WHERE id = 16')
        with self.assertRaisesRegex(ValueError, '查询历史不符'):
            self.check()
        report = self.check(interrupted=True)
        self.assertIn('中断诊断', report)
        self.assertNotIn('PASS', report)

    def test_failed_query_preserves_history_error_and_still_checks_memory(self):
        self.execute(self.workspace, "UPDATE query_history SET status='failed',returned_rows=0 WHERE id=16")
        sample = dict(round=0, phase='ready', elapsed=1, rows=50, idleSeconds=30, idleEvery=2,
                      handles=400, threads=31, app=1048576, total=4194304, filesOnly=False, blankOnly=False, cancelOpen=False,
                      views=[dict(id=55, role='browser', bytes=1048576),
                             dict(id=56, role='renderer', bytes=2097152)])
        path = self.root / 'memory.jsonl'
        script = Path(__file__).with_name('verify_session_data.py')
        command = [sys.executable, '-X', 'utf8', '-B', str(script), str(self.root), '50', '1',
                   '--interrupted', '--memory', '30', '2']
        for corrupt in (False, True):
            with self.subTest(corrupt=corrupt):
                path.write_text('{' if corrupt else json.dumps(sample) + '\n', encoding='utf-8')
                result = subprocess.run(command, capture_output=True, text=True, encoding='utf-8')
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('第 16 条', result.stderr)
                self.assertIn('内存采样核对也失败' if corrupt else '采样 1/4', result.stdout)
                self.assertNotIn('PASS', result.stdout)

    def test_failed_history_keeps_sql_and_memory_diagnostics_independent(self):
        self.execute(self.workspace, "UPDATE query_history SET status='failed',returned_rows=0 WHERE id=16")
        script = Path(__file__).with_name('verify_session_data.py')
        records = [sql_record(i, stage, 2*i+j) for i in range(1, 17) for j, stage in enumerate(('执行前', '结果后'))]
        sample = dict(round=0, phase='ready', elapsed=1, rows=50, idleSeconds=30, idleEvery=2,
                      handles=400, threads=31, app=1048576, total=4194304, filesOnly=False, blankOnly=False, cancelOpen=False,
                      views=[dict(id=55, role='browser', bytes=1048576),
                             dict(id=56, role='renderer', bytes=2097152)])
        for end, expected in [(None, 'JSON 损坏'), (1, '失败与 SQL 进度不符'), (32, '失败与 SQL 进度不符'),
                              (31, '执行前文本一致，历史已登记失败')]:
            with self.subTest(end=end):
                content = '{' if end is None else ''.join(json.dumps(row) + '\n' for row in records[:end])
                (self.root / 'sql-checks.jsonl').write_text(content, encoding='utf-8')
                (self.root / 'memory.jsonl').write_text(json.dumps(sample) + '\n', encoding='utf-8')
                result = subprocess.run(
                    [sys.executable, '-X', 'utf8', '-B', str(script), str(self.root), '50', '1',
                     '--interrupted', '--sql-checks', '--memory', '30', '2'],
                    capture_output=True, text=True, encoding='utf-8')
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('第 16 条', result.stderr)
                self.assertIn(expected, result.stdout)
                self.assertIn('采样 1/4', result.stdout)
                self.assertNotIn('PASS', result.stdout)

    def test_interrupted_reads_must_fit_history_before_exit(self):
        path = self.root / 'sql-checks.jsonl'
        records = [sql_record(i, stage, 2*i+j) for i in range(1, 17) for j, stage in enumerate(('执行前', '结果后'))]
        script = Path(__file__).with_name('verify_session_data.py')
        command = [sys.executable, '-X', 'utf8', '-B', str(script), str(self.root), '50', '1',
                   '--interrupted', '--sql-checks', '--memory', '30', '2']
        for end, message in [(30, '进度与历史不符'), (31, 'Result-16 已有完成历史'), (32, 'SQL 核对 32/32')]:
            path.write_text(''.join(json.dumps(row) + '\n' for row in records[:end]), encoding='utf8')
            result = subprocess.run(command, capture_output=True, text=True, encoding='utf8')
            self.assertEqual(result.returncode == 0, end != 30)
            self.assertIn(message, result.stdout + result.stderr)
            self.assertIn('采样 0/4', result.stdout)
            self.assertNotIn('PASS', result.stdout)
        self.execute(self.root / 'ExitDemo.db', 'CREATE TABLE exit_probe(id INTEGER PRIMARY KEY)')
        self.execute(self.workspace, "INSERT INTO query_history VALUES(NULL,'e','ExitDemo','completed',0)")
        result = subprocess.run(command + ['--check-exit'], capture_output=True, text=True, encoding='utf8')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('SQL 核对 32/32', result.stdout)

    def test_wrong_connection_with_correct_display_name(self):
        for value in ('b', 'missing'):
            with self.subTest(connection=value):
                self.execute(self.workspace, f"UPDATE query_history SET connection='{value}' WHERE id=3")
                with self.assertRaisesRegex(ValueError, '第 3 条'):
                    self.check()

    def test_reordered_connections_preserve_totals(self):
        self.execute(self.workspace, '''
            UPDATE query_history SET id=17 WHERE id=8;
            UPDATE query_history SET id=8 WHERE id=9;
            UPDATE query_history SET id=9 WHERE id=17;
        ''')
        for interrupted in (True, False):
            with self.assertRaisesRegex(ValueError, '第 8 条'):
                self.check(interrupted=interrupted)

    def test_extra_record_is_not_a_prefix(self):
        self.execute(self.workspace, "INSERT INTO query_history VALUES(NULL,'b','DemoB','completed',50)")
        with self.assertRaisesRegex(ValueError, '实际 17 条'):
            self.check(interrupted=True)

    def test_interruption_still_checks_both_databases(self):
        self.execute(self.root / 'DemoB.db', "UPDATE orders SET note='错误目标' WHERE id=37")
        with self.assertRaisesRegex(ValueError, 'DemoB 第 37 行'):
            self.check(interrupted=True)

    def test_missing_last_row(self):
        self.execute(self.root / 'DemoA.db', 'DELETE FROM orders WHERE id=50')
        with self.assertRaisesRegex(ValueError, '实际 49 行'):
            self.check()

    def test_foreign_key_error(self):
        self.execute(self.workspace, '''
            CREATE TABLE parent(id INTEGER PRIMARY KEY);
            CREATE TABLE child(id INTEGER REFERENCES parent(id));
            INSERT INTO child VALUES (1);
        ''')
        with self.assertRaisesRegex(ValueError, '外键错误'):
            self.check(interrupted=True)

    def test_exit_rollback(self):
        probe = self.root / 'ExitDemo.db'
        self.execute(probe, 'CREATE TABLE exit_probe(id INTEGER PRIMARY KEY)')
        self.execute(self.workspace, """
            INSERT INTO query_history VALUES (NULL,'e','ExitDemo','completed',0), (NULL,'e','ExitDemo','completed',0),
                (NULL,'e','ExitDemo','completed',0), (NULL,'e','ExitDemo','completed',1);
        """)
        self.assertIn('未提交行未落库', self.check(check_exit=True))
        self.execute(probe, 'INSERT INTO exit_probe VALUES (1)')
        with self.assertRaisesRegex(ValueError, '未提交行已落库'):
            self.check(check_exit=True)

    def test_files_only_rejects_queries(self):
        with self.assertRaisesRegex(ValueError, '查询历史不符'):
            self.check(files_only=True)
        self.execute(self.workspace, 'DELETE FROM query_history')
        self.assertIn('PASS', self.check(files_only=True))

    def test_missing_database_is_not_recreated(self):
        path = self.root / 'DemoB.db'
        path.unlink()
        with self.assertRaises(sqlite3.OperationalError):
            self.check()
        self.assertFalse(path.exists())
