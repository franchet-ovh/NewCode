#!/usr/bin/env python3
"""Run a CI phase with a deadline, process cleanup, and macOS hang diagnostics."""
import argparse
from dataclasses import dataclass
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


@dataclass(frozen=True)
class ProcessInfo:
    pid: int
    parent: int
    group: int
    state: str
    command: str


def descendants(pid):
    result = subprocess.run(
        ['ps', '-ax', '-o', 'pid=,ppid=,pgid=,stat=,command='],
        capture_output=True, text=True, errors='replace', timeout=5, check=True)
    processes = []
    for line in result.stdout.splitlines():
        fields = line.strip().split(None, 4)
        if len(fields) == 5:
            processes.append(ProcessInfo(int(fields[0]), int(fields[1]), int(fields[2]),
                                         fields[3], fields[4]))
    owned = {pid}
    while True:
        children = {child.pid for child in processes if child.parent in owned}
        if children.issubset(owned):
            return [child for child in processes if child.pid in owned]
        owned.update(children)


def diagnose(processes, directory):
    directory.mkdir(parents=True, exist_ok=True)
    listing = 'PID PPID PGID STAT COMMAND\n' + '\n'.join(
        f'{p.pid} {p.parent} {p.group} {p.state} {p.command}' for p in processes) + '\n'
    print(listing, flush=True)
    (directory / 'processes.txt').write_text(listing)
    if sys.platform == 'darwin':
        # Sample test executables before Cargo; cap diagnostics at three samples.
        ordered = sorted((p for p in processes if not p.state.startswith('Z')),
                         key=lambda item: '/deps/' not in item.command)
        for info in ordered[:3]:
            subprocess.run(
                ['sample', str(info.pid), '2', '-file', str(directory / f'sample-{info.pid}.txt')],
                timeout=10, check=False, stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)


def signal_processes(process, processes, signum):
    try:
        os.killpg(process.pid, signum)
    except ProcessLookupError:
        pass
    except OSError as error:
        # Darwin can reject signals to an exiting/zombie-only group with EPERM.
        # Try individual owned descendants even when group signalling fails.
        print(f'::warning::Could not signal process group {process.pid}: {error}', flush=True)
    # PTY shells and detached launch fixtures can create their own sessions.
    for info in reversed(processes):
        try:
            os.kill(info.pid, signum)
        except ProcessLookupError:
            pass
        except OSError as error:
            print(f'::warning::Could not signal PID {info.pid} '
                  f'(group {info.group}, sampled state {info.state}): {error}', flush=True)


def run(command, timeout, name, diagnostics, grace=5):
    started = time.monotonic()
    process = subprocess.Popen(command, start_new_session=True)
    previous = {}
    result = 1

    def interrupted(signum, _frame):
        raise InterruptedError(signum)

    try:
        for signum in (signal.SIGTERM, signal.SIGINT):
            previous[signum] = signal.signal(signum, interrupted)
        try:
            result = process.wait(timeout=timeout)
            if result < 0:
                result = 128 - result
        except (subprocess.TimeoutExpired, InterruptedError) as error:
            # Cleanup must complete even if GitHub sends another cancellation signal.
            for signum in previous:
                signal.signal(signum, signal.SIG_IGN)
            timed_out = isinstance(error, subprocess.TimeoutExpired)
            result = 124 if timed_out else 128 + error.args[0]
            print(f'::error::{name}: {"timed out" if timed_out else "cancelled"} '
                  f'after {time.monotonic() - started:.1f}s', flush=True)
            processes = []
            try:
                processes = descendants(process.pid)
                if timed_out:
                    diagnose(processes, Path(diagnostics))
            except (OSError, ValueError, subprocess.SubprocessError) as diagnostic_error:
                print(f'Could not collect diagnostics: {diagnostic_error}', flush=True)
            finally:
                signal_processes(process, processes, signal.SIGTERM)
                try:
                    process.wait(timeout=grace)
                except subprocess.TimeoutExpired:
                    pass
                # The leader can exit before a child that ignores SIGTERM.
                signal_processes(process, processes, signal.SIGKILL)
                try:
                    process.wait(timeout=grace)
                except subprocess.TimeoutExpired:
                    print(f'::warning::PID {process.pid} could not be reaped within the '
                          'cleanup deadline; see process diagnostics', flush=True)
    finally:
        for signum, handler in previous.items():
            signal.signal(signum, handler)
        elapsed = time.monotonic() - started
        print(f'{name}: {elapsed:.1f}s (exit {result})', flush=True)
        if os.environ.get('GITHUB_STEP_SUMMARY'):
            with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as summary:
                summary.write(f'- {name}: {elapsed:.1f}s (exit {result})\n')
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--timeout', type=float, required=True, help='Deadline in seconds')
    parser.add_argument('--name', required=True)
    parser.add_argument('--diagnostics', default='target/ci-diagnostics')
    parser.add_argument('command', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ['--'] else args.command
    if args.timeout <= 0 or not command:
        parser.error('A positive timeout and a command are required')
    return run(command, args.timeout, args.name, args.diagnostics)


if __name__ == '__main__':
    sys.exit(main())
