"""Deterministic crash selection and trace collection for an isolated controller."""
from dataclasses import dataclass
from pathlib import Path
import json
import os
import signal
import socket
import sqlite3
import subprocess as sp
import time

SIDES = ('before','after')
KINDS = ('journal','action')
ROUTES = ('cut','auto_return','online','offline','emergency','late_grant','resume_online','timeout')


@dataclass(frozen=True)
class Target:
    ordinal: int
    boundary: str
    side: str


def shard(points, index, count):
    if not 0 <= index < count:
        raise ValueError('bad shard')
    for ordinal,kind in enumerate(points):
        if kind not in KINDS:
            raise ValueError('unknown boundary')
        for offset,side in enumerate(SIDES):
            if (2*ordinal + offset) % count == index:
                yield Target(ordinal,kind,side)


class Trace:
    def __init__(self, baseline=None, target=None):
        self.points, self.stack = [], []
        self.baseline = baseline
        self.target = target
        self.injected = False

    def event(self, data):
        kind,side=data.strip().split('.')
        if kind not in KINDS or side not in SIDES:
            raise ValueError('unknown event')
        if side=='before':
            ordinal=len(self.points)
            if self.baseline is not None and not self.injected and (
                    ordinal>=len(self.baseline) or self.baseline[ordinal]!=kind):
                raise ValueError('trajectory differs before injection')
            self.points.append(kind)
            self.stack.append((ordinal,kind))
        else:
            ordinal,started=self.stack.pop()
            if kind!=started:
                raise ValueError('unbalanced observation')
        point=Target(ordinal,kind,side)
        interrupt=not self.injected and self.target==point
        if interrupt:
            self.injected=True
            self.stack.clear()
        return point,interrupt


def state(root):
    path = root/'control/handoff.db'
    if not path.exists():
        return None
    db=sqlite3.connect(path.as_uri()+'?mode=ro',uri=True,timeout=1)
    try:
        row=db.execute('SELECT body FROM changes ORDER BY n DESC LIMIT 1').fetchone()
        return json.loads(row[0]) if row else None
    finally:
        db.close()


def command(root:Path, args, trace, observe, timeout):
    """Use the actual controller. A failed observation cannot pass as a crash."""
    if (not root.name.startswith('nex-drill-') or (root/'.isolated').read_bytes()!=b'synthetic'
            or root.resolve()!=root or root.stat().st_mode & 0o077 or timeout <= 0):
        raise ValueError('private drill required')
    address=root/'run/boundaries.sock'
    deadline=time.monotonic()+timeout
    interrupted=False
    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind(str(address))
        listener.settimeout(.04)
        listener.listen()
        try:
            with (root/'controller.log').open('ab') as log:
                child=sp.Popen([root/'ops/core-switch',*args],start_new_session=True,
                               stdout=log,stderr=log,cwd=root,stdin=sp.DEVNULL,
                               umask=0o077,env={'PATH':'/usr/bin:/bin:/usr/sbin:/sbin'})
                try:
                    while child.poll() is None:
                        if time.monotonic()>=deadline:
                            raise TimeoutError('controller timed out')
                        try:
                            conn,_=listener.accept()
                        except TimeoutError:
                            continue
                        with conn:
                            conn.settimeout(2)
                            raw=conn.makefile('rb').readline(64)
                            if not raw.endswith(b'\n'):
                                raise ValueError('truncated observation')
                            point,crash=trace.event(raw.decode('ascii'))
                            if observe(point,state(root)):
                                crash=True
                                trace.stack.clear()
                            conn.sendall(b'X' if crash else b'C')
                            interrupted |= crash
                    if interrupted!=(child.returncode==86):
                        raise RuntimeError('unexpected controller exit')
                    return child.returncode
                finally:
                    if child.poll() is None:
                        os.killpg(child.pid,signal.SIGKILL)
                        child.wait()
        finally:
            address.unlink()


def retry(root, args, trace, observe, timeout):
    result=command(root,args,trace,observe,timeout)
    if result==86:
        result=command(root,args,trace,observe,timeout)
        if result not in (0,30):
            raise RuntimeError('same command refused after crash')
    return result


def assemble(baseline, outcomes):
    """No outcome can be inferred from the number of scheduled processes."""
    if not baseline or set(baseline)!=set(KINDS):
        raise ValueError('incomplete baseline')
    missing=set(shard(baseline,0,1))
    trials=[]
    fields={'ordinal','boundary','side','injected','resumed','peak_writers','stuck_states',
            'automatic_after_grant','surviving_children','restored_logins','restored_accounts'}
    for item in outcomes:
        if set(item)!=fields or type(item['ordinal']) is not int:
            raise ValueError('unexpected trial fields')
        point=Target(item['ordinal'],item['boundary'],item['side'])
        if point not in missing or item['injected'] is not True or item['resumed'] is not True:
            raise ValueError('unobserved or duplicate crash')
        missing.remove(point)
        if type(item['peak_writers']) is not int or item['peak_writers'] not in (0,1):
            raise ValueError('overlapping writers')
        for key in ('stuck_states','automatic_after_grant','surviving_children',
                    'restored_logins','restored_accounts'):
            if type(item[key]) is not int or item[key]!=0:
                raise ValueError(key)
        trials.append(item)
    if missing:
        raise ValueError('incomplete trial set')
    return sorted(trials,key=lambda r:(r['ordinal'],SIDES.index(r['side'])))
