"""USER-101/102。在独立观察目录预置 110 个只读连接，不创建密钥或授予访问权限。"""
import argparse
from contextlib import closing
from pathlib import Path
import sqlite3
import uuid


GROUPS = (('演练组', 10), ('百库组', 100))
EMPTY_TABLES = ('profiles', 'agent_groups', 'agent_clients', 'agent_credentials', 'agent_grants',
                'agent_rules', 'agent_targets', 'desktop_leases', 'agent_scope_policies', 'agent_intents', 'agent_audit', 'query_history', 'agent_changes')


def regular_file(folder, child):
    path = folder / child
    if (not path.is_file() or path.resolve() != path or path.stat().st_nlink != 1):
        raise ValueError('需要独立观察目录中的普通文件')
    return path


def seed(folder):
    folder = folder.absolute()
    if (not folder.name.startswith('mcp-observation-') or folder != folder.resolve()
            or not (folder / '任务卡.csv').is_file() or not (folder / '范围核对.csv').is_file()):
        raise ValueError('请指定生成器创建的独立观察目录')
    workspace = regular_file(folder, 'groups-work/workspace.sqlite3')
    with closing(sqlite3.connect(workspace.as_uri() + '?mode=rw', uri=True, timeout=0)) as db, db:
        db.execute('PRAGMA foreign_keys=ON')
        db.execute('BEGIN IMMEDIATE')
        if (db.execute('PRAGMA application_id').fetchone() != (0x44425350,)
                or db.execute('PRAGMA user_version').fetchone() != (3,)):
            raise ValueError('工作区标记或版本不符')
        for table in EMPTY_TABLES:
            if db.execute('SELECT 1 FROM ' + table + ' LIMIT 1').fetchone():
                raise ValueError('工作区已使用，请用新的观察目录')
        policy = db.execute('SELECT revision,policy_revision FROM agent_policy WHERE id=1').fetchone()
        if policy != (0, 0):
            raise ValueError('工作区默认策略已修改')
        for group, size in GROUPS:
            group_id = str(uuid.uuid4())
            db.execute('INSERT INTO agent_groups(id,name) VALUES(?,?)', (group_id, group))
            for number in range(1, size + 1):
                name = f'{group}-{number:03}'
                path = regular_file(folder, f'{group}/{name}.sqlite')
                with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as sample:
                    record = sample.execute('SELECT id,status,note FROM orders LIMIT 2').fetchall()
                    if record != [(size * 1000 + number, '待处理', name)]:
                        raise ValueError(f'{name} 样本身份或初始数据不符')
                db.execute('INSERT INTO profiles(id,name,path,read_only,group_id) VALUES(?,?,?,1,?)',
                           (str(uuid.uuid4()), name, str(path), group_id))
        if db.execute('PRAGMA foreign_key_check').fetchone():
            raise ValueError('分组和连接引用异常')
    return workspace


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('folder', type=Path, help='独立观察目录，调试桌面须已初始化 groups-work 并退出')
    try:
        workspace = seed(parser.parse_args().folder)
    except (ValueError, OSError, sqlite3.Error) as error:
        parser.error(str(error))
    print('预置完成，10 个演练连接和 100 个百库连接均为桌面只读。')
    print(workspace)
