"""Real process check for the test-only supervisor. Produces no admission evidence."""
from pathlib import Path
import argparse
import json
import os
import sqlite3
import subprocess as sp
import time
import urllib.request

from supervisor import EDGE, NODE, PG, WORK, Job, Supervisor


def wait_for(check, description, seconds=25):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(.05)
    raise TimeoutError(description)


def main(root: Path, components: bool):
    node = root / 'node24/bin/node'
    rust = root / 'server/core-rust/target/debug'
    pg = root / 'pg/usr/lib/postgresql/17/bin'
    lib = root / 'pg/usr/lib/x86_64-linux-gnu'
    source = root / 'source'
    run = root / 'run'
    work = run / 'workspace.sock'
    private = run / 'edge.sock'
    host = '127.0.0.1:18799'
    jobs = {
        NODE: Job([node, root/'legacy/core/service.js', 'start', '--data-dir='+str(source),
                   '--host=127.0.0.1', '--port=18799', '--headless', '--account-workspaces'], {}),
        PG: Job([pg/'postgres', '-D', root/'pg17', '-k', run, '-h', '', '-p', '56432', '-c', 'jit=off'],
                {'LD_LIBRARY_PATH': str(lib)}),
        EDGE: Job([rust/'core-edge'], {'CORE_EDGE_ADDR': host, 'CORE_EDGE_INTERNAL_SOCKET':str(private)}),
        WORK: Job([rust/'core-service'], {'CORE_SERVICE_SOCKET':str(work)}),
    }

    if components:
        jobs.pop(EDGE)
        jobs.pop(WORK)

    def ctl(*args, rc=0):
        answer = sp.run([root/'bin/launchctl', *args], text=True, capture_output=True, timeout=12)
        if answer.returncode != rc:
            raise RuntimeError((args[0], answer.returncode, answer.stderr))
        return answer.stdout

    def start(name):
        domain,label = name.rsplit('/',1)
        ctl('enable', name)
        ctl('bootstrap',domain,root/'launchd'/(label+'.plist'))
        ctl('kickstart',name)
        assert f'pid = {jobs[name].child.pid}\n' in ctl('print',name)

    def stop(name):
        ctl('disable',name)
        ctl('bootout',name,rc=36)
        assert jobs[name].live(), 'delayed process exited too early'
        ctl('print',name,rc=113)
        wait_for(lambda: not jobs[name].live(),name)

    def serving(key):
        pid = str(jobs[key].child.pid)
        lines = sp.run(['lsof','-w','-nP','-a','-iTCP:18799','-sTCP:LISTEN','-Fpn'],
                       text=True, capture_output=True, timeout=3).stdout.splitlines()
        return [line for line in lines if line.startswith('p')] == ['p'+pid] and 'n'+host in lines

    def old():
        start(NODE)
        wait_for(lambda: serving(NODE), 'Node listener')
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open('http://'+host+'/health',timeout=3) as reply:
            assert reply.status == 200
        stop(NODE)
        for file in ('core.db','runtime.db'):
            with sqlite3.connect((source/file).as_uri()+'?mode=ro',uri=True) as db:
                assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
            db.close()

    with Supervisor(root, jobs).running() as supervisor:
        supervisor.delay=.3
        start(PG)
        wait_for(lambda:sp.run([pg/'pg_isready','-q','-h',run,'-p','56432','-d','postgres'],
                               timeout=5, env=jobs[PG].env).returncode==0, 'PG ready')
        out=sp.check_output([pg/'psql','-h',run,'-p','56432','-d','postgres','-XAtc',
                          'select inet_server_addr() is null and system_identifier<>0 from pg_control_system()'],
                           text=True, timeout=5, env=jobs[PG].env)
        assert out.strip()=='t'
        old()
        if not components:
            start(EDGE)
            wait_for(lambda:serving(EDGE) and private.is_socket(), 'Rust edge')
            start(WORK)
            wait_for(work.is_socket,'Rust workspace')
            stop(WORK)
            stop(EDGE)
        old()
        stop(PG)
        assert not any(job.live() for job in jobs.values())
        assert not (root/'pg17/postmaster.pid').exists()
        print(json.dumps({'kind':'component-smoke','bootout_36':sum(e[0]=='bootout' for e in supervisor.events),
                          'pg_peer_socket':True,'rust_listeners':None if components else 3,
                          'survivors':sum(j.live() for j in jobs.values())}))


if __name__=='__main__':
    if not __debug__:
        raise RuntimeError('do not disable assertions')
    parser=argparse.ArgumentParser()
    parser.add_argument('--node-and-pg-only', action='store_true')
    main(Path.cwd().resolve(strict=True),parser.parse_args().node_and_pg_only)
