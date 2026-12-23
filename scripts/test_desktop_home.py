"""验证实际 launch 调度下临时目录的生命周期，使用模拟桌面进程。"""
import io
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


SCRIPT = str(Path(__file__).with_name('verify-linux-desktop.py'))
launch = runpy.run_path(SCRIPT)['launch']


class SqlEditorTests(unittest.TestCase):
    def test_input_requires_current_focused_editor_and_exact_text(self):
        check = launch.__globals__['sql_matches']
        editor = Mock()
        find = Mock(side_effect=[None, editor, editor, editor])
        editor.getState.return_value.contains.side_effect = [False, True, True]
        editor.queryText.return_value.getText.side_effect = ['SELECT ', 'SELECT 1']
        with patch.dict(check.__globals__, find=find, pyatspi=SimpleNamespace(STATE_FOCUSED=1)):
            self.assertFalse(check('SELECT 1'))
            self.assertFalse(check('SELECT 1'))
            self.assertFalse(check('SELECT 1'))
            self.assertTrue(check('SELECT 1'))
        find.assert_called_with('SQL 编辑器', 'entry')
        self.assertEqual(find.call_count, 4)


class DesktopHomeTests(unittest.TestCase):
    def setUp(self):
        self.parent = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.enterContext(patch.object(tempfile, 'tempdir', str(self.parent)))
        self.enterContext(patch.object(sys, 'platform', 'linux'))
        self.enterContext(patch.object(os, 'geteuid', return_value=1000, create=True))
        self.args = SimpleNamespace(version='0.1.0', startup_only=Path(__file__), pinyin=False,
                                    orca=False, parallel_queries=False, http_access=False,
                                    http_write=False, http_program=None, catalog_tables=None,
                                    stress=False)
        self.run_process = self.enterContext(patch.object(subprocess, 'run', side_effect=self.simulate))

    def simulate(self, cmd, *, check, cwd, env):
        self.assertEqual(cwd.parent, self.parent)
        self.assertEqual(Path(env['HOME']), cwd)
        self.marker = cwd / 'runtime' / 'doc' / 'keep.txt'
        self.marker.parent.mkdir()
        self.marker.write_bytes(b'keep')
        return subprocess.CompletedProcess(cmd, 7)

    def test_stress_paste_is_opt_in_and_forwarded_to_isolated_display(self):
        for flags in ([], ['--stress-paste']):
            with self.subTest(flags=flags), patch.object(sys, 'argv', [SCRIPT, '0.1.0', '--stress', '8', *flags]):
                with self.assertRaises(SystemExit) as result:
                    runpy.run_path(SCRIPT, run_name='__main__')
                self.assertEqual(result.exception.code, 7)
                cmd = self.run_process.call_args.args[0]
                self.assertEqual(cmd[0], 'xvfb-run')
                self.assertEqual(cmd[cmd.index('--isolated'):], ['--isolated', '--stress', '8', *flags])
                self.assertEqual(list(self.parent.iterdir()), [])

    def test_stress_paste_requires_stress(self):
        with patch.object(sys, 'argv', [SCRIPT, '0.1.0', '--parallel-queries', '--stress-paste']), \
                patch.object(sys, 'stderr', new_callable=io.StringIO) as errors:
            with self.assertRaises(SystemExit) as result:
                runpy.run_path(SCRIPT, run_name='__main__')
        self.assertEqual(result.exception.code, 2)
        self.assertIn('多标签对照参数只用于 --stress', errors.getvalue())
        self.run_process.assert_not_called()

    def test_timeout_preserves_mounted_tree(self):
        with patch('os.path.ismount', return_value=True), patch('time.monotonic', side_effect=[0, 4]):
            with self.assertRaises(TimeoutError):
                launch(self.args)
        self.assertTrue(self.marker.is_file())
        self.assertEqual(self.marker.read_bytes(), b'keep')

    def test_inspection_failure_preserves_tree(self):
        with patch('os.path.ismount', side_effect=PermissionError('portal')):
            with self.assertRaises(PermissionError):
                launch(self.args)
        self.assertTrue(self.marker.is_file())

    def test_release_preserves_child_status_and_removes_home(self):
        with patch('os.path.ismount', side_effect=[True, False]), patch('time.sleep'):
            self.assertEqual(launch(self.args), 7)
        self.assertEqual(list(self.parent.iterdir()), [])

    def test_launch_error_cleans_unmounted_home(self):
        self.run_process.side_effect = FileNotFoundError('xvfb-run')
        with self.assertRaisesRegex(FileNotFoundError, 'xvfb-run'):
            launch(self.args)
        self.assertEqual(list(self.parent.iterdir()), [])
