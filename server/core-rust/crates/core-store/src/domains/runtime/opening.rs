//! D08 input boundaries. A mark belongs to one opening and is never
//! consumed by claiming work, reading pending inputs, or budget compaction.
use super::*;

impl PgWrite {
    pub(super) async fn opening_gap(&mut self, work: &Candidate) -> Result<Option<OpeningGap>> {
        let Some(task) = &work.task else {
            return Ok(None);
        };
        let opening:Option<(String,i64,i64,Option<i64>,Option<i64>)>=get!(self,
          "SELECT i.id,i.input_seq,i.created_at,
            (SELECT prev.created_at FROM app.conversation_inputs prev
             WHERE prev.wid=i.wid AND prev.conversation_id=i.conversation_id AND prev.input_seq<i.input_seq
             ORDER BY prev.input_seq DESC LIMIT 1),a.input_seq
           FROM app.conversation_inputs i
           JOIN app.tasks t ON (t.wid,t.id,t.conversation_id,t.bot_id)=(i.wid,i.task_id,i.conversation_id,i.bot_id)
           JOIN app.runtime_input_deliveries d ON (d.wid,d.input_id,d.conversation_id,d.bot_id)=(i.wid,i.id,i.conversation_id,i.bot_id)
           LEFT JOIN app.conversation_topic_marks a ON a.wid=i.wid AND a.conversation_id=i.conversation_id
           WHERE i.wid=app.current_wid() AND i.task_id=$1 AND i.bot_id=$2 AND i.conversation_id=$3
             AND t.status='queued' AND t.ended_at IS NULL
             AND i.input_kind='start' AND i.status='accepted'
             AND d.runtime_session_id=$4 AND d.channel='prompt' AND d.status='pending'
             AND d.runtime_entry_id IS NULL AND d.applied_at IS NULL
             AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=i.wid AND f.task_id=i.task_id)
             AND NOT EXISTS(SELECT FROM app.session_event e WHERE e.wid=i.wid AND e.event_id=i.id)
             AND NOT EXISTS(SELECT FROM app.conversation_inputs other
               LEFT JOIN app.runtime_input_deliveries sent ON sent.wid=other.wid AND sent.input_id=other.id
               WHERE other.wid=i.wid AND other.task_id=i.task_id
                 AND (other.input_seq<i.input_seq OR sent.runtime_entry_id IS NOT NULL OR sent.applied_at IS NOT NULL))",
           task,&work.bot,&work.conversation,&work.runtime);
        let Some((input_id, seq, time, previous, mark)) = opening else {
            return Ok(None);
        };
        if mark.is_some_and(|n| n < seq) {
            exec!(
                self,
                "DELETE FROM app.conversation_topic_marks WHERE wid=app.current_wid() AND conversation_id=$1 AND input_seq<$2",
                &work.conversation,
                seq
            );
        }
        Ok(previous.map(|prior| OpeningGap {
            input_id,
            gap_ms: time.saturating_sub(prior).max(0) as u64,
            topic: mark == Some(seq),
        }))
    }

    // Bind only after planning succeeds. A retry before delivery may rebind
    // the mark. A later click resets the binding even for the same sequence.
    pub(super) async fn bind_opening(&mut self, run: &Run, start: &StartRun) -> Result<()> {
        let Some(gap) = start.opening_gap.as_ref().filter(|g| g.topic) else {
            return Ok(());
        };
        exec!(
            self,
            "UPDATE app.conversation_topic_marks a SET opening_run=$1
          FROM app.conversation_inputs i WHERE a.wid=app.current_wid() AND i.wid=a.wid
          AND i.id=$2 AND i.task_id=$3 AND i.conversation_id=$4 AND i.input_kind='start'
          AND a.conversation_id=i.conversation_id AND a.input_seq=i.input_seq",
            &run.id,
            &gap.input_id,
            &run.task,
            &run.conversation
        );
        Ok(())
    }

    pub(super) async fn consume_opening(
        &mut self,
        run: &Run,
        last: &str,
        through: i64,
    ) -> Result<()> {
        if run.task.is_none() {
            return Ok(());
        }
        // Pi also signals a boundary for an idle gap. Only the exact
        // delivered opening after the archived prefix can satisfy a click.
        exec!(self,"DELETE FROM app.conversation_topic_marks a USING app.conversation_inputs i
          JOIN app.runtime_input_deliveries d ON d.wid=i.wid AND d.input_id=i.id
          JOIN app.session_event e ON e.wid=i.wid AND e.conversation_id=i.conversation_id AND e.event_id=i.id
          JOIN app.session_event tail ON tail.wid=e.wid AND tail.conversation_id=e.conversation_id AND tail.event_id=$4
          WHERE a.wid=app.current_wid() AND a.conversation_id=$1 AND a.opening_run=$2
            AND (a.wid,a.conversation_id,a.input_seq)=(i.wid,i.conversation_id,i.input_seq)
            AND i.task_id=$3 AND i.input_kind='start' AND i.status='accepted'
            AND d.runtime_session_id=$5 AND d.status IN ('applied','consumed') AND d.runtime_entry_id=i.id
            AND e.kind='input' AND e.seq>tail.seq AND e.seq<=$6",
          &run.conversation,&run.id,&run.task,last,&run.runtime,through);
        Ok(())
    }
}
