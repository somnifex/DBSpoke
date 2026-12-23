"""验证桌面写入验收能发现过早执行和错误目标。"""

import contextlib
import io
import runpy
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock


class WriteEvidenceTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name).resolve()
        self.files = [root / 'DemoA.db', root / 'DemoB.db']
        for path in self.files:
            with contextlib.closing(sqlite3.connect(path)) as db:
                db.executescript("CREATE TABLE items(id INTEGER PRIMARY KEY,note TEXT);"
                                 "INSERT INTO items VALUES(1,'alpha'),(2,'beta');")
        script = Path(__file__).with_name('verify-linux-desktop.py')
        self.check = runpy.run_path(str(script))['check_write_decisions']
        self.descriptions = {
            ('Agent 请求更新一行记录', 'dialog'): '未设置，无法在工作台撤销',
            ('拒绝', 'button'): '限时授权',
            ('取消', 'button'): '所有 SQLite 写入都将免确认，恢复每次确认',
        }
        self.check.__globals__.update(
            home=root, database=self.files[0], expect_button_focus=Mock(),
            item=lambda *args: Mock(description=self.descriptions.get(args, '')),
            find=Mock(return_value=None), wait=lambda check, label: self.assertTrue(check(), label),
            key=lambda key: self.decide('denied'), click=self.click,
        )
        self.states = {}
        self.fault = None

    def write(self, target):
        with contextlib.closing(sqlite3.connect(self.files[target])) as db:
            db.execute("UPDATE items SET note='confirmed-note' WHERE id=1")
            db.commit()

    def decide(self, state):
        self.states[next(reversed(self.states))] = state

    def click(self, label):
        if label == '仅允许本次':
            self.decide('approved')
            if self.fault == 'early':
                self.write(0)

    def call(self, tool, args):
        request = args.get('requestId', args.get('request_id'))
        if tool == 'write_records':
            if request not in self.states:
                self.states[request] = 'pending'
            elif self.states[request] == 'approved':
                self.write(0)
                if self.fault == 'other':
                    self.write(1)
                self.states[request] = 'succeeded'
            elif self.fault == self.states[request]:
                # 故意多提交两次，最终行值和回执都与正常场景相同。
                with contextlib.closing(sqlite3.connect(self.files[1])) as db:
                    for value in ('unexpected', 'alpha'):
                        db.execute('UPDATE items SET note=? WHERE id=1', (value,))
                        db.commit()
        elif tool == 'cancel_write_request':
            self.states[request] = 'canceled'
        else:
            self.assertEqual(tool, 'write_request_status')
        state = self.states[request]
        return {'requestId': request, 'state': state, 'affected': 1 if state == 'succeeded' else None}

    def test_inconsistent_receipts(self):
        for tool, state, field, value, message in [
            ('cancel_write_request', 'canceled', 'requestId', 'other', '请求编号'),
            ('write_records', 'succeeded', 'requestId', 'other', '请求编号'),
            ('write_request_status', 'approved', 'affected', 1, '未执行'),
            ('write_request_status', 'succeeded', 'affected', 2, '只影响一行'),
            ('write_records', 'succeeded', 'affected', True, '只影响一行'),
        ]:
            with self.subTest(tool=tool, state=state, field=field, value=value):
                self.states.clear()
                with contextlib.closing(sqlite3.connect(self.files[0])) as db:
                    db.execute("UPDATE items SET note='alpha' WHERE id=1")
                    db.commit()

                def inconsistent(name, args):
                    receipt = self.call(name, args)
                    if name == tool and receipt['state'] == state:
                        receipt[field] = value
                    return receipt

                with self.assertRaisesRegex(AssertionError, message):
                    self.check(inconsistent, 'demo')

    def test_single_update(self):
        with contextlib.redirect_stdout(io.StringIO()):
            self.check(self.call, 'demo')
        self.assertEqual(list(self.states.values()), ['denied', 'canceled', 'succeeded'])

    def run_default(self, *, restore=True, persist=True):
        enabled = confirming = False

        def click(label):
            nonlocal confirming, enabled
            if label == '此连接默认允许…':
                confirming = True
            elif label == '确认默认允许':
                self.assertTrue(confirming)
                confirming, enabled = False, persist
                self.decide('approved')
            else:
                self.click(label)

        def escape(key):
            nonlocal confirming
            self.assertEqual(key, 'Escape')
            if confirming:
                confirming = False
            else:
                self.decide('denied')

        def call(tool, args):
            request = args.get('requestId')
            if tool == 'write_records' and self.states.get(request) is None and enabled:
                self.states[request] = 'approved'
            if tool == 'write_records' and self.states.get(request) == 'approved':
                self.apply_request(args)
                self.states[request] = 'succeeded'
            return self.call(tool, args)

        def reset():
            nonlocal enabled
            if restore:
                enabled = False

        self.check.__globals__.update(click=click, key=escape)
        with contextlib.redirect_stdout(io.StringIO()):
            self.check(call, 'demo', restore_confirmation=reset)

    def test_default_approval_can_be_restored(self):
        self.run_default()
        self.assertEqual(list(self.states.values()), ['denied', 'canceled'] + ['succeeded'] * 5)

    def test_stale_scope_on_cancel_is_detected(self):
        self.descriptions['取消', 'button'] = '限时授权'
        with self.assertRaisesRegex(AssertionError, '缺少免确认范围'):
            self.run_default()

    def test_missing_default_approval_is_detected(self):
        with self.assertRaisesRegex(AssertionError, '回执状态'):
            self.run_default(persist=False)

    def test_stale_default_approval_is_detected(self):
        with self.assertRaisesRegex(AssertionError, '回执状态'):
            self.run_default(restore=False)

    def apply_request(self, args):
        with contextlib.closing(sqlite3.connect(self.files[0])) as db:
            db.execute('UPDATE items SET note=? WHERE id=? AND note=?', (
                args['values'][0]['value']['value'], args['key'][0]['value']['value'],
                args['expected'][0]['value']['value']))
            db.commit()

    def run_timed(self, *, duration=60, expire=True):
        clock = Mock()
        now = 1000
        lease = None

        def advance(seconds):
            nonlocal now
            now += seconds

        def click(label):
            nonlocal lease
            if label == '限时允许':
                lease = ('demo', next(reversed(self.states)), None, now + duration)
                self.decide('approved')
            else:
                self.click(label)

        read_rows = self.check.__globals__['read']

        def read(query, path=None):
            if path is not None:
                return read_rows(query, path)
            if query == 'SELECT unixepoch()':
                return [(now,)]
            self.assertIn('FROM agent_write_leases', query)
            return [(*lease, now)]

        def call(tool, args):
            request = args.get('requestId')
            if lease and tool == 'write_records' and (now < lease[3] or not expire):
                if self.states.get(request) in ('approved', None):
                    self.apply_request(args)
                    self.states[request] = 'succeeded'
            return self.call(tool, args)

        clock.sleep.side_effect = advance
        fill = Mock()
        self.check.__globals__.update(click=click, read=read, time=clock, fill=fill)
        with contextlib.redirect_stdout(io.StringIO()):
            self.check(call, 'demo', timed=True)
        fill.assert_called_once_with('授权分钟数，1 至 1440', '1')
        self.assertGreaterEqual(now, 1060)

    def test_timed_approval_expires(self):
        self.run_timed()
        self.assertEqual(list(self.states.values()),
                         ['denied', 'canceled', 'succeeded', 'succeeded', 'succeeded', 'denied'])

    def test_wrong_duration_is_detected(self):
        with self.assertRaisesRegex(AssertionError, '一分钟'):
            self.run_timed(duration=900)

    def test_approval_still_applied_after_expiry_is_detected(self):
        with self.assertRaisesRegex(AssertionError, '回执状态'):
            self.run_timed(expire=False)

    def test_approval_must_not_change_rows(self):
        self.fault = 'early'
        with self.assertRaisesRegex(AssertionError, 'DemoA'):
            self.check(self.call, 'demo')

    def test_repeat_must_only_return_saved_receipt(self):
        for state in ('denied', 'canceled', 'succeeded'):
            with self.subTest(state=state):
                self.states.clear()
                self.fault = state
                with self.assertRaisesRegex(AssertionError, f'{state} 请求后发生了额外写入'):
                    self.check(self.call, 'demo')

    def test_other_database_must_stay_unchanged(self):
        self.fault = 'other'
        with self.assertRaisesRegex(AssertionError, 'DemoB'):
            self.check(self.call, 'demo')
