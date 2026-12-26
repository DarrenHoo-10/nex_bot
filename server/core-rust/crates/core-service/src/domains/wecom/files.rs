//! WeCom receives raw bytes. D14 owns the upload format, quota and object outbox.
use super::*;
use crate::domains::attachments::oss::Oss;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::domains::attachments::{Upload, upload};
use core_wire::domains::attachments::ArchiveResult;

pub(super) fn prepare(file: File, bot: &str, key: &WorkspaceCipher) -> Result<Upload> {
    if file.data.is_empty() || file.data.len() > FILE_LIMIT {
        return Err(CoreError::TooLarge);
    }
    upload(
        &json!({"botId":bot, "name":file.name, "data":STANDARD.encode(file.data)}),
        key,
    )
}

/// The caller binds these ids to the published message before committing the
/// intake receipt. Any failure rolls the whole batch back, including object puts.
pub(super) async fn save(
    tx: &mut PgWrite,
    uploads: Vec<Upload>,
    session: &str,
    cli_bytes: i64,
    objects: Option<&Oss>,
) -> Result<Vec<String>> {
    let mut ids = Vec::with_capacity(uploads.len());
    for upload in uploads {
        let key = objects.map(|o| o.key(&upload.file.id)).transpose()?;
        let saved = tx
            .save_attachment(upload, session, cli_bytes, key.as_deref())
            .await?;
        let ArchiveResult::Complete { attachment } = saved else {
            return Err(CoreError::Conflict);
        };
        ids.push(attachment.id);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_store::{
        domains::{attachments::Blob, conversations::Publication},
        postgres::fixture::{Database, call, isolated},
        test_support::workspace,
    };

    fn sample() -> File {
        File {
            name: "note[1].txt".into(),
            data: b"fixture".to_vec(),
        }
    }

    #[tokio::test]
    async fn attachments_bind_to_the_published_message_or_roll_back() {
        async fn scenario(db: Database) {
            let store = db.store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store, &ctx, &fence,
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
                 VALUES(app.current_wid(),'bot','personal','fixture','active');"
            ).await;
            let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
            let session = "fixture";
            let file = || prepare(sample(), "bot", &cipher).unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let ids = save(&mut tx, vec![file()], session, 0, None).await.unwrap();
            let refs = tx.attachment_links(&ids, "bot", session).await.unwrap();
            assert_eq!(refs, format!("[note_1_.txt](/api/attachments/{})", ids[0]));
            let message = tx
                .publish_chat(Publication {
                    bot: "bot",
                    role: "user",
                    kind: "message",
                    content: &refs,
                    source: "agent-input:bot:wecom-fixture",
                    task: None,
                    conversation: None,
                    sender: None,
                })
                .await
                .unwrap();
            tx.bind_attachments(&ids, "bot", session, &message)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            let mut read = store.read(&ctx).await.unwrap();
            let row = read.attachment(&ids[0]).await.unwrap().unwrap();
            assert_eq!(row.message.as_ref(), Some(&message));
            let Blob::Local(parts) = read.attachment_blob(&ids[0]).await.unwrap() else {
                panic!("expected local ciphertext")
            };
            assert_eq!(
                cipher.decrypt(&parts[0]).unwrap().as_str(),
                STANDARD.encode(b"fixture")
            );
            drop(read);

            // Exercise the object outbox without making a storage request.
            let objects = Oss::new(
                "fixture",
                "oss-cn-test.aliyuncs.com",
                "test".into(),
                "example".into(),
                "fixture".into(),
            )
            .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let pending = save(&mut tx, vec![file()], session, 0, Some(&objects))
                .await
                .unwrap();
            let key = objects.key(&pending[0]).unwrap();
            assert!(tx.active_upload(&key).await.unwrap().is_some());
            assert!(
                tx.bind_attachments(&pending, "bot", "other", &message)
                    .await
                    .is_err()
            );
            drop(tx);
            let mut read = store.read(&ctx).await.unwrap();
            assert!(read.attachment(&pending[0]).await.unwrap().is_none());
            assert!(read.active_upload(&key).await.unwrap().is_none());
            drop(read);

            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(
                save(&mut tx, vec![file()], session, 200 * 1024 * 1024, None)
                    .await
                    .is_err()
            );
        }
        isolated(scenario).await;
    }
}
