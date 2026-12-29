"""Local regression checks. These outcomes are never written as site evidence."""
from dataclasses import asdict
from pathlib import Path
import sqlite3
import tempfile
import unittest
import json
from uuid import uuid4
from evidence import ledger

from matrix import Trace, assemble, shard
from routes import revoked,reactivated


class MatrixTests(unittest.TestCase):
    def test_shards_cover_both_sides_even_with_nested_calls(self):
        trace=Trace()
        events=['journal.before','journal.after','action.before','journal.before',
                'journal.after','action.after']
        for e in events:
            trace.event(e)
        self.assertFalse(trace.stack)
        targets=[p for part in range(4) for p in shard(trace.points,part,4)]
        self.assertEqual(len(targets),len(events))
        self.assertEqual(len(set(targets)),len(targets))
        for target in targets:
            attempt=Trace(trace.points,target)
            for event in events:
                point,interrupted=attempt.event(event)
                if interrupted:
                    self.assertEqual(point,target)
                    self.assertTrue(attempt.injected)
                    break
            else:
                self.fail('missed boundary')
            self.assertFalse(attempt.event('journal.before')[1])

    def test_refuse_reordered_truncated_or_unbalanced_observation(self):
        with self.assertRaises(ValueError):
            Trace(['journal']).event('action.before')
        trace=Trace()
        trace.event('action.before')
        with self.assertRaises(ValueError):
            trace.event('journal.after')
        with self.assertRaises(ValueError):
            trace.event('action')

    def test_incomplete_or_failed_shards_cannot_be_assembled(self):
        points=['action','journal']
        rows=[dict(**asdict(p), injected=True,resumed=True,peak_writers=1,stuck_states=0,
                   automatic_after_grant=0,surviving_children=0,restored_logins=0,
                   restored_accounts=0) for p in shard(points,0,1)]
        self.assertEqual(assemble(points,rows[::-1]),rows)
        meta=dict(host_sha256='a'*64,release='b'*64,template_sha256='c'*64,pg_system_id='42')
        sample=dict(**meta,run_id=str(uuid4()),route="online",measured_ms=10000,points=points,trials=rows)
        summary,raw=ledger(meta,sample,10000)
        self.assertEqual(summary['before'],2)
        self.assertEqual(summary['after'],2)
        self.assertEqual(json.loads(raw)['trials'],rows)
        with self.assertRaises(ValueError):
            ledger(meta,dict(sample,pg_system_id="41"),10000)
        with self.assertRaises(ValueError):
            ledger(meta,sample,10000+72*3600000+1)
        with self.assertRaises(ValueError):
            assemble(points,[dict(rows[0],name='hidden'),*rows[1:]])
        for invalid in (rows[:-1],rows+rows[:1]):
            with self.assertRaises(ValueError):
                assemble(points,invalid)
        for key in ('stuck_states','automatic_after_grant','surviving_children',
                    'restored_logins','restored_accounts','peak_writers','resumed','injected'):
            with self.assertRaises(ValueError):
                assemble(points,[dict(rows[0],**{key:2}),*rows[1:]])

    def test_real_sqlite_canaries_detect_both_kinds_of_resurrection(self):
        with tempfile.TemporaryDirectory(prefix='nex-drill-') as path:
            root=Path(path)
            (root/'source').mkdir()
            db=sqlite3.connect(root/'source/core.db')
            db.executescript("""
                CREATE TABLE users(id TEXT PRIMARY KEY, status TEXT);
                CREATE TABLE user_sessions(id TEXT PRIMARY KEY, revoked_at INTEGER);
                INSERT INTO users VALUES ('a','deleted'),('b','active');
                INSERT INTO user_sessions VALUES ('s',1),('t',NULL);
            """)
            previous=revoked(root)
            self.assertEqual(reactivated(root,previous),(0,0))
            db.execute("UPDATE users SET status='active'")
            db.execute("UPDATE user_sessions SET revoked_at=NULL")
            db.commit()
            self.assertEqual(reactivated(root,previous),(1,1))
            db.close()


if __name__=='__main__':
    unittest.main()
