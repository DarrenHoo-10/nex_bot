"""Controller drill. A failed or incomplete run never yields a passing trial."""
from dataclasses import asdict
import hashlib
import json
from pathlib import Path
import sqlite3
import ctypes
import subprocess as sp
import time
from uuid import UUID, uuid4

from matrix import Trace, assemble, command, shard, state
from supervisor import NODE, EDGE, WORK, PG

PATHS=('cut','auto_return','online','offline','emergency','late_grant','resume_online')


def assert_installation(root:Path):
    if not root.is_absolute() or root.resolve()!=root or not root.name.startswith('nex-drill-'):
        raise ValueError('disposable root required')
    if (root/'.isolated').read_bytes()!=b'synthetic':
        raise ValueError('fresh synthetic source required')
    site=json.loads((root/'control/site.json').read_text())
    ops=(root/'control/operations.json').read_bytes()
    source=json.loads((root/'source/.nexbot-drill').read_text())
    if (site.get('mode')!='drill' or source!={k:site[k] for k in ('wid','edge')}
        or hashlib.sha256(ops).hexdigest()!=site['operations_sha256']
        or site['postgres']['source']['socket']!=str(root/'run/pg')
        or site['postgres']['source']['port']!=56432
        or json.loads(ops)['data']!=str(root/'source')
        or json.loads(ops)['http_port']!=18799):
        raise ValueError('not an isolated drill')
    for name in ('core-switch','core-site'):
        file=root/'ops'/name
        if file.resolve()!=file or ('base='+str(root)) not in file.read_text().splitlines():
            raise ValueError('unrendered controller')
    return site


def revoked(root):
    db=sqlite3.connect((root/'source/core.db').as_uri()+'?mode=ro',uri=True)
    try:
        return ({row[0] for row in db.execute('SELECT id FROM user_sessions WHERE revoked_at IS NOT NULL')},
                {row[0] for row in db.execute("SELECT id FROM users WHERE status='deleted'")})
    finally:
        db.close()


def reactivated(root, previous):
    db=sqlite3.connect((root/'source/core.db').as_uri()+'?mode=ro',uri=True)
    try:
        queries=['SELECT id FROM user_sessions WHERE revoked_at IS NULL',
                 "SELECT id FROM users WHERE status='active'"]
        return tuple(len(keys.intersection(r[0] for r in db.execute(sql)))
                     for keys,sql in zip(previous,queries,strict=True))
    finally:
        db.close()


def exact_end(root,route):
    s=state(root)
    if not s or s['pending'] or s['next']!='complete':
        raise RuntimeError('did not reach a terminal state')
    if route in ('cut','late_grant'):
        if s['rollback_id'] or s['phase']!='RUST_ACTIVE' or not s['work_live_ms']:
            raise RuntimeError('missing primary grant')
    elif not s['rollback_id'] or s['phase']!='NODE_ACTIVE':
        raise RuntimeError('did not return to Node')
    elif route!='auto_return' and ((route=='emergency')!=s['emergency']
            or (route!='online')!=s['pg_offline']):
        raise RuntimeError('different return path taken')


def query_exists(s,supervisor,sql):
    root=supervisor.root
    result=sp.check_output([root/'pg/usr/lib/postgresql/17/bin/psql','-h',root/'run/pg',
                          '-p','56432','-XAt','-v','ON_ERROR_STOP=1',
                          '-d','nexbot_'+UUID(s['cut_id']).hex,'-c',sql],
                         text=True,timeout=4,env=supervisor.jobs[PG].env).strip()
    if result not in ('t','f'):
        raise ValueError('unobserved database')
    return result=='t'


def leases(s,supervisor):
    node=supervisor.jobs[NODE].live()
    if not s['database_oid'] or not supervisor.jobs[PG].live():
        return int(node)+int(any(supervisor.jobs[j].live() for j in (EDGE,WORK)))
    root=supervisor.root
    sql="""SELECT EXISTS(SELECT FROM control.authority a JOIN control.lease l ON
        a.wid=l.wid AND l.boot=a.owner_boot AND l.epoch=a.epoch
        WHERE l.lease_until>clock_timestamp() AND a.phase='RUST_ACTIVE')"""
    return int(node)+int(query_exists(s,supervisor,sql))


def live_sessions(root):
    db=sqlite3.connect((root/'source/core.db').as_uri()+'?mode=ro',uri=True)
    try:
        return {r[0] for r in db.execute("SELECT id FROM user_sessions WHERE revoked_at IS NULL AND expires_at>?",(time.time_ns()//1_000_000,))}
    finally:
        db.close()


def descendants(supervisor):
    # A subreaper also sees abandoned children that changed process group.
    allowed={j.child.pid for j in supervisor.jobs.values() if j.live()}
    children=set()
    for task in Path('/proc/self/task').iterdir():
        try:
            children.update(map(int,(task/'children').read_text().split()))
        except FileNotFoundError:
            pass
    return children-allowed


def exercise(root, supervisor, route, target=None, baseline=None):
    """One fresh installation per trial. Writer counts must come from real leases."""
    if route not in PATHS:
        raise ValueError('unknown route')
    assert_installation(root)
    if ctypes.CDLL(None).prctl(36,1,0,0,0)!=0 or descendants(supervisor):
        raise RuntimeError('cannot monitor controller children')
    trace=Trace(baseline,target)
    previous=revoked(root)
    if not all(previous):
        raise ValueError('no revoked login or deleted-account canary')
    peak=automatic=0
    manual=False
    lost=interrupted=delayed=False
    sessions=live_sessions(root)
    if route=='resume_online' and not sessions:
        raise ValueError('missing live login canary')
    granted=False

    def observe(point,s):
        nonlocal granted,peak,automatic,lost,interrupted
        if not s:
            raise RuntimeError('missing initialized handoff')
        if s['work_live_ms']:
            granted=True
        if s['next']=='activate_primary' and s['pending'] and point.side=='after':
            wid=UUID(s['wid'])
            granted |= query_exists(s,supervisor,
                f"SELECT EXISTS(SELECT FROM control.authority WHERE wid='{wid}' AND phase='RUST_ACTIVE')")
        if s['rollback_id'] and granted and not manual:
            automatic+=1
            raise RuntimeError('automatic return after grant')
        count=leases(s,supervisor)
        if type(count) is not int or count not in (0,1):
            raise RuntimeError('writer proof failed')
        peak=max(peak,count)

        if route=='late_grant' and granted and not lost:
            lost=True
            return True
        if (route=='resume_online' and s['emergency'] and s['next']=='prepare_candidate'
                and s['pending'] and not interrupted):
            interrupted=True
            return True
        return False

    def execute(*args):
        nonlocal delayed
        for _ in range(3):
            result=command(root,[args[0],'--scope','first-cut',*args[1:]],trace,observe,3600)
            if result!=86:
                return result
            if lost and not delayed:
                # Cross the real 10 minute deadline with PG already committed.
                time.sleep(601)
                delayed=True
            if interrupted and '--confirm-emergency' in args:
                return 86
        raise RuntimeError('could not resume after injection')

    supervisor.delay=.3
    supervisor.fail_public=route=='auto_return'
    rc=execute('cut')
    if rc!=0 and not (route=='auto_return' and rc==30):
        raise RuntimeError('cut refused')
    if route=='late_grant' and not delayed:
        raise RuntimeError('primary receipt was not lost')
    if route in ('online','offline','emergency','resume_online'):
        exact_end(root,'cut')
        manual=True
        if route!='online':
            supervisor.unavailable(PG)
        if route in ('emergency','resume_online'):
            # An unverified normal attempt must precede an emergency request.
            key=root/'control/independent-export.bin'
            if key.is_symlink() or key.resolve()!=key or key.stat().st_nlink!=1:
                raise ValueError('unexpected fixture export key')
            displaced=root/'run/unavailable-key'
            if displaced.exists() or displaced.is_symlink():
                raise ValueError('fixture key already displaced')
            key.rename(displaced)
            try:
                if execute('rollback')!=20 or not state(root)['attempt']:
                    raise RuntimeError('normal attempt not left pending')
                result=execute('rollback','--confirm-emergency')
            finally:
                if key.exists():
                    raise RuntimeError('controller recreated fixture key')
                displaced.rename(key)
            if route=='resume_online':
                if not interrupted or result!=86:
                    raise RuntimeError('emergency not interrupted')
                supervisor.offline.remove(PG)
                pg=supervisor.jobs[PG]
                pg.disabled=False
                pg.loaded=True
                if supervisor.start(pg)[0]:
                    raise RuntimeError('PG restart failed')
                for _ in range(100):
                    if sp.run([root/'pg/usr/lib/postgresql/17/bin/pg_isready','-q','-h',
                               root/'run/pg','-p','56432','-d','postgres'],env=pg.env).returncode==0:
                        break
                    time.sleep(.1)
                else:
                    raise RuntimeError('PG did not return')
                if execute('rollback')!=0 or not sessions.issubset(live_sessions(root)):
                    raise RuntimeError('normal return lost a valid login')
            elif result!=0:
                raise RuntimeError('emergency failed')
        elif execute('rollback')!=0:
            raise RuntimeError('normal return failed')
    exact_end(root,route)
    if trace.stack or target and not trace.injected:
        raise RuntimeError('boundary not observed')
    if route not in ('cut','late_grant') and (supervisor.jobs[EDGE].live() or supervisor.jobs[WORK].live()
                         or not supervisor.jobs[NODE].live()):
        raise RuntimeError('wrong process family after return')
    if route in ('cut','late_grant') and (not supervisor.jobs[EDGE].live() or not supervisor.jobs[WORK].live()
                         or supervisor.jobs[NODE].live()):
        raise RuntimeError('wrong process family after cut')
    if peak!=1 or route=='auto_return' and not supervisor.failed_public:
        raise RuntimeError('expected branch not observed')
    logins,accounts=reactivated(root,previous)
    if logins or accounts:
        raise RuntimeError('reactivated removed identities')
    survivors=len(descendants(supervisor))
    if survivors:
        raise RuntimeError('unmanaged controller children')
    if not target:
        return trace.points
    return dict(**asdict(target),injected=trace.injected,resumed=True,peak_writers=peak,
                stuck_states=int(state(root)["next"]!="complete"),automatic_after_grant=automatic,surviving_children=survivors,
                restored_logins=logins,restored_accounts=accounts)


def run_shard(factory,route,points,index,count):
    # One initialized installation per attempt. Each worker needs its own
    # network and PID namespace because installations use the same ports.
    trials=[]
    for target in shard(points,index,count):
        with factory() as supervisor:
            trials.append(exercise(supervisor.root, supervisor,route,target,points))
    return trials


def matrix(factory,route,pool,parts,identity):
    with factory() as supervisor:
        points=exercise(supervisor.root,supervisor,route)
    tasks=[pool.submit(run_shard,factory,route,points,index,parts) for index in range(parts)]
    trials=assemble(points,(t for task in tasks for t in task.result()))
    return {**identity,'route':route,'points':points,'trials':trials,
            'run_id':str(uuid4()),'measured_ms':time.time_ns()//1_000_000}
