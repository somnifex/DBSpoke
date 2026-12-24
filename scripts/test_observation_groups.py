"""只在临时目录验证观察连接的隔离与失败回滚。"""
from contextlib import closing
from pathlib import Path
import runpy
import sqlite3
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parent
seed = runpy.run_path(str(SCRIPTS / 'seed-mcp-observation.py'))['seed']
prepare = runpy.run_path(str(SCRIPTS / 'prepare-mcp-observation.py'))['prepare']


class GroupObservationTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = prepare(Path(tmp.name).resolve())
        self.path = self.folder / 'groups-work/workspace.sqlite3'
        self.path.parent.mkdir()
        schema = SCRIPTS.parent / 'crates/core/src/workspace.sql'
        with closing(sqlite3.connect(self.path)) as db:
            for source in (schema, schema.with_name('agent.sql'), schema.with_name('desktop.sql')):
                db.executescript(source.read_text(encoding='utf-8'))

    def test_catalog_only_and_repeat_refused(self):
        seed(self.folder)
        with self.assertRaisesRegex(ValueError, '已使用'):
            seed(self.folder)
        with closing(sqlite3.connect(self.path)) as db:
            rows = db.execute('SELECT g.name,count(*) FROM profiles p JOIN agent_groups g ON g.id=p.group_id '
                              "WHERE p.read_only=1 AND p.credential IS NULL AND p.file_driver='sqlite' GROUP BY g.name")
            self.assertEqual(dict(rows), {'演练组': 10, '百库组': 100})
            for table in ('agent_clients', 'agent_credentials', 'agent_grants', 'agent_scope_policies'):
                self.assertEqual(db.execute('SELECT count(*) FROM ' + table).fetchone(), (0,))

    def test_existing_key_kept(self):
        with closing(sqlite3.connect(self.path)) as db, db:
            db.execute("INSERT INTO agent_clients(id,name) VALUES('fixture','existing')")
        original = self.path.read_bytes()
        with self.assertRaisesRegex(ValueError, '已使用'):
            seed(self.folder)
        self.assertEqual(self.path.read_bytes(), original)

    def test_last_sample_mismatch_rolls_back(self):
        with closing(sqlite3.connect(self.folder/'百库组/百库组-100.sqlite')) as db, db:
            db.execute('UPDATE orders SET id=0')
        with self.assertRaisesRegex(ValueError, '样本身份'):
            seed(self.folder)
        with closing(sqlite3.connect(self.path)) as db:
            for table in ('profiles', 'agent_groups'):
                self.assertEqual(db.execute('SELECT count(*) FROM ' + table).fetchone(), (0,))

    def test_busy_workspace_and_wrong_version(self):
        with closing(sqlite3.connect(self.path)) as db:
            db.execute('BEGIN IMMEDIATE')
            with self.assertRaises(sqlite3.OperationalError):
                seed(self.folder)
            db.rollback()
            db.execute('PRAGMA user_version=1')
        with self.assertRaisesRegex(ValueError, '版本'):
            seed(self.folder)
