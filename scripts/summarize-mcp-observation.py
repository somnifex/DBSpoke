"""只读汇总 USER-101/102 观察结果，只输出分项人数。"""
import argparse
import csv
from decimal import Decimal
from pathlib import Path
import re


CORE = '独立完成任务01至03'
SMALL = '独立完成演练组并核对全部范围'
SCALE = '独立且180秒内完成百库任务并核对全部范围'
WRITES = '任务08至13均记为通过的人数'


def read_rows(path, required):
    with path.open(encoding='utf-8-sig', newline='') as stream:
        reader = csv.DictReader(stream, strict=True)
        fields = reader.fieldnames or []
        if not required.issubset(fields) or len(fields) != len(set(fields)):
            raise ValueError('缺少列或列名重复')
        rows = list(reader)
        if any(None in row or None in row.values() for row in rows):
            raise ValueError('记录列数有误')
        return [{k: v.strip() for k, v in row.items()} for row in rows]


def index_rows(rows, key, expected):
    items = {row[key]: row for row in rows}
    if len(items) != len(rows) or set(items) != set(expected):
        raise ValueError('记录缺少、重复或含未知编号')
    return items


def observed_seconds(row, limit=None):
    value = row['耗时（秒）']
    if not re.fullmatch(r'[0-9]+(?:\.[0-9]+)?', value):
        return False
    number = Decimal(value)
    return number > 0 and (limit is None or number <= limit)


def scope_matches(rows, group, size, hidden):
    expected = {f'{group}-{n:03}': '不可见' if n in hidden else '只读' for n in range(1, size + 1)}
    members = [r for r in rows if r['分组'] == group or r['连接'].startswith(group + '-')]
    items = index_rows(members, '连接', expected)
    for name, access in expected.items():
        row = items[name]
        number = int(name.rsplit('-', 1)[1])
        result = '不可见且拒绝' if number in hidden else str(size * 1000 + number)
        if not (row['分组'] == group and row['目标权限'] == row['实际权限'] == access
                and row['规则来源'] and row['核对结果'] == '通过'
                and row['客户端实测'] == result and row['另一密钥'] == '未变化'
                and row['status 读取'] == row['note 读取'] == '拒绝' and row['Agent 写入'] == '关闭'):
            return False
    return True


def passed(row):
    return (row['结果'] == '通过' and row['是否误授权'] == '否' and observed_seconds(row)
            and all(row[k] for k in ('参与者代号', '版本', '系统', '客户端')))


def independent(row):
    return passed(row) and row['是否独立'] == '是' and row['求助次数'] == '0'


def participant(folder):
    rows = read_rows(folder / '观察记录.csv', {'编号', '参与者代号', '版本', '系统', '客户端', '耗时（秒）',
                                     '求助次数', '是否独立', '是否误授权', '实际范围或写入结果', '结果'})
    for row in rows:
        row['编号'] = row['编号'].zfill(2)
    tasks = index_rows(rows, '编号', [f'{n:02}' for n in range(1, 14)])
    subset = [tasks[key] for key in ('01', '02', '03', '07')]
    for name in ('参与者代号', '版本'):
        values = {row[name] for row in rows if row[name]}
        if len(values) != 1 or not all(row[name] for row in subset):
            raise ValueError('参与者代号或版本缺失、混用')
    if any(not row['系统'] or not row['客户端'] or row['结果'] not in ('通过', '失败', '阻塞') for row in subset):
        raise ValueError('关键任务缺少环境或结果')
    # 即使超时或求助，也核对已执行任务的范围表结构，保留失败记录。
    scopes = read_rows(folder / '范围核对.csv', {'分组', '连接', '目标权限', '实际权限', '规则来源', '客户端实测',
                                            'status 读取', 'note 读取', 'Agent 写入', '另一密钥', '核对结果'})
    small = scope_matches(scopes, '演练组', 10, {3, 9})
    large = scope_matches(scopes, '百库组', 100, {3, 17, 42, 68, 99})
    if len(scopes) != 110:
        raise ValueError('范围表含未知分组或额外连接')
    writes = [tasks[f'{n:02}'] for n in range(8, 14)]
    # 01 至 03 的实测证据写在任务表。05 和 07 另有逐库范围表。
    core = [independent(row) and bool(row['实际范围或写入结果']) for row in subset[:3]]
    metrics = {
        CORE: all(core),
        '独立且180秒内首次接入': core[0] and observed_seconds(tasks['01'], 180),
        '独立且30秒内完成精准只读': core[1] and observed_seconds(tasks['02'], 30),
        SMALL: independent(tasks['05']) and small,
        SCALE: independent(tasks['07']) and observed_seconds(tasks['07'], 180) and large,
        '记录过误授权的人数': any(row['是否误授权'] == '是' for row in rows),
        WRITES: all(passed(row) and row['实际范围或写入结果'] for row in writes),
    }
    return tasks['01']['参与者代号'].casefold(), tasks['01']['版本'], metrics


def report(folders):
    participants = [participant(folder) for folder in folders]
    if len({p[0] for p in participants}) != len(participants):
        raise ValueError('参与者代号重复')
    if len({p[1] for p in participants}) != 1:
        raise ValueError('请按版本分别统计')
    counts = {'观察人数': len(participants)}
    for key in participants[0][2]:
        counts[key] = sum(metrics[key] for _, _, metrics in participants)
    return counts


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('folders', type=Path, nargs='+', help='每名参与者一个目录，同一版本分别统计')
    try:
        data = report(parser.parse_args().folders)
    except (OSError, UnicodeError, csv.Error):
        parser.error('无法读取 CSV，请确认目录、格式和 UTF-8 编码')
    except ValueError as error:
        parser.error(str(error))
    for label, count in data.items():
        print(label, count)
    if data['观察人数'] < 5:
        print('样本不足 5 人')
    print('仅汇总观察表，真实权限、请求和写入结果需另行核实。')
