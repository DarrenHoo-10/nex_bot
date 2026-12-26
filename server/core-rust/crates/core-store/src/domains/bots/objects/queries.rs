// Literal kinds let PostgreSQL prove the partial index predicates even
// for a generic prepared plan. SETTLED also binds the worker's kind so
// recovery can only consume its own events. Failed keys await recheck.
pub(super) const SETTLED: &str = "WITH settled AS (
      SELECT c.token FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
      WHERE c.wid=app.current_wid() AND x.kind=$1 AND x.kind='bots.object.delete'
        AND x.state IN ('sent','cancelled') LIMIT 64 FOR UPDATE OF c SKIP LOCKED
    ), removed AS (
      DELETE FROM app.bot_object_cleanup c USING settled s WHERE c.wid=app.current_wid() AND c.token=s.token
      RETURNING c.wid,c.token,c.object_key
    ), released AS (
      DELETE FROM app.bot_object_reservations v USING removed r WHERE (v.wid,v.token)=(r.wid,r.token)
    ), forgotten AS (
      DELETE FROM app.bot_lifecycle_objects o USING removed r
      WHERE (o.wid,o.object_key)=(r.wid,r.object_key)
    ) SELECT count(*) FROM removed";

// A due send always sorts before a forced wake with a future due_at.
// Only lock a wake when no due send was available after SKIP LOCKED.
// Both ranges use the same indexable timestamp throughout the statement.
pub(super) const CLAIM: &str = "WITH scheduled AS (
        SELECT x.wid,x.effect_key
        FROM app.outbox x JOIN app.bot_object_cleanup c USING(wid,effect_key)
        WHERE x.wid=app.current_wid() AND x.kind=$1 AND x.state='ready'
          AND x.due_at<=statement_timestamp() AND c.check_at<=statement_timestamp()
          AND NOT EXISTS (SELECT FROM app.bot_object_reservations r
              WHERE (r.wid,r.object_key)=(c.wid,c.object_key) AND r.token<>c.token)
        ORDER BY x.due_at,x.effect_key LIMIT 1 FOR UPDATE OF x SKIP LOCKED
    ), woken AS (
        SELECT x.wid,x.effect_key
        FROM app.outbox x JOIN app.bot_object_cleanup c USING(wid,effect_key)
        WHERE x.wid=app.current_wid() AND x.kind=$1 AND x.state='ready'
          AND c.check_at='-infinity' AND x.due_at>statement_timestamp()
          AND NOT EXISTS (SELECT FROM scheduled)
          AND NOT EXISTS (SELECT FROM app.bot_object_reservations r
              WHERE (r.wid,r.object_key)=(c.wid,c.object_key) AND r.token<>c.token)
        ORDER BY x.due_at,x.effect_key LIMIT 1 FOR UPDATE OF x SKIP LOCKED
    ), due AS (
        SELECT wid,effect_key FROM scheduled UNION ALL SELECT wid,effect_key FROM woken
    )
    UPDATE app.outbox x SET state='claimed',attempt_id=gen_random_uuid(),claim_epoch=$2,
        claim_until=clock_timestamp()+interval '15 seconds'
    FROM due WHERE (x.wid,x.effect_key)=(due.wid,due.effect_key)
    RETURNING x.effect_key,x.attempt_id,x.payload_ref";

pub(super) const PROBE: &str =
    "SELECT c.object_key,c.token,c.effect_key,x.attempt_id,c.retry_after<=clock_timestamp()
    FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
    WHERE c.wid=app.current_wid() AND x.kind='bots.object.delete' AND x.state='unknown'
      AND c.check_at<=statement_timestamp()
    ORDER BY c.check_at,c.token LIMIT 1 FOR UPDATE OF c SKIP LOCKED";

pub(super) const UNKNOWN: &str =
    "SELECT jsonb_build_object('attemptId',x.attempt_id,'requestId',c.operation_id)
    FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
    WHERE c.wid=app.current_wid() AND x.kind='bots.object.delete' AND x.state='unknown'
    ORDER BY c.token LIMIT 64";

pub(super) const CLOSE: &str = "SELECT c.token,c.object_key,x.effect_key
    FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
    WHERE c.wid=app.current_wid() AND x.attempt_id=$1 AND x.kind='bots.object.delete' AND x.state='unknown'
    FOR UPDATE OF c,x";

// Share the eligibility and locking rules. The scope must be visible to
// the planner without an OR over nullable owners and unrelated waiters.
macro_rules! recheck {
    ($scope:literal) => {
        concat!(
            "SELECT c.token,x.state FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
    WHERE c.wid=app.current_wid() AND ",
            $scope,
            "
      AND x.kind='bots.object.delete' AND (x.state='failed' OR (x.state IN ('unknown','ready')
          AND (c.check_at IS NULL OR c.check_at>statement_timestamp()
            OR x.due_at>statement_timestamp() AND c.check_at<>'-infinity')))
    ORDER BY c.token LIMIT 32 FOR UPDATE OF c,x SKIP LOCKED"
        )
    };
}

pub(super) const RECHECK_AVATARS: &str = recheck!("c.operation_id IS NULL");
pub(super) const RECHECK_OPERATION: &str = recheck!("c.object_key IN (
        SELECT object_key FROM app.bot_object_cleanup WHERE wid=app.current_wid() AND operation_id=$1
        UNION
        SELECT object_key FROM app.bot_lifecycle_objects WHERE wid=app.current_wid() AND operation_id=$1)");
