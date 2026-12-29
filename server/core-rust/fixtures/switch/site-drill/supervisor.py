"""WSL drill job supervisor. No launchd, fake ps, kill or lsof involved."""
import os
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
import signal
import socket
import subprocess as sp
import threading
import time

PREFIX = 'cn.nexorai.drill.'
GUI = f'gui/{os.getuid()}' if hasattr(os,'getuid') else 'unsupported'
NODE = GUI + '/' + PREFIX + 'node'
EDGE, WORK, LEGACY, EXPORT, PG = ('system/' + PREFIX + s for s in ('edge', 'workspace', 'legacy', 'export', 'pg17'))


@dataclass
class Job:
    argv: list
    env: dict
    loaded: bool = False
    disabled: bool = True
    child: sp.Popen | None = None
    retiring: float | None = None

    def live(self):
        return self.child is not None and self.child.poll() is None

    def tick(self):
        if self.retiring is not None and time.monotonic() >= self.retiring:
            if self.live():
                self.child.terminate()
            self.retiring = None


class Supervisor:
    def __init__(self, root: Path, jobs):
        root = root.resolve(strict=True)
        if (GUI == 'unsupported' or os.getuid() == 0 or not root.name.startswith('nex-drill-')
                or (root / '.isolated').read_bytes() != b'synthetic'
                or root.stat().st_uid != os.getuid() or root.stat().st_mode & 0o077):
            raise ValueError('private, non-root drill required')
        for key, job in jobs.items():
            if key not in {NODE, EDGE, WORK, LEGACY, EXPORT, PG}:
                raise ValueError('unknown job')
            if not Path(job.argv[0]).resolve(strict=True).is_relative_to(root):
                raise ValueError('executable outside fixture')
        self.jobs, self.root = jobs, root
        self.events = []
        self.desktop = True
        self.delay = 0
        self.next_export = None
        self.fail_public = self.failed_public = False
        self.offline = set()
        self.done = threading.Event()

    def unavailable(self, name):
        self.offline.add(name)
        job = self.jobs[name]
        if job.live():
            job.child.terminate()
            job.child.wait(timeout=15)
        job.loaded = False

    def start(self, job):
        if job.disabled or job.retiring is not None:
            return 36, 'job disabled or retiring'
        if not job.live():
            environment = {'PATH': '/usr/bin:/bin', 'HOME': str(self.root / 'home'), **job.env}
            with (self.root / 'children.log').open('ab') as log:
                job.child = sp.Popen(job.argv, cwd=self.root, stdin=sp.DEVNULL,
                                     env=environment, start_new_session=True,
                                     stdout=log, stderr=log, umask=0o077)
        return 0, ''

    def dispatch(self, args):
        if len(args) < 2:
            return 64, ''
        verb, name = args[:2]
        if not self.desktop and name.startswith(GUI):
            return 113, f'Could not find domain for user gui: {os.getuid()}\n'
        if verb == 'print-disabled':
            rows = [f'    "{k.split("/")[-1]}" => {"disabled" if j.disabled else "enabled"}'
                    for k,j in self.jobs.items() if k.startswith(name + '/')]
            return 0, 'disabled services = {\n' + '\n'.join(rows) + '\n}\n'
        if verb == 'print' and name in {GUI, 'system'}:
            return 0, name + ' = { services = {} }\n'
        if verb == 'bootstrap' and len(args) == 3:
            name += '/' + Path(args[2]).stem
        if verb == 'kickstart':
            name = args[-1]
        job = self.jobs.get(name)
        if not job:
            return 64, 'unregistered job'
        self.events.append((verb, name, job.live()))
        if verb == 'print':
            if not job.loaded:
                return 113, f'Bad request.\nCould not find service "{name.split("/")[-1]}" in domain for {name.rsplit("/",1)[0]}\n'
            running = job.live()
            pid = f'    pid = {job.child.pid}\n' if running else ''
            status = 'running' if running else 'not running'
            return 0, (name + ' = {\n    program = ' + str(job.argv[0]) + '\n' + pid
                       + '    state = ' + status + '\n    exit timeout = 5\n}\n')
        if verb in ('enable','bootstrap','kickstart') and name in self.offline:
            return 5, 'unavailable'
        if verb in ('bootstrap','kickstart') and name==EDGE and self.fail_public:
            self.failed_public = True
            job.loaded = False
            return 5, 'failed to start'
        if verb in {'enable','disable'}:
            job.disabled = verb == 'disable'
            return 0, ''
        if verb == 'bootout':
            job.loaded = False
            if name == EXPORT:
                self.next_export = None
            if job.live() and job.retiring is None:
                job.retiring = time.monotonic() + self.delay
                job.tick()
            return (36, 'Operation now in progress\n') if self.delay else (0, '')
        if verb == 'bootstrap' and not job.disabled:
            job.loaded = True
            if name == EXPORT:
                self.next_export = time.monotonic() + 300
                return 0, ''
            return self.start(job)
        if verb == 'kickstart' and job.loaded:
            return self.start(job)
        return 64, ''

    def serve(self, listener):
        while not self.done.is_set():
            if self.next_export is not None and time.monotonic() >= self.next_export:
                self.next_export = time.monotonic() + 300
                self.start(self.jobs[EXPORT])
            for j in self.jobs.values():
                j.tick()
            try:
                conn,_ = listener.accept()
            except TimeoutError:
                continue
            with conn:
                conn.settimeout(2)
                try:
                    data = conn.makefile('rb').read(8193)
                    if len(data) > 8192 or not data.endswith(b'\0'):
                        conn.sendall(bytes([64]))
                        continue
                    code,msg = self.dispatch(data[:-1].decode().split('\0'))
                    conn.sendall(bytes([code]) + msg.encode())
                except (OSError, UnicodeError):
                    continue

    @contextmanager
    def running(self):
        path = self.root / 'run/launchd.sock'
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(path))
            listener.listen()
            listener.settimeout(.03)
            thread = threading.Thread(target=self.serve, args=(listener,))
            thread.start()
            try:
                yield self
            finally:
                self.done.set()
                thread.join()
                path.unlink()
                for job in self.jobs.values():
                    if job.live():
                        os.killpg(job.child.pid, signal.SIGTERM)
                        try:
                            job.child.wait(timeout=5)
                        except sp.TimeoutExpired:
                            os.killpg(job.child.pid, signal.SIGKILL)
                            job.child.wait()
