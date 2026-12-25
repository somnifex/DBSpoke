"""验证工作区验收能区分结构错误、认证失败、进程异常和文件改写。"""

from contextlib import closing, nullcontext, redirect_stdout
import io
from pathlib import Path
import runpy
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from workspace_cases import INCOMPLETE, SCHEMA, create_fixture


check = runpy.run_path(str(Path(__file__).with_name('verify-package.py')))['check_workspace_refusal']


def structure(db):
    tables = {row[0] for row in db.execute("SELECT name FROM sqlite_schema WHERE type='table'")}
    triggers = set(db.execute("SELECT tbl_name, name FROM sqlite_schema WHERE type='trigger'"))
    columns = set(db.execute("SELECT t.name, c.name FROM sqlite_schema t, pragma_table_info(t.name) c "
                             "WHERE t.type='table'"))
    return tables, triggers, columns


class WorkspaceCases(unittest.TestCase):
    def prepare_linux_record(self, *flags):
        folder = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        package = folder / 'DBSpoke_0.1.0_amd64.deb'
        package.write_bytes(b'fixture')
        self.enterContext(patch('package_set.checked_inputs', return_value={'version': '0.1.0'}))
        desktop = folder / 'unpacked/usr/bin/dbspoke'
        resources = folder / 'unpacked/usr/lib/DBSpoke'
        self.enterContext(patch.object(sys, 'platform', 'linux'))
        self.enterContext(patch.object(sys, 'argv', ['verify-package.py', str(package), '--record', *flags]))
        script = Path(__file__).with_name('verify-package.py')
        main = runpy.run_path(str(script))['main']
        # 仅模拟已通过的包体检查，保留真正的命令行和验收调度。
        from unittest.mock import Mock
        self.enterContext(patch.dict(main.__globals__, {
            'unpack': lambda *_: nullcontext((desktop, resources)), 'ROOT': folder,
            'native_arch': lambda: 'amd64', 'check_profile': Mock(),
            'check_architecture': Mock(), 'check_identity': Mock(return_value='0.1.0'),
            'check_resources': Mock(), 'check_rust_licenses': Mock(), 'check_workspace_refusal': Mock(),
        }))
        for path in (desktop, desktop.with_name('dbspoke-mcp'),
                     *(resources / name / f'dbspoke-{name}' for name in ('oracle', 'gaussdb', 'gbase8s'))):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b'fixture')
            path.chmod(0o755)
        assets = folder / 'dist/assets'
        assets.mkdir(parents=True)
        for name in ('index-a.js', 'index-b.css'):
            (assets / name).write_bytes(b'fixture')
        for name in ('dbspoke.svg', 'dbspoke-full.svg', 'dbspoke-dark.svg'):
            (assets.parent / name).write_bytes(b'fixture')
        desktop.write_bytes(b'/assets/index-a.js /assets/index-b.css /dbspoke.svg /dbspoke-full.svg /dbspoke-dark.svg')
        build = folder / 'target/release'
        build.mkdir(parents=True)
        for program in (desktop, desktop.with_name('dbspoke-mcp')):
            (build / program.name).write_bytes(program.read_bytes())
        return main, package, desktop

    def test_old_frontend_stops_record_before_launch(self):
        main, package, _ = self.prepare_linux_record()
        (package.parent / 'dist/assets/AgentSettings-new.js').write_bytes(b'fixture')
        with patch.object(subprocess, 'run') as launch, redirect_stdout(io.StringIO()):
            with self.assertRaisesRegex(SystemExit, 'AgentSettings-new'):
                main()
            launch.assert_not_called()
            main.__globals__['check_workspace_refusal'].assert_not_called()
        for suffix in ('.sha256', '.build.json'):
            self.assertFalse(package.with_name(package.name + suffix).exists())

    def test_unrelated_program_stops_record_before_launch(self):
        main, package, desktop = self.prepare_linux_record()
        for binary in (desktop, desktop.with_name('dbspoke-mcp')):
            with self.subTest(binary=binary.name), patch.object(subprocess, 'run') as launch, \
                    redirect_stdout(io.StringIO()):
                original = binary.read_bytes()
                binary.write_bytes(b'another build')
                with self.assertRaisesRegex(SystemExit, '桌面程序|MCP'):
                    main()
                binary.write_bytes(original)
                launch.assert_not_called()
                main.__globals__['check_workspace_refusal'].assert_not_called()
                for suffix in ('.sha256', '.build.json'):
                    self.assertFalse(package.with_name(package.name + suffix).exists())

    def test_incomplete_license_report_blocks_record_before_launch(self):
        main, package, desktop = self.prepare_linux_record()
        main.__globals__['check_rust_licenses'].side_effect = SystemExit('许可报告缺项')
        with patch.object(subprocess, 'run') as launch, redirect_stdout(io.StringIO()):
            with self.assertRaisesRegex(SystemExit, '许可报告缺项'):
                main()
            launch.assert_not_called()
            main.__globals__['check_workspace_refusal'].assert_not_called()
        for suffix in ('.sha256', '.build.json'):
            self.assertFalse(package.with_name(package.name + suffix).exists())

    def test_linux_record_stops_on_unpacked_desktop_failure(self):
        main, package, desktop = self.prepare_linux_record()

        def fail_desktop(command, **kwargs):
            self.assertEqual(command[-3:], ['0.1.0', '--startup-only', desktop])
            self.assertEqual(command[0], '/usr/bin/python3')
            self.assertTrue(kwargs.get('check'))
            raise subprocess.CalledProcessError(1, command)

        with patch.object(subprocess, 'run', side_effect=fail_desktop), redirect_stdout(io.StringIO()):
            with self.assertRaises(subprocess.CalledProcessError):
                main()
        self.assertFalse(package.with_name(package.name + '.sha256').exists())
        self.assertFalse(package.with_name(package.name + '.build.json').exists())

    def test_client_failure_or_omitted_result_prevents_record(self):
        main, package, desktop = self.prepare_linux_record()
        baseline = ('enforces_scope_and_revocation_over_stdio',
                    'restricts_duckdb_structure_over_stdio', 'client_policy_over_stdio')
        passed = ''.join(f'test {case} ... ok\n' for case in baseline)
        for status, output, expected in (
            (1, passed + 'test external_sqlite_clients ... FAILED\n', subprocess.CalledProcessError),
            (0, passed, SystemExit),
            (0, passed + 'test external_sqlite_clients ... ignored\n', SystemExit),
            (0, passed + 'test external_sqlite_clients ... ok\n' * 2, SystemExit),
        ):
            with self.subTest(status=status, output=output):
                def run(command, **kwargs):
                    if command[0] == '/usr/bin/python3':
                        return subprocess.CompletedProcess(command, 0)
                    self.assertIn('--include-ignored', command)
                    self.assertIn('external_sqlite_clients', command)
                    self.assertEqual(Path(kwargs['env']['DBSPOKE_TEST_PACKAGED_MCP']),
                                     desktop.with_name('dbspoke-mcp'))
                    return subprocess.CompletedProcess(command, status, stdout=output)

                with patch.object(subprocess, 'run', side_effect=run), redirect_stdout(io.StringIO()), \
                        patch('package_set.record') as record, self.assertRaises(expected) as failure:
                    main()
                if status == 0:
                    self.assertIn('external_sqlite_clients', str(failure.exception))
                record.assert_not_called()
                for suffix in ('.sha256', '.build.json'):
                    self.assertFalse(package.with_name(package.name + suffix).exists())

    def test_record_carries_verified_clients(self):
        import json
        main, package, _ = self.prepare_linux_record()

        def run(command, **kwargs):
            if command[0] == '/usr/bin/python3':
                return subprocess.CompletedProcess(command, 0)
            cases = command[command.index('--include-ignored') + 1:]
            return subprocess.CompletedProcess(command, 0, stdout=''.join(f'test {case} ... ok\n' for case in cases))

        with patch.object(subprocess, 'run', side_effect=run), redirect_stdout(io.StringIO()):
            main()
        record = json.loads(package.with_name(package.name + '.build.json').read_bytes())
        self.assertEqual(record['stdioClients'], ['Codex CLI', 'MCP Inspector'])

    def test_each_fixture_has_one_distinct_omission(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        with closing(sqlite3.connect(':memory:')) as db:
            for source in (SCHEMA, SCHEMA.with_name('agent.sql'), SCHEMA.with_name('desktop.sql')):
                db.executescript(source.read_text(encoding='utf-8'))
            tables, triggers, columns = structure(db)
        omissions = set()
        for case in INCOMPLETE:
            path = root / case
            create_fixture(path, case)
            with self.subTest(case=case), closing(sqlite3.connect(path)) as db:
                self.assertEqual(db.execute('PRAGMA application_id').fetchone(), (0x44425350,))
                self.assertEqual(db.execute('PRAGMA user_version').fetchone(), (3,))
                visible, attached, fields = structure(db)
                # DROP TABLE 同时移除该表的列和触发器，只统计仍存在的表上的缺项。
                missing = tables - visible
                missing.update((t, name) for t, name in triggers - attached if t in visible)
                missing.update((t, c) for t, c in columns - fields if t in visible)
                self.assertEqual(len(missing), 1)
                omissions.update(missing)
        self.assertEqual(len(omissions), len(INCOMPLETE))

    def test_preserves_existing_file(self):
        path = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'existing'
        path.write_bytes(b'original')
        with self.assertRaises(FileExistsError):
            create_fixture(path, 'damaged')
        self.assertEqual(path.read_bytes(), b'original')

    def run_probe(self, fault=None):
        paths = set()

        def probe(command, *, env, stdin, capture_output, timeout):
            _, path, _ = command
            self.assertTrue(path.is_absolute())
            self.assertNotIn(path, paths)
            paths.add(path)
            case = path.parent.name
            message = {'missing': '未找到本机工作区', 'damaged': '损坏。请保留原文件'}.get(
                case, '无法识别此工作区。请保留原文件')
            if case == 'groups':
                if fault == 'timeout':
                    raise subprocess.TimeoutExpired(command, timeout)
                if fault == 'changed':
                    path.write_bytes(b'changed')
                if fault == 'disclosure':
                    message += env['DBSPOKE_AGENT_TOKEN']
                if fault == 'auth':
                    message = '此请求超出 Agent 授权范围或授权已撤销'
                if fault == 'advice':
                    message = '无法识别此工作区'
                if fault == 'panic':
                    message += 'panicked'
                if fault == 'crash':
                    return subprocess.CompletedProcess(command, 101, b'', message.encode())
                if fault == 'stdout':
                    return subprocess.CompletedProcess(command, 1, b'hello', message.encode())
            return subprocess.CompletedProcess(command, 1, b'', message.encode())

        with patch.object(subprocess, 'run', side_effect=probe), redirect_stdout(io.StringIO()):
            check('fixture')
        return paths

    def test_isolation(self):
        paths = self.run_probe()
        self.assertIn('previous_version', {path.parent.name for path in paths})
        self.assertEqual(len(paths), len(INCOMPLETE) + 4)
        self.assertTrue(all(not p.parent.exists() for p in paths))

    def test_reject_false_positives(self):
        for fault in ('auth', 'advice', 'crash', 'panic', 'stdout', 'timeout', 'changed', 'disclosure'):
            with self.subTest(fault=fault), self.assertRaisesRegex(SystemExit, 'groups'):
                self.run_probe(fault)
