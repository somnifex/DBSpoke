"""桌面验收只等待当前隔离会话的文档挂载释放。"""
import errno
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch


wait_for_document_portal = runpy.run_path(
    str(Path(__file__).with_name('verify-linux-desktop.py'))
)['wait_for_document_portal']


class PortalCleanupTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.doc = self.root / 'runtime' / 'doc'

    def test_missing_or_regular_directory(self):
        with patch('time.sleep', side_effect=AssertionError):
            wait_for_document_portal(self.root)
            self.doc.mkdir(parents=True)
            wait_for_document_portal(self.root)

    def test_disconnect_then_detach(self):
        with patch('os.path.ismount', side_effect=[True, False, False]) as mounted, patch.object(
            Path, 'lstat', side_effect=[OSError(errno.ENOTCONN, 'disconnected'), FileNotFoundError()]
        ), patch('time.sleep') as sleep:
            wait_for_document_portal(self.root)
            mounted.assert_called_with(self.doc)
            self.assertEqual(sleep.call_count, 2)

    def test_stuck_mount_fails(self):
        with patch('os.path.ismount', return_value=True), patch('time.monotonic', side_effect=[0, 4]):
            with self.assertRaises(TimeoutError):
                wait_for_document_portal(self.root)

    def test_other_error_fails_immediately(self):
        with patch('os.path.ismount', return_value=False), patch.object(
            Path, 'lstat', side_effect=PermissionError()
        ), patch('time.sleep', side_effect=AssertionError):
            with self.assertRaises(PermissionError):
                wait_for_document_portal(self.root)
