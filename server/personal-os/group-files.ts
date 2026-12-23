import {
  attachmentLimit,
  attachmentMime,
  attachmentQuota,
  chatAttachmentName,
  chatImageMime,
  readChatFile,
  videoAttachmentLimit,
} from "./chat-files.ts";
import { id, now, type CoreStore } from "./store.ts";
import type { GroupFile } from "../../shared/personal-groups.ts";

export class GroupFiles {
  constructor(private store: CoreStore) {}
  list(messageId: string): GroupFile[] {
    return this.store.all(
      "SELECT id,name,size FROM group_files WHERE message_id=? ORDER BY rowid",
      messageId,
    ) as unknown as GroupFile[];
  }
  upload(group: string, session: string, input: Record<string, unknown>) {
    const encoded = input.data;
    if (
      typeof encoded !== "string" ||
      !encoded.length ||
      encoded.length > Math.ceil(videoAttachmentLimit / 3) * 4 ||
      encoded.length % 4 ||
      !/^[A-Za-z0-9+/]*={0,2}$/.test(encoded)
    )
      throw new Error("文件编码无效");
    const bytes = Buffer.from(encoded, "base64"),
      mime = chatImageMime(bytes, attachmentMime(bytes));
    if (!bytes.length || bytes.length > (mime.startsWith("video/") ? videoAttachmentLimit : attachmentLimit))
      throw new Error("文件超过上传限制");
    this.store.run("DELETE FROM group_files WHERE message_id IS NULL AND created_at<?", now() - 86400000);
    const used = Number(this.store.get("SELECT COALESCE(SUM(size),0) n FROM group_files")!.n);
    if (used + bytes.length > attachmentQuota) throw new Error("群附件空间已满");
    const file = { id: id(), name: chatAttachmentName(input.name), size: bytes.length };
    this.store.insert("group_files", {
      ...file,
      group_id: group,
      session_id: session,
      mime,
      ciphertext: this.store.encrypt(encoded),
      created_at: now(),
    });
    return file;
  }
  bind(group: string, session: string, message: string, files: string[]) {
    if (files.length > 5) throw new Error("每条消息最多五个附件");
    for (const file of files) {
      if (
        !this.store.run(
          "UPDATE group_files SET message_id=? WHERE id=? AND group_id=? AND session_id=? AND message_id IS NULL",
          message,
          file,
          group,
          session,
        ).changes
      )
        throw new Error("附件不属于这条群消息");
    }
  }
  async read(group: string, file: string, download: boolean, joined = 0) {
    const row = this.store.get(
      "SELECT * FROM group_files WHERE group_id=? AND id=? AND message_id IN (SELECT id FROM group_messages WHERE deleted_at IS NULL AND seq>?)",
      group,
      file, joined,
    );
    if (!row) throw new Error("群文件不可用");
    const data = this.store.decrypt(String(row.ciphertext));
    if (download) return { name: row.name, mime: row.mime, data };
    const result = await readChatFile(row, Buffer.from(data, "base64"));
    if (!this.store.get("SELECT 1 FROM group_files f JOIN group_messages m ON m.id=f.message_id WHERE f.id=? AND m.deleted_at IS NULL", file)) throw new Error("群文件已删除");
    return result;
  }
}
