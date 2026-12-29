"""Publish only complete, measured rehearsal inputs to the drill site.
This never creates production envelopes. The Rust publisher revalidates
every ledger, signed-off return receipt and the current live resources.
"""
import hashlib
import json
import os
from pathlib import Path
import time
from uuid import UUID,uuid4

from matrix import ROUTES, assemble
from routes import assert_installation

IDENTITY=('host_sha256','release','template_sha256','pg_system_id')


def fresh(stamp,now):
    if type(stamp) is not int or not -5000<=now-stamp<=72*3600*1000:
        raise ValueError('expired or future measurement')


def ledger(meta,run,now):
    uid=UUID(run['run_id'])
    if not uid.int or str(uid)!=run['run_id'] or run['route'] not in ROUTES:
        raise ValueError('invalid rehearsal identity')
    fresh(run['measured_ms'],now)
    if any(meta[k]!=run[k] for k in IDENTITY):
        raise ValueError('measurements do not share an installation')
    rows=assemble(run['points'],run['trials'])
    body={k:run[k] for k in (*IDENTITY,'run_id','measured_ms','route','points')}
    body.update(version=1,trials=rows)
    raw=json.dumps(body,separators=(',',':'),sort_keys=True).encode()
    summary={k:run[k] for k in ('route','run_id','measured_ms')}
    summary.update(boundaries=len(run['points']),ledger_sha256=hashlib.sha256(raw).hexdigest(),
                   before=sum(row['side']=='before' for row in rows),
                   after=sum(row['side']=='after' for row in rows),
                   failed=sum(not row['resumed'] for row in rows),
                   violations=sum(row['peak_writers']>1 for row in rows))
    return summary,raw


def atomic(path,data):
    temporary=path.with_name(str(uuid4()))
    with os.fdopen(os.open(temporary,os.O_CREAT|os.O_EXCL|os.O_WRONLY,0o600),'wb') as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.replace(temporary,path)
    fd=os.open(path.parent,os.O_RDONLY|os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def publish(root,meta,runs):
    site=assert_installation(root)
    folder=root/'control/drills'
    if (folder.resolve()!=folder or not folder.is_dir() or folder.stat().st_uid!=0
            or folder.stat().st_mode & 0o077 or os.geteuid()!=0):
        raise ValueError('private installation required')
    required={'version',*IDENTITY,'wid','edge','flows','isolation','isolation_ms',
              'drills','facts','bootstrap_count'}
    if (set(meta)!=required or meta['version']!=1 or meta['bootstrap_count'] not in (0,1)
            or any(meta[k]!=site[k] for k in ('wid','edge','release'))):
        raise ValueError('invalid measurement header')
    now=time.time_ns()//1_000_000
    fresh(meta['isolation_ms'],now)
    if len(meta['flows'])!=5:
        raise ValueError('missing flow samples')
    for flow in meta['flows']:
        fresh(flow['observed_ms'],now)
        if flow['failed'] or not flow['passed']:
            raise ValueError('flow failed')
    if len(meta['drills'])!=2 or {d['offline'] for d in meta['drills']}!={True,False}:
        raise ValueError('both normal returns are required')
    for d in meta['drills']:
        fresh(d['completed_ms'],now)
        report=folder/(str(UUID(d['id']))+'.json')
        if (report.is_symlink() or report.stat().st_nlink!=1 or report.stat().st_uid!=0
                or report.stat().st_mode & 0o077 or d['result']!=0 or d['replays']
                or hashlib.sha256(report.read_bytes()).hexdigest()!=d['report_hash']):
            raise ValueError('missing or inconsistent return report')
    items=[ledger(meta,run,now) for run in runs]
    if (len(items)!=len(ROUTES) or {m['route'] for m,_ in items}!=set(ROUTES)
            or len({m['run_id'] for m,_ in items})!=len(items)):
        raise ValueError('incomplete drill matrix')
    for row,raw in items:
        atomic(folder/(row['run_id']+'.matrix.json'),raw)
    atomic(folder/'measurements.json',json.dumps(dict(meta,scenarios=[r for r,_ in items]),
           separators=(',',':'),sort_keys=True).encode())
