use super::*;
use std::time::Duration;

#[tokio::test]
async fn lost_ack_waits_for_the_original_admission() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let mut first = store.write(&c, &f).await.unwrap();
        let expected = first
            .send_chat(submission("lost", "once", None), &Local)
            .await
            .unwrap();
        // Start the second transaction before measuring. The normal row-lock
        // timeout is 200 ms, far below the time the first writer holds its inbox.
        let mut second = store.write(&c, &f).await.unwrap();
        let wait = Instant::now();
        let (committed, replay) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                first.commit().await
            },
            second.send_chat(submission("lost", "once", None), &Local)
        );
        committed.unwrap();
        assert_eq!(replay.unwrap(), expected);
        assert!(wait.elapsed() >= Duration::from_millis(500));
        second.commit().await.unwrap();
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.tasks),(SELECT count(*) FROM app.message)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(counts, (1, 1));
    })
    .await;
}
