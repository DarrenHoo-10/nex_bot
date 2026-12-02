import { attachmentQuota, ChatFiles } from './chat-files.ts';
import { id, now, type CoreStore, type Row } from './store.ts';

export type ForwardFile = { original: string; id: string; name: string; mime: string; size: number; ciphertext: string; messageId: string };
export type ForwardPart = { content: string; files: ForwardFile[] };

export function linkedFiles(store: CoreStore, group: boolean, selection: string) {
  return group
    ? store.all('SELECT id,name,mime,size,message_id FROM group_files WHERE message_id IN (SELECT value FROM json_each(?)) ORDER BY rowid',selection)
    : store.all(`SELECT f.id,f.name,f.mime,f.size,f.message_id FROM chat_attachments f
        JOIN visible_agent_messages m ON m.id=f.message_id AND m.bot_id=f.bot_id
        WHERE f.message_id IN (SELECT value FROM json_each(?)) AND instr(m.content,'/api/attachments/'||f.id)>0
        AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks t WHERE t.task_id=m.task_id) ORDER BY f.rowid`,selection);
}

export function checkForwardQuota(store: CoreStore, group: boolean, size: number) {
  if (!size) return;
  if (!group) { new ChatFiles(store).checkQuota(size); return; }
  if (Number(store.get('SELECT COALESCE(SUM(size),0) used FROM group_files')!.used) + size > attachmentQuota) throw new Error('群附件空间已满');
}

export async function prepareForwardFiles(store: CoreStore, group: boolean, files: Row[]) {
  const result: ForwardFile[] = [], chatFiles = new ChatFiles(store);
  for (const file of files) {
    const original = String(file.id);
    const local = store.get(`SELECT ciphertext FROM ${group ? 'group_files' : 'chat_attachments'} WHERE id=?`, original);
    if (!local) throw new Error('附件已变化，请重新选择');
    let ciphertext = String(local.ciphertext);
    if (!ciphertext) {
      const object = store.get('SELECT object_key,ciphertext_hash FROM attachment_objects WHERE attachment_id=?', original);
      ciphertext = await chatFiles.readObject(original,object?.object_key,object?.ciphertext_hash);
    }
    result.push({original,id:id(),name:String(file.name),mime:String(file.mime),size:Number(file.size),ciphertext,messageId:String(file.message_id)});
  }
  return result;
}

export function bindForwardFiles(store: CoreStore, part: ForwardPart, messageId: string, target: { botId?: string; groupId?: string }, session: string) {
  for (const file of part.files) {
    const owner: Row = target.groupId ? { group_id:target.groupId } : { bot_id:target.botId! };
    store.insert(target.groupId ? 'group_files' : 'chat_attachments', {
      ...owner,id:file.id,message_id:messageId,session_id:session,name:file.name,mime:file.mime,size:file.size,ciphertext:file.ciphertext,created_at:now()
    });
  }
}
