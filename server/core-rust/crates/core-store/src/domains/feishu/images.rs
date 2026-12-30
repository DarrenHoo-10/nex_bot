//! Sticker bytes are the durable source until a read-back verifies the OSS
//! object. No transaction spans an OSS request. A transfer attempt is scoped
//! to one sticker and one immutable object key.
use super::*;

pub enum FeishuImage {
    Local(Vec<u8>),
    Remote { key: String, digest: String },
}

pub enum FeishuImageWork {
    Upload(String),
    Delete(String),
}

pub struct FeishuTransfer {
    pub sticker: String,
    pub key: String,
    pub generation: i64,
}

impl<M: Send> PgTx<M> {
    pub async fn feishu_image(&mut self, id: &str) -> Result<(FeishuImage, String)> {
        let w = self.context().wid();
        type Image = (Option<Vec<u8>>, Option<String>, Option<String>, String);
        let (bytes, key, digest, mime): Image = row!(
            self,
            "SELECT i.bytes,i.object_key,i.object_digest,s.mime
             FROM app.feishu_images i JOIN app.feishu_stickers s ON (s.wid,s.id)=(i.wid,i.sticker_id)
             WHERE i.wid=$1 AND i.sticker_id=$2",
            w, id
        ).ok_or(CoreError::Legacy { status: 404, message: "表情包图片不存在".into(), code: None })?;
        let image = match (bytes, key, digest) {
            (Some(bytes), None, None) => FeishuImage::Local(bytes),
            (None, Some(key), Some(digest)) => FeishuImage::Remote { key, digest },
            _ => return Err(CoreError::InputMismatch),
        };
        Ok((image, mime))
    }

    pub async fn feishu_image_current(&mut self, id: &str, key: &str) -> Result<bool> {
        let w = self.context().wid();
        Ok(val!(
            self,
            "SELECT EXISTS(SELECT FROM app.feishu_images WHERE wid=$1 AND sticker_id=$2 AND object_key=$3)",
            w,
            id,
            key
        ))
    }

    pub async fn next_feishu_image(&mut self, at: i64) -> Result<Option<FeishuImageWork>> {
        let w = self.context().wid();
        let next: Option<(bool,String)> = row!(self,
            "SELECT removing,item FROM (
                (SELECT true AS removing,object_key AS item,due_at FROM app.feishu_image_deletions
                 WHERE wid=$1 AND due_at<=$2 ORDER BY due_at,object_key LIMIT 1)
                UNION ALL
                (SELECT false,sticker_id,transfer_due FROM app.feishu_images
                 WHERE wid=$1 AND bytes IS NOT NULL AND transfer_due<=$2 ORDER BY transfer_due,sticker_id LIMIT 1)
             ) q ORDER BY due_at,removing DESC LIMIT 1",
            w,at
        );
        Ok(next.map(|(removing, id)| {
            if removing {
                FeishuImageWork::Delete(id)
            } else {
                FeishuImageWork::Upload(id)
            }
        }))
    }

    pub async fn feishu_transfer_bytes(
        &mut self,
        transfer: &FeishuTransfer,
    ) -> Result<Option<(Vec<u8>, Option<String>)>> {
        let w = self.context().wid();
        Ok(row!(
            self,
            "SELECT i.bytes,s.content_hash FROM app.feishu_images i
             JOIN app.feishu_stickers s ON (s.wid,s.id)=(i.wid,i.sticker_id)
             WHERE i.wid=$1 AND i.sticker_id=$2 AND i.upload_key=$3 AND i.transfer_generation=$4
               AND i.bytes IS NOT NULL AND octet_length(i.bytes) BETWEEN 1 AND 10485760",
            w,
            &transfer.sticker,
            &transfer.key,
            transfer.generation
        ))
    }
}

impl PgWrite {
    pub async fn claim_feishu_transfer(
        &mut self,
        sticker: String,
        fresh: &str,
        at: i64,
    ) -> Result<Option<FeishuTransfer>> {
        let w = self.context().wid();
        // Leave enough time for the bounded PUT and read-back. A new worker
        // can probe the very same key after an interrupted attempt.
        let row: Option<(String, i64)> = row!(
            self,
            "UPDATE app.feishu_images SET upload_key=coalesce(upload_key,$3),
                transfer_due=$4::bigint+300000,transfer_generation=transfer_generation+1
             WHERE wid=$1 AND sticker_id=$2 AND bytes IS NOT NULL AND transfer_due<=$4
             RETURNING upload_key,transfer_generation",
            w,
            &sticker,
            fresh,
            at
        );
        Ok(row.map(|(key, generation)| FeishuTransfer {
            sticker,
            key,
            generation,
        }))
    }

    pub async fn publish_feishu_image(
        &mut self,
        transfer: &FeishuTransfer,
        digest: &str,
    ) -> Result<bool> {
        let w = self.context().wid();
        Ok(exec!(
            self,
            "UPDATE app.feishu_images i SET object_key=i.upload_key,object_digest=$5,
                upload_key=NULL,bytes=NULL,transfer_due=0
             WHERE i.wid=$1 AND i.sticker_id=$2 AND i.upload_key=$3 AND i.transfer_generation=$4
               AND EXISTS(SELECT FROM app.feishu_stickers s WHERE s.wid=i.wid AND s.id=i.sticker_id
                          AND (s.content_hash IS NULL OR s.content_hash=$5))",
            w,
            &transfer.sticker,
            &transfer.key,
            transfer.generation,
            digest
        ) == 1)
    }

    // A corrupt, immutable object cannot be overwritten. Its replacement
    // receives a new key, and the withdrawal trigger retires the old one.
    pub async fn retire_feishu_upload(&mut self, transfer: &FeishuTransfer) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "UPDATE app.feishu_images SET upload_key=NULL
             WHERE wid=$1 AND sticker_id=$2 AND upload_key=$3 AND transfer_generation=$4",
            w,
            &transfer.sticker,
            &transfer.key,
            transfer.generation
        );
        Ok(())
    }

    pub async fn claim_feishu_deletion(&mut self, key: &str, at: i64) -> Result<bool> {
        let w = self.context().wid();
        if exec!(
            self,
            "UPDATE app.feishu_image_deletions SET due_at=$3::bigint+120000
             WHERE wid=$1 AND object_key=$2 AND due_at<=$3",
            w,
            key,
            at
        ) != 1
        {
            return Ok(false);
        }
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.feishu_images WHERE wid=$1 AND (object_key=$2 OR upload_key=$2))",
            w,
            key
        ) {
            return Ok(false);
        }
        Ok(!self.object_referenced(key).await?)
    }

    pub async fn finish_feishu_deletion(&mut self, key: &str, at: i64) -> Result<()> {
        let w = self.context().wid();
        exec!(
            self,
            "DELETE FROM app.feishu_image_deletions WHERE wid=$1 AND object_key=$2 AND due_at=$3",
            w,
            key,
            at + 120000
        );
        Ok(())
    }
}
