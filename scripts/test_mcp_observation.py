"""用临时合成数据验证 MCP 统计，测试结果不计入真人观察。"""
import csv
from pathlib import Path
import runpy
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parent
prepare = runpy.run_path(str(SCRIPTS / 'prepare-mcp-observation.py'))['prepare']
report = runpy.run_path(str(SCRIPTS / 'summarize-mcp-observation.py'))['report']
SCALE = '独立且180秒内完成百库任务并核对全部范围'
CORE = '独立完成任务01至03'


def read(path):
    with path.open(encoding='utf-8-sig', newline='') as stream:
        return list(csv.DictReader(stream))


def save(path, rows):
    with path.open('w', encoding='utf-8-sig', newline='') as stream:
        writer = csv.DictWriter(stream, fieldnames=rows[0].keys())
        writer.writeheader()
        writer.writerows(rows)


class ObservationTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.blank = prepare(Path(tmp.name))

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        self.tasks = read(self.blank / '观察记录.csv')
        self.scope = read(self.blank / '范围核对.csv')
        for task in self.tasks:
            task.update({'参与者代号': 'U01', '版本': 'fixture', '系统': 'test', '客户端': 'test',
                         '结果': '通过', '是否误授权': '否', '是否独立': '是', '求助次数': '0', '耗时（秒）': '180'})
        for task in self.tasks[:3]:
            task['实际范围或写入结果'] = '已核对合成样本'
        for index, item in enumerate(self.scope, 1):
            order_id = 10000 + index if index <= 10 else 100000 + index - 10
            observed = '不可见且拒绝' if item['目标权限'] == '不可见' else str(order_id)
            item.update({'实际权限': item['目标权限'], '规则来源': 'fixture', '核对结果': '通过',
                         '客户端实测': observed, '另一密钥': '未变化',
                         'status 读取': '拒绝', 'note 读取': '拒绝', 'Agent 写入': '关闭'})

    def write(self, folder):
        save(folder / '观察记录.csv', self.tasks)
        save(folder / '范围核对.csv', self.scope)

    def result(self):
        self.write(self.folder)
        return report([self.folder])

    def test_blank_is_not_evidence(self):
        with self.assertRaises(ValueError):
            report([self.blank])

    def test_first_use_missing_outcomes(self):
        # 每次缺一项，分别检查首次接入、精准只读与三项合计，百库另计。
        first = '独立且180秒内首次接入'
        precise = '独立且30秒内完成精准只读'
        self.tasks[1]['耗时（秒）'] = '30'
        for index in range(3):
            with self.subTest(task=index + 1):
                row = self.tasks[index]
                old, row['实际范围或写入结果'] = row['实际范围或写入结果'], '  '
                counts = self.result()
                row['实际范围或写入结果'] = old
                self.assertEqual((counts[CORE], counts[first], counts[precise], counts[SCALE]),
                                 (0, int(index != 0), int(index != 1), 1))

    def test_five_samples_with_missing_outcome_and_help(self):
        folders = []
        for i in range(1, 6):
            folder = self.folder / f'U{i:02}'
            folder.mkdir()
            folders.append(folder)
            for task in self.tasks:
                task['参与者代号'] = folder.name
            self.tasks[1]['实际范围或写入结果'] = '' if i == 4 else '仅订单甲编号'
            self.tasks[2]['求助次数'] = '1' if i == 5 else '0'
            self.write(folder)
        counts = report(folders)
        self.assertEqual((counts['观察人数'], counts[CORE], counts[SCALE]), (5, 3, 5))

    def test_deadline_and_independent_counts(self):
        self.assertEqual(self.result()[SCALE], 1)
        self.tasks[0]['求助次数'] = '1'
        self.assertEqual(self.result()[CORE], 0)
        self.assertEqual(self.result()[SCALE], 1)
        for value in ('180.01', '', '0', '-1', 'NaN', 'Infinity'):
            with self.subTest(value=value):
                self.tasks[6]['耗时（秒）'] = value
                self.assertEqual(self.result()[SCALE], 0)

    def test_time_cells_use_decimal_seconds(self):
        for value in ('_18_0', '1_0', '1e-400', '0.00', '00:03:00', '180 秒', '180.00000000000000001'):
            with self.subTest(value=value):
                self.tasks[6]['耗时（秒）'] = value
                self.assertEqual(self.result()[SCALE], 0)
        for value in (' 0.25 ', '179.99', '180.00'):
            with self.subTest(value=value):
                self.tasks[6]['耗时（秒）'] = value
                self.assertEqual(self.result()[SCALE], 1)

    def test_changed_expectation_cannot_hide_misgrant(self):
        item = next(r for r in self.scope if r['连接'] == '百库组-003')
        item['实际权限'] = item['目标权限'] = '只读'
        self.assertEqual(self.result()[SCALE], 0)

    def test_policy_without_client_evidence_does_not_pass(self):
        for name, field, value in [('百库组-001', '客户端实测', ''), ('百库组-002', '客户端实测', '100001'),
                                   ('百库组-017', '客户端实测', '超时'), ('百库组-099', '客户端实测', '100099'),
                                   ('百库组-042', '另一密钥', ''), ('百库组-100', '另一密钥', '变化')]:
            with self.subTest(name=name, field=field):
                row = next(item for item in self.scope if item['连接'] == name)
                old, row[field] = row[field], value
                self.assertEqual(self.result()[SCALE], 0)
                row[field] = old

    def test_field_and_write_checks_required_for_both_groups(self):
        small = '独立完成演练组并核对全部范围'
        for index in (0, 2, 12, 109):  # 两组中的普通连接和例外
            row = self.scope[index]
            for field, bad in [('status 读取', '允许'), ('note 读取', '允许'), ('Agent 写入', '开启'),
                               ('status 读取', ''), ('note 读取', '超时'), ('Agent 写入', '桌面只读')]:
                with self.subTest(name=row['连接'], field=field, value=bad):
                    old, row[field] = row[field], bad
                    counts = self.result()
                    row[field] = old
                    self.assertEqual((counts[small], counts[SCALE]), (0, 1) if index < 10 else (1, 0))

    def test_unverified_columns_are_blank_and_missing_columns_rejected(self):
        rows = read(self.blank / '范围核对.csv')
        self.assertEqual(len(rows), 110)
        for field in ('status 读取', 'note 读取', 'Agent 写入'):
            self.assertTrue(all(row[field] == '' for row in rows))
        for row in self.scope:
            del row['Agent 写入']
        with self.assertRaisesRegex(ValueError, '缺少列'):
            self.result()

    def test_missing_small_group_read_does_not_affect_large_group(self):
        self.scope[0]['客户端实测'] = ''
        counts = self.result()
        self.assertEqual(counts['独立完成演练组并核对全部范围'], 0)
        self.assertEqual(counts[SCALE], 1)

    def test_incomplete_or_duplicate_scope(self):
        self.scope[-1]['核对结果'] = ''
        self.assertEqual(self.result()[SCALE], 0)
        self.scope[-1] = self.scope[-2]
        with self.assertRaises(ValueError):
            self.result()

    def test_repeat_and_version_mismatch(self):
        self.write(self.folder)
        other = self.folder / 'other'
        other.mkdir()
        for task in self.tasks:
            task['参与者代号'] = 'u01'
        self.write(other)
        with self.assertRaises(ValueError):
            report([self.folder, other])
        for task in self.tasks:
            task.update({'参与者代号': 'U02', '版本': 'different'})
        self.write(other)
        with self.assertRaises(ValueError):
            report([self.folder, other])

    def test_missing_write_outcome_and_misgrant(self):
        self.tasks[7]['结果'] = ''
        self.tasks[6]['是否误授权'] = '是'
        counts = self.result()
        self.assertEqual(counts[SCALE], 0)
        self.assertEqual(counts['记录过误授权的人数'], 1)
        self.assertEqual(counts['任务08至13均记为通过的人数'], 0)

    def test_small_group_and_large_group_are_independent(self):
        metric = '独立完成演练组并核对全部范围'
        self.assertEqual(self.result()[metric], 1)
        item = next(r for r in self.scope if r['连接'] == '演练组-009')
        item['实际权限'] = item['目标权限'] = '只读'
        counts = self.result()
        self.assertEqual(counts[metric], 0)
        self.assertEqual(counts[SCALE], 1)
        self.scope.remove(item)
        with self.assertRaises(ValueError):
            self.result()

    def test_missing_write_evidence(self):
        metric = '任务08至13均记为通过的人数'
        for row in self.tasks[7:]:
            row['实际范围或写入结果'] = '合成核对结果'
        self.assertEqual(self.result()[metric], 1)
        for field, value in [('实际范围或写入结果', ' '), ('客户端', ''), ('是否误授权', '是'), ('耗时（秒）', 'NaN')]:
            with self.subTest(field=field):
                row = self.tasks[10]
                old, row[field] = row[field], value
                self.assertEqual(self.result()[metric], 0)
                row[field] = old

    def test_first_use_deadlines_and_missing_time(self):
        first = '独立且180秒内首次接入'
        precise = '独立且30秒内完成精准只读'
        self.tasks[1]['耗时（秒）'] = '30'
        counts = self.result()
        self.assertEqual((counts[first], counts[precise]), (1, 1))
        self.tasks[0]['耗时（秒）'] = '180.01'
        self.tasks[1]['耗时（秒）'] = '30.01'
        counts = self.result()
        self.assertEqual((counts[first], counts[precise], counts[CORE]), (0, 0, 1))
        self.tasks[0]['耗时（秒）'] = ''
        self.assertEqual(self.result()[CORE], 0)

    def test_duplicate_even_if_task_timed_out(self):
        self.tasks[6]['耗时（秒）'] = '181'
        self.scope[-1] = self.scope[-2]
        with self.assertRaises(ValueError):
            self.result()
