"""长会话采样必须来自相同的浏览器和渲染进程，并覆盖全部指定轮次。"""

import io
import json
import runpy
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

from verify_session_memory import verify_memory


class WebKitMemoryTest(unittest.TestCase):
    def setUp(self):
        script = Path(__file__).with_name('verify-linux-desktop.py')
        self.sample = runpy.run_path(str(script))['sample_memory']
        self.proc = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.dict(self.sample.__globals__, Path=lambda _: self.proc))
        self.output = io.StringIO()
        self.enterContext(redirect_stdout(self.output))

    def capture(self, children, previous=None):
        for pid, name in {'1': 'dbspoke', **children}.items():
            folder = self.proc / pid
            folder.mkdir(exist_ok=True)
            (folder / 'status').write_text(f'Name: {name}\nVmRSS: 2048 kB\nRssAnon: 1024 kB\n')
        task = self.proc / '1/task/1'
        task.mkdir(parents=True, exist_ok=True)
        (task / 'children').write_text(' '.join(children))
        return self.sample(1, '空闲', expected_renderer=previous)

    def test_desktop_mapping_totals_exclude_renderer_and_unrelated_regions(self):
        self.capture({'3': 'WebKitWebProces'})
        self.assertIn('桌面映射不可读', self.output.getvalue())
        data = (
            '1000-2000 rw-p 00000000 00:00 0 [anon:WKFastMalloc]\nAnonymous: 4 kB\nSwap: 0 kB\n'
            '2000-5000 rw-p 00000000 00:00 0\nAnonymous: 8 kB\nSwap: 4 kB\nSwapPss: 4 kB\n'
            '5000-8000 rw-p 00000000 00:00 0 [anon:WKFastMalloc]\nAnonymous: 8 kB\nSwap: 0 kB\n'
        )
        (self.proc / '1/smaps').write_text(data)
        self.output.truncate(0)
        self.output.seek(0)
        self.capture({'3': 'WebKitWebProces'})
        self.assertIn('桌面映射 空闲 KiB，匿名 20，其中 WKFastMalloc 匿名 12，换出 4', self.output.getvalue())
        self.assertIn('渲染映射不可读', self.output.getvalue())

    def test_renderer_mapping_excludes_network_and_file_name_suffix(self):
        children = {'2': 'WebKitNetworkPr', '3': 'WebKitWebProcess'}
        self.capture(children)
        (self.proc / '2/smaps').write_text('1000-2000 rw-p 00000000 00:00 0 [anon:WKFastMalloc]\nAnonymous: 99 kB\n')
        (self.proc / '3/smaps').write_text(
            '1000-5000 rw-p 00000000 00:00 0 [anon:WKFastMalloc]\nAnonymous: 12 kB\nSwap: 4 kB\n'
            '5000-9000 rw-p 00000000 08:01 1 /private/file [anon:WKFastMalloc]\nAnonymous: 8 kB\nSwap: 8 kB\n'
        )
        self.capture(children)
        self.assertIn('渲染映射 空闲 KiB，匿名 20，其中 WKFastMalloc 匿名 12，换出 12', self.output.getvalue())
        self.assertNotIn('/private', self.output.getvalue())
        self.assertNotIn('99', self.output.getvalue())

    def test_unnamed_is_distinct_from_zero(self):
        parse = self.sample.__globals__['process_mappings']
        header = '1000-2000 rw-p 00000000 00:00 0 '
        self.assertEqual(parse([header + '[heap]', 'Anonymous: 0 kB']), (0, 0, None))
        self.assertEqual(parse([header + '[anon:WKFastMalloc]', 'Anonymous: 0 kB']), (0, 0, 0))

    def test_renderer_must_stay_alive(self):
        first = self.capture({'2': 'WebKitNetworkPr', '3': 'WebKitWebProces'})
        self.assertEqual(first, '3')
        self.assertEqual(self.capture({'3': 'WebKitWebProcess'}, first), first)
        with self.assertRaisesRegex(AssertionError, '更换'):
            self.capture({'4': 'WebKitWebProces'}, first)

    def test_network_only_or_multiple_renderers(self):
        for children in [{'2': 'WebKitNetworkPr'}, {'3': 'WebKitWebProces', '4': 'WebKitWebProces'}]:
            with self.subTest(children=children), self.assertRaisesRegex(AssertionError, '唯一'):
                self.capture(children)


class SessionMemoryTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.samples = []
        for turn, phase, elapsed in [(0, 'ready', 1), (1, 'loaded', 8), (1, 'closed', 10),
                                     (2, 'loaded', 15), (2, 'closed', 17), (2, 'idle30', 47), (2, 'idle', 62)]:
            self.samples.append(dict(round=turn, phase=phase, elapsed=elapsed, rows=5000, idleSeconds=45,
                                     idleEvery=0, handles=400, threads=31, app=1048576, total=4194304.0, filesOnly=False,
                                     blankOnly=False, cancelOpen=False,
                                     views=[dict(id=55, role='browser', bytes=1048576),
                                            dict(id=56, role='renderer', bytes=2097152)]))
            if turn:
                self.samples[-1]['exclusiveRead'] = [True, True]

    def report(self, mode='query', *, interrupted=False, recovery=False, interval=0, trace=False):
        (self.root / 'memory.jsonl').write_text(''.join(json.dumps(s) + '\n' for s in self.samples), encoding='utf-8')
        with redirect_stdout(io.StringIO()) as output:
            verify_memory(self.root, 5000, 2, 30 if recovery else 45, interval, mode=mode,
                          interrupted=interrupted, observe_recovery=recovery, trace_export=trace)
        return output.getvalue()

    def test_retry_metadata_does_not_replace_a_sample(self):
        self.samples[2]['retry'] = dict(id=71, field='CommandLine')
        self.assertIn('第 1 轮 closed 进程 71 退出后重采', self.report())
        self.samples.pop()
        self.assertNotIn('PASS', self.report(interrupted=True))
        with self.assertRaisesRegex(ValueError, '采样缺失'):
            self.report()

    def test_retry_rejects_live_pid_extra_fields_and_invalid_reason(self):
        for retry in (None, {}, dict(id=56, field='CommandLine'), dict(id=True, field='CommandLine'),
                      dict(id=71, field='PrivatePageCount', command='private'), dict(id=71, field='unknown')):
            with self.subTest(retry=retry), self.assertRaisesRegex(ValueError, '重采记录无效'):
                self.samples[1]['retry'] = retry
                self.report()

    def add_export_samples(self):
        for i in (3, 1):
            loaded = self.samples[i]
            loaded['elapsed'] -= 1  # 留出三个采样点，关闭后仍须等待两秒。
            for j, phase in enumerate(('cancelledCopy', 'exportedCsv', 'savedCopy'), 1):
                self.samples.insert(i + j, dict(loaded, phase=phase, elapsed=loaded['elapsed'] + j / 4,
                                                app=loaded['app'] * j, total=loaded['total'] + loaded['app'] * (j - 1)))
        for sample in self.samples:
            sample.update(freeKiB=1024, buildProcesses=0)

    def test_export_steps_compare_with_previous_phase_in_same_round(self):
        self.add_export_samples()
        report = self.report(trace=True)
        self.assertIn('2 cancelledCopy +0.00 +0.00', report)
        self.assertIn('1 exportedCsv +1.00 +1.00', report)
        self.assertIn('2 savedCopy +1.00 +1.00', report)
        with self.assertRaisesRegex(ValueError, '至少一轮查询'):
            self.report(mode='files', trace=True)

    def test_export_interruption_and_out_of_order(self):
        self.add_export_samples()
        with patch.dict(self.samples[2], phase='exportedCsv'):
            with self.assertRaisesRegex(ValueError, 'cancelledCopy 采样顺序'):
                self.report(trace=True)
        self.samples = self.samples[:3]
        report = self.report(trace=True, interrupted=True)
        self.assertIn('下一待采阶段 第 1 轮 exportedCsv', report)
        self.assertNotIn('PASS', report)
        with self.assertRaisesRegex(ValueError, '缺失'):
            self.report(trace=True)

    def test_load_sample_cannot_disappear_after_ready(self):
        self.samples[0].update(freeKiB=1024, buildProcesses=0)
        with self.assertRaisesRegex(ValueError, '第 1 轮 loaded 系统'):
            self.report()

    def add_recovery(self):
        self.samples.pop()
        for sample in self.samples:
            sample['idleSeconds'] = 30
            sample.update(freeKiB=2048, buildProcesses=0)
        self.samples[-1]['phase'] = 'idle'
        for seconds in (120, 300, 600):
            self.samples.append(dict(self.samples[-1], phase=f'idle{seconds}', elapsed=17 + seconds,
                                     app=524288, total=3670016))

    def test_recovery_reports_system_load_including_interrupted_prefix(self):
        self.add_recovery()
        self.samples[1].update(freeKiB=1024, buildProcesses=3)
        report = self.report(recovery=True)
        self.assertIn('系统可用内存 1.00 至 2.00 MiB，检测到构建进程的采样 1/9', report)
        self.samples.pop()
        self.assertIn('构建进程的采样 1/8', self.report(recovery=True, interrupted=True))

    def test_recovery_requires_valid_system_samples(self):
        self.add_recovery()
        for field in ('freeKiB', 'buildProcesses'):
            for value in (None, -1, True, 1.5):
                with self.subTest(field=field, value=value), patch.dict(self.samples[1], {field: value}):
                    with self.assertRaisesRegex(ValueError, '第 1 轮 loaded 系统'):
                        self.report(recovery=True)

    def test_recovery_baseline_and_interrupt(self):
        self.add_recovery()
        report = self.report(recovery=True)
        self.assertIn('600 -0.50 -0.50 +0.00', report)
        self.assertNotIn('第 2 轮减第 2 轮', report)
        self.samples.pop()
        with self.assertRaisesRegex(ValueError, '缺失'):
            self.report(recovery=True)
        pending = self.report(recovery=True, interrupted=True)
        self.assertIn('下一待采阶段 第 2 轮 idle600', pending)
        self.assertNotIn('PASS', pending)

    def test_recovery_preserves_first_to_last_idle_comparison(self):
        self.add_recovery()
        for sample in self.samples:
            sample['idleEvery'] = 1
            if sample['round'] == 2:
                sample['elapsed'] += 30
        self.samples.insert(3, dict(self.samples[2], phase='idle', elapsed=40, app=2097152, total=5242880))
        report = self.report(recovery=True, interval=1)
        self.assertIn('第 2 轮减第 1 轮 -1.00 -1.00', report)
        for seconds in (120, 300, 600):
            self.assertIn(f'{seconds} -0.50 -0.50', report)

    def test_recovery_rejects_wrong_timing_order_and_identity(self):
        self.add_recovery()
        last = self.samples[-1]
        for patch, error in [({'elapsed': 610}, '采样时间'), ({'phase': 'idle300'}, '采样顺序'),
                             ({'exclusiveRead': [False, True]}, '全部释放'),
                             ({'views': [last['views'][0], dict(last['views'][1], id=123)]}, '进程已更换')]:
            self.samples[-1] = dict(last, **patch)
            with self.subTest(field=next(iter(patch))), self.assertRaisesRegex(ValueError, error):
                self.report(recovery=True)

    def test_recovery_requires_last_idle_baseline(self):
        for rounds, seconds in [(0, 30), (1, 45)]:
            with self.assertRaisesRegex(ValueError, '空闲基线'):
                verify_memory(self.root, 5000, rounds, seconds, 0, observe_recovery=True)

    def test_interrupted_before_ready(self):
        with redirect_stdout(io.StringIO()) as output:
            verify_memory(self.root, 5000, 2, 45, 0, interrupted=True)
        self.assertIn('最后有效阶段 无，下一待采阶段 第 0 轮 ready', output.getvalue())
        with self.assertRaises(FileNotFoundError):
            verify_memory(self.root, 5000, 2, 45, 0)

    def test_interruption_after_last_sample_or_during_idle(self):
        report = self.report(interrupted=True)
        self.assertIn('下一待采阶段 无', report)
        self.assertNotIn('PASS', report)
        self.samples.pop()
        report = self.report(interrupted=True)
        self.assertIn('最后有效阶段 第 2 轮 idle30，下一待采阶段 第 2 轮 idle', report)
        self.assertNotIn('PASS', report)

    def test_interruption_rejects_non_prefix_and_corrupt_data(self):
        self.samples.append(self.samples[-1])
        with self.assertRaisesRegex(ValueError, '多余'):
            self.report(interrupted=True)
        del self.samples[-2:]
        self.report(interrupted=True)
        with (self.root / 'memory.jsonl').open('a', encoding='utf-8') as stream:
            stream.write('{')
        with self.assertRaisesRegex(ValueError, '第 2 轮 idle 采样 JSON 损坏'):
            verify_memory(self.root, 5000, 2, 45, 0, interrupted=True)
        del self.samples[2]
        with self.assertRaisesRegex(ValueError, '顺序'):
            self.report(interrupted=True)

    def test_long_idle_measured_from_close(self):
        self.assertIn('2 4.00 1.00 2.00 1.00', self.report())
        self.samples[-1]['elapsed'] = 48
        with self.assertRaisesRegex(ValueError, '时间'):
            self.report()

    def test_missing_tail_and_duplicate_phase(self):
        last = self.samples.pop()
        with self.assertRaisesRegex(ValueError, '缺失'):
            self.report()
        self.samples.append(last)
        self.samples[-2]['phase'] = 'idle'
        with self.assertRaisesRegex(ValueError, '顺序'):
            self.report()

    def test_process_replacement_even_with_equal_total(self):
        for index in (0, 1):
            with self.subTest(index=index):
                view = self.samples[2]['views'][index]
                view['id'] = 98
                with self.assertRaisesRegex(ValueError, '更换'):
                    self.report()
                view['id'] = 55 + index

    def test_duplicate_pid(self):
        self.samples[-1]['views'][1]['id'] = 55
        with self.assertRaisesRegex(ValueError, '重复'):
            self.report()

    def test_invalid_desktop_resource_counts(self):
        for field in ('handles', 'threads'):
            for bad in (None, 0, -1, True, 1.5):
                with self.subTest(field=field, bad=bad):
                    sample = self.samples[-1].copy()
                    if bad is None:
                        del self.samples[-1][field]
                    else:
                        self.samples[-1][field] = bad
                    with self.assertRaisesRegex(ValueError, '句柄或线程'):
                        self.report()
                    self.samples[-1] = sample

    def test_idle_report_includes_desktop_counts(self):
        self.samples[-1].update(handles=720, threads=33)
        self.assertIn('桌面句柄 720，线程 33', self.report())

    def test_inconsistent_accounting(self):
        self.samples[1]['total'] += 1
        with self.assertRaisesRegex(ValueError, '合计'):
            self.report()

    def test_false_or_missing_file_probe(self):
        for checks in ([True], [True, False], [True, 1]):
            with self.subTest(checks=checks):
                self.samples[1]['exclusiveRead'] = checks
                with self.assertRaisesRegex(ValueError, '未全部释放'):
                    self.report()

    def test_wrong_workload(self):
        self.samples[3]['filesOnly'] = True
        with self.assertRaisesRegex(ValueError, '参数'):
            self.report()

    def test_no_query_controls_are_not_interchangeable(self):
        for sample in self.samples:
            sample.update(filesOnly=True, cancelOpen=True)
        self.assertIn('PASS', self.report('cancel'))
        for mode in ('files', 'blank', 'query'):
            with self.subTest(mode=mode), self.assertRaisesRegex(ValueError, '参数'):
                self.report(mode)
        self.samples[2]['blankOnly'] = True
        with self.assertRaisesRegex(ValueError, '参数'):
            self.report('cancel')

    def test_incomplete_or_non_boolean_mode_is_rejected(self):
        del self.samples[-1]['blankOnly']
        with self.assertRaisesRegex(ValueError, '参数'):
            self.report()
        self.samples[-1]['blankOnly'] = 0
        with self.assertRaisesRegex(ValueError, '参数'):
            self.report()
