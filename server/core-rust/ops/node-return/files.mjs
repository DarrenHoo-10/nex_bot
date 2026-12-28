import { closeSync, fsyncSync, lstatSync, mkdirSync, openSync, readFileSync, realpathSync, renameSync, writeFileSync } from 'node:fs';
import { dirname, isAbsolute, join, resolve } from 'node:path';
import { randomUUID } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { pathToFileURL } from 'node:url';
import { CoreStore } from '../../../personal-os/store.ts';
import { ProjectionStore } from '../../../personal-os/projection.ts';
import { tableExists } from './rows.mjs';

export function privatePath(path, directory) {
  const meta=lstatSync(path);
  if (!isAbsolute(path) || resolve(path)!==path || realpathSync(path)!==path ||
      (directory ? !meta.isDirectory() : (!meta.isFile() || meta.nlink!==1)) ||
      (process.platform!=='win32' && (meta.mode & 0o077))) throw Error('unsafe path');
}
export function privateFile(path) { privatePath(path,false); }
// Only closed copies or the stopped legacy registry may be inspected here.
// Read-only without immutable can create a root-owned WAL/SHM pair.
export function closedDatabase(path) {
  privateFile(path);
  for (const suffix of ['-wal','-shm','-journal']) {
    if (lstatSync(path+suffix,{throwIfNoEntry:false})) throw Error('database sidecar');
  }
  const url=pathToFileURL(path);
  url.search='?mode=ro&immutable=1';
  return new DatabaseSync(url.href,{readOnly:true,enableForeignKeyConstraints:true});
}
export function atomic(path, contents) {
  const parent=dirname(path);
  mkdirSync(parent,{mode:0o700,recursive:true});
  privatePath(parent,true);
  const temp=join(parent,randomUUID());
  const fd=openSync(temp,'wx',0o600);
  try { writeFileSync(fd,contents);fsyncSync(fd); } finally { closeSync(fd); }
  renameSync(temp,path);
  if (process.platform!=='win32') {
    const d=openSync(parent,'r');
    try { fsyncSync(d); } finally { closeSync(d); }
  }
}

export function openCopy(ctx, mode) {
  const dir=ctx.candidate;
  privatePath(dir,true);
  if (mode!=='decrypt-probe' && (dir!==join(ctx.batch_root,ctx.input.attempt) || !ctx.rollback_id)) {
    throw Error('not a candidate');
  }
  privateFile(ctx.vault);
  const key=readFileSync(ctx.vault);
  if (key.length!==32 || !key.some(Boolean)) throw Error('vault');
  const readOnly=mode!=='sanitize';
  const handles=[];
  function open(name) {
    const path=join(dir,name);
    privateFile(path);
    const db=readOnly?closedDatabase(path):new DatabaseSync(path,{enableForeignKeyConstraints:true});
    handles.push(db);
    if (readOnly) db.exec('PRAGMA query_only=ON');
    else db.exec('PRAGMA synchronous=FULL;PRAGMA secure_delete=ON;PRAGMA foreign_keys=ON');
    return db;
  }
  function close() {
    try {
      for (const db of handles) {
        if (!readOnly) db.exec('PRAGMA wal_checkpoint(TRUNCATE);PRAGMA journal_mode=DELETE');
      }
    } finally {
      for (const db of handles) if (db.isOpen) db.close();
      key.fill(0);
    }
  }
  try {
    // Use the old methods directly. Neither constructor may initialize an
    // empty database, migrate schema or run an application recovery hook.
    const s=Object.assign(Object.create(CoreStore.prototype),{db:open('core.db'),dir,key,workspace:'personal',
      owner:'local-owner',session:'desktop-owner',attachmentJobs:new Map(),taskRecallListeners:new Set()});
    const projection=mode==='decrypt-probe'?null:Object.assign(Object.create(ProjectionStore.prototype),{db:open('runtime.db')});
    return {s,projection,close};
  } catch (error) {close();throw error;}
}

const encrypted={
  auto_approval_settings:['script'],
  secrets:['ciphertext'],personal_connectors:['credential'],personal_connector_monitors:['secret_enc'],
  personal_feishu_apps:['app_secret','user_token'],personal_wecom_apps:['bot_secret','bind_code'],
  external_bots:['wake_secret_enc','pending_secret_enc'],stock_finance_bindings:['lease','renewal'],
  stock_finance_sessions:['lease'],apns_devices:['token_ciphertext','activity_token'],chat_attachments:['ciphertext'],
};

export function probe(s, all=false) {
  let tested=0;
  for (const [table,fields] of Object.entries(encrypted)) {
    if (!tableExists(s,table)) continue;
    for (const field of fields) {
      const query='SELECT '+field+' value FROM '+table+' WHERE '+field+" IS NOT NULL AND "+field+"<>''";
      for (const row of s.db.prepare(query).iterate()) {
        // A negative witness is a completed check. Keep database and file
        // errors distinct so the controller can identify execution failures.
        try {s.decrypt(row.value);} catch {return false;}
        tested++;
        if (!all) return true;
        if (table==='chat_attachments') break;
      }
    }
  }
  return tested>0;
}
