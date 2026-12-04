import contextlib
import io
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest

from run_bounded import run


class BoundedRunTests(unittest.TestCase):
    def test_preserves_command_exit_status(self):
        with tempfile.TemporaryDirectory() as root, contextlib.redirect_stdout(io.StringIO()):
            for code in (0, 7):
                self.assertEqual(run([sys.executable, '-c', f'raise SystemExit({code})'],
                                     5, 'fixture', root), code)
            self.assertEqual(run([sys.executable, '-c',
                                  'import os, signal; os.kill(os.getpid(), signal.SIGTERM)'],
                                 5, 'fixture', root), 128 + signal.SIGTERM)

    def test_timeout_kills_command_ignoring_termination_and_writes_diagnostics(self):
        with tempfile.TemporaryDirectory() as root, contextlib.redirect_stdout(io.StringIO()):
            pid_path = Path(root) / 'pid'
            command = [sys.executable, '-c',
                       'import os, signal, sys, time; '
                       'signal.signal(signal.SIGTERM, signal.SIG_IGN); '
                       'open(sys.argv[1], "w").write(str(os.getpid())); time.sleep(60)',
                       str(pid_path)]
            start = time.monotonic()
            result = run(command, 0.5, 'fixture', Path(root) / 'diagnostics', grace=0.1)
            self.assertEqual(result, 124)
            self.assertLess(time.monotonic() - start, 15)
            with self.assertRaises(ProcessLookupError):
                os.kill(int(pid_path.read_text()), 0)
            self.assertIn(str(pid_path), (Path(root) / 'diagnostics/processes.txt').read_text())

    def test_cancellation_stops_process_group_and_returns_signal_status(self):
        with tempfile.TemporaryDirectory() as root:
            pid_path = Path(root) / 'pid'
            wrapper = subprocess.Popen([
                sys.executable, str(Path(__file__).with_name('run_bounded.py')),
                '--timeout', '60', '--name', 'cancel fixture', '--', sys.executable, '-c',
                'import os, sys, time; '
                'open(sys.argv[1], "w").write(str(os.getpid())); time.sleep(60)', str(pid_path)],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                deadline = time.monotonic() + 5
                while not pid_path.exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
                self.assertTrue(pid_path.exists())
                wrapper.terminate()
                output, error = wrapper.communicate(timeout=10)
                self.assertEqual(wrapper.returncode, 128 + signal.SIGTERM, output + error)
                with self.assertRaises(ProcessLookupError):
                    os.kill(int(pid_path.read_text()), 0)
            finally:
                if wrapper.poll() is None:
                    wrapper.kill()
                    wrapper.communicate()

    def test_timeout_also_stops_children_in_their_own_session(self):
        with tempfile.TemporaryDirectory() as root, contextlib.redirect_stdout(io.StringIO()):
            child_code = (
                'import os, signal, sys, time; '
                'open(sys.argv[1], "w").write(str(os.getpid())); '
                'signal.signal(signal.SIGTERM, lambda *_: sys.exit(0)); time.sleep(60)')
            parent_code = (
                'import signal, subprocess, sys, time; '
                'child = subprocess.Popen([sys.executable, "-c", sys.argv[1], sys.argv[2]], '
                'start_new_session=True); '
                'signal.signal(signal.SIGTERM, lambda *_: child.wait(timeout=2)); time.sleep(60)')
            pid_path = Path(root) / 'child-pid'
            result = run([sys.executable, '-c', parent_code, child_code, str(pid_path)],
                         0.5, 'detached child fixture', Path(root) / 'diagnostics', grace=0.5)
            self.assertEqual(result, 124)
            with self.assertRaises(ProcessLookupError):
                os.kill(int(pid_path.read_text()), 0)


if __name__ == '__main__':
    unittest.main()
