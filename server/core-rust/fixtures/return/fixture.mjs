// Standalone synthetic Node 24 fixtures. No server, credentials, sockets or
// repository test runner. Always use temporary copies of the legacy schema.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DatabaseSync } from 'node:sqlite';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fixture, seedQueues, seedPrivacy } from './seed.mjs';
import { verify } from '../../ops/node-return/verify.mjs';
import { sanitize } from '../../ops/node-return/sanitize.mjs';
import { stateOrder } from '../../ops/node-return/state.mjs';
import { openCopy, probe } from '../../ops/node-return/files.mjs';
import { digest } from '../../ops/node-return/rows.mjs';
import { routineReports, blockedJobs, recoveredDispatch, recoveredMail } from '../../ops/node-return/settle.mjs';

function scenario(name, setup, check) {
  test(name,()=>fixture(f=>{
    const records=setup(f)??[];
    f.close();
    const request={ctx:f.ctx,snapshot:f.ctx.emergency?null:f.snapshot,records,test_only:true};
    assert.equal(sanitize(request),true);
    assert.equal(verify({...request,ctx:{...f.ctx,report:join(f.ctx.candidate,'verify.json')}}),true);
    const copy=openCopy(f.ctx,'verify');
    try {
      assert.deepEqual(copy.s.all('PRAGMA foreign_key_check'),[]);
      check(copy.s,request,copy.projection);
    } finally {copy.close();}
  }));
}

for (const status of ['succeeded','failed']) {
  scenario('recovery cannot issue reports, activity pushes, dispatch or read mail after '+status,({s,snapshot})=>{
    seedQueues(s);
    snapshot.state.apns_devices=s.all('SELECT * FROM apns_devices');
    snapshot.evidence.cli_agent_ops=[{id:'op',op:'start',device_id:'d',session_key:status==='succeeded'?'new':null,
      status,finished_at:10,error_code:status==='failed'?'device_offline':null}];
    snapshot.evidence.sync_head=[{cursor_value:10_000_000,privacy_epoch:345}];
  },s=>{
    for (const sql of [routineReports,blockedJobs,recoveredDispatch,recoveredMail]) assert.deepEqual(s.all(sql),[]);
    assert.equal(s.get('SELECT status FROM tasks WHERE id=?','r').status,'cancelled');
    assert.equal(s.get('SELECT status FROM routine_occurrences').status,'skipped');
    assert.equal(s.get('SELECT status FROM routine_occurrence_attempts').status,'skipped');
    assert.equal(s.get('SELECT enabled FROM agent_routines').enabled,1);
    assert.ok(s.get('SELECT next_due_at FROM agent_routines').next_due_at>Date.now());
    assert.equal(s.get('SELECT activity_token FROM apns_devices').activity_token,null);
    assert.equal(s.get('SELECT status FROM cli_agent_ops').status,status);
    assert.equal(s.get('SELECT status FROM cli_team_runs').status,'paused');
    assert.equal(s.get('SELECT count(*) n FROM sync_events').n,1);
    assert.equal(s.get('SELECT seq FROM sync_events').seq,1_010_000_000);
    assert.equal(s.get('SELECT privacy_epoch FROM sync_state').privacy_epoch,1_000_345);
  });
}

// A missing inventory carries no deletion evidence. An exported empty
// inventory is authoritative. Exercise both with the same old document.
for (const available of [false, true]) {
  const coverage = available ? 'empty memory inventory removes the document' : 'unavailable memory domain preserves the document';
  scenario(coverage, ({s, snapshot}) => {
    seedPrivacy(s);
    if (available) snapshot.inventory.memory_documents = [];
    else snapshot.unavailable.push('memory');
    // Other domains in the same snapshot still apply their deletions.
    snapshot.inventory.todos = [];
  }, (s, {ctx}) => {
    const report = JSON.parse(readFileSync(join(ctx.candidate,'details.json'), 'utf8'));
    const doc = s.get(`SELECT d.status,d.title,d.version,c.content FROM memory_documents d
      JOIN memory_content c ON c.document_id=d.id WHERE d.id='doc'`);
    assert.ok(s.get("SELECT deleted_at FROM todos WHERE id='todo'").deleted_at);
    if (available) {
      assert.equal(report.inputs.inventory.memory_documents, 0);
      assert.equal(report.removed.memory_documents, 1);
      assert.equal(doc.status, 'deleted');
      assert.equal(doc.content, '');
    } else {
      assert.ok(report.unavailable.includes('memory'));
      assert.ok(!Object.hasOwn(report.inputs.inventory, 'memory_documents'));
      assert.ok(!Object.hasOwn(report.removed, 'memory_documents'));
      assert.deepEqual({...doc}, {status:'active', title:'old', version:1, content:'sensitive'});
      assert.equal(s.get("SELECT open FROM matter_pages WHERE document_id='doc'").open, 'sensitive');
      assert.equal(s.get('SELECT count(*) n FROM memory_forget_rules').n, 0);
      assert.ok(!existsSync(join(ctx.candidate, 'forget-journal.json')));
    }
  });
}

// Both Feishu mappings contribute to the same SQLite table. Having the
// private half alone cannot prove the old shared connector was revoked.
scenario('unavailable shared Feishu mapping preserves a binding despite an empty private projection', ({s, snapshot}) => {
  seedPrivacy(s);
  snapshot.unavailable.push('shared_feishu');
  snapshot.state.personal_feishu_apps = [];
}, s => {
  const app = s.get(`SELECT a.app_secret,a.connection,c.enabled FROM personal_feishu_apps a
    JOIN personal_connectors c ON c.id=a.connector_id WHERE a.app_id='app'`);
  assert.equal(app.enabled, 1);
  assert.equal(app.connection, 'idle');
  assert.equal(s.decrypt(app.app_secret), 'demo');
});

scenario('deleted content, revoked bindings and archived bot stay inaccessible',({s,snapshot})=>{
  seedPrivacy(s);
  s.db.exec(`INSERT INTO native_groups(id,name,rules,updated_at) VALUES('group','G','',1);
    INSERT INTO group_members VALUES('group','b',1,1);
    INSERT INTO group_roots(id,session_id) VALUES('root','s');
    INSERT INTO group_messages(id,group_id,root_id,author,content,mentions,route,created_at)
      VALUES('msg','group','root','user','old','[]','',1);
    INSERT INTO group_dispatch_waits VALUES('group','b','root','msg');
    INSERT INTO cli_agent_workbench(id,created_at,updated_at) VALUES('work',1,1);
    INSERT INTO cli_agent_notes VALUES('note','work','m',1,0,1,'old',1,1,1);
    INSERT INTO cli_agent_pastes VALUES('op','ss',1,NULL,'[]');`);
  snapshot.inventory={bots:[{id:'b',status:'archived'}],todos:[{id:'todo',deleted_at:12}],
    chat_attachments:[],memory_documents:[{id:'doc',status:'deleted'}],native_groups:[],
    cli_agent_workbench:[],cli_agent_notes:[],cli_agent_pastes:[]};
  snapshot.state={feishu_group_members:[],feishu_account_codes:[],personal_connectors:s.all('SELECT * FROM personal_connectors')};
},s=>{
  for (const table of ['chat_attachments','todo_attachments','matter_pages','matter_lookups','feishu_chat_history',
    'feishu_group_members','group_dispatch_waits','group_members','cli_agent_notes','cli_agent_pastes']) {
    assert.equal(s.get('SELECT count(*) n FROM '+table).n,0,table);
  }
  assert.equal(s.get('SELECT status FROM memory_documents').status,'deleted');
  assert.equal(s.get('SELECT content FROM memory_content').content,'');
  assert.equal(s.get('SELECT payload FROM feishu_router_inbox').payload,'{}');
  assert.notEqual(s.get('SELECT consumed_at FROM feishu_account_codes').consumed_at,null);
  assert.equal(s.get('SELECT enabled FROM personal_connectors').enabled,0);
  assert.equal(s.get('SELECT archived FROM native_groups').archived,1);
  assert.ok(s.get('SELECT version FROM todos').version>1);
  assert.equal(s.get('SELECT version FROM cli_agent_workbench').version,2);
});

scenario('rotate device credentials and revoke access without deleting parents',({s,snapshot})=>{
  s.db.exec(`INSERT INTO devices(id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at)
    VALUES('pc','personal','local-owner','fixture','windows','1','bound','{}',1);
    INSERT INTO device_credentials VALUES('old','pc','family',1,lower(hex(randomblob(32))),lower(hex(randomblob(32))),'active',1,2,3,4);
    INSERT INTO device_local_grants VALUES('pc','local','personal','local-owner',1,'{}','active',1);
    INSERT INTO device_grants VALUES('grant','personal','local-owner','b','pc','local',1,'{}','active',1,4,1);`);
  const old=s.get("SELECT * FROM device_credentials");
  snapshot.state.device_credentials=[{...old,id:'new',access_hash:'a'.repeat(64),refresh_hash:'b'.repeat(64),generation:2}];
  snapshot.state.device_local_grants=[];
  snapshot.state.device_grants=[];
},s=>{
  assert.equal(s.get("SELECT id FROM device_credentials WHERE status='active'").id,'new');
  assert.equal(s.get("SELECT status FROM device_credentials WHERE id='old'").status,'revoked');
  assert.equal(s.get("SELECT status FROM device_local_grants").status,'revoked');
  assert.equal(s.get("SELECT status FROM device_grants").status,'revoked');
});

scenario('cancelled or ended jobs and retired bots close with no background sweep',({s,snapshot})=>{
  seedQueues(s);
  snapshot.inventory.bots=[];
},s=>{
  assert.equal(s.get("SELECT status FROM bots WHERE id='b'").status,'deleted');
  assert.equal(s.get("SELECT count(*) n FROM bot_lifecycle_operations WHERE phase!='done'").n,0);
  assert.equal(s.get("SELECT count(*) n FROM bot_lifecycle_objects").n,0);
});

scenario('legacy deletion is confirmed but a separate unresolved hold remains isolated',({ctx,snapshot})=>{
  const db=new DatabaseSync(ctx.legacy_directory);
  for (const subject of ['gone','held']) {
    db.prepare("INSERT INTO enrollment VALUES(?,?,?,?)").run(subject,digest([ctx.issuer,subject]),subject,Buffer.alloc(32,1));
    db.prepare("INSERT INTO quarantine VALUES(?,?,1,NULL)").run('hold-'+subject,subject);
  }
  db.prepare("INSERT INTO quarantine VALUES('released','held',0,NULL)").run();
  db.close();
  snapshot.state.deleted_subjects=[{issuer:ctx.issuer,subject:'gone',deleted_at:22}];
},(s,{ctx})=>{
  assert.deepEqual(s.all('SELECT subject FROM deleted_subjects').map(r=>r.subject),['gone']);
  for (const subject of ['gone','held']) {
    const marker=join(ctx.candidate,'deleted-workspaces',digest([ctx.issuer,subject])+'.json');
    assert.equal(JSON.parse(readFileSync(marker)).state,subject==='gone'?'confirmed':'unknown');
  }
});

scenario('real old ciphertext is required for the offline probe',()=>{},(s,{ctx})=>{
  assert.ok(probe(s,true));
  writeFileSync(ctx.vault,Buffer.alloc(32,7));
  const wrong=openCopy(ctx,'decrypt-probe');
  try {assert.equal(probe(wrong.s),false);} finally {wrong.close();}
});

scenario('stale offline replacement disables the old session without erasing an unconfirmed bot',({s,ctx})=>{
  ctx.offline=true;
  return [{action:'session_replacement',object:s.get('SELECT token_hash FROM user_sessions').token_hash,eventId:'one',operationId:'op'},
    {action:'bot_delete',object:'b',eventId:'two',operationId:'op'}];
},s=>{
  assert.equal(s.get("SELECT status FROM bots WHERE id='b'").status,'archived');
  assert.ok(s.get('SELECT revoked_at FROM user_sessions').revoked_at);
});

test('unsafe sync overflow cannot publish a successful report',()=>fixture(({s,ctx,close,snapshot})=>{
  snapshot.evidence.sync_head=[{cursor_value:Number.MAX_SAFE_INTEGER,privacy_epoch:0}];
  close();
  assert.throws(()=>sanitize({ctx,snapshot,records:[]}),/unsafe clock/);
  assert.ok(!existsSync(ctx.report));
}));

scenario('vault trash and hard purge follow the distinct old FK rules',({s,snapshot})=>{
  for (const id of ['soft','purge']) {
    s.run('INSERT INTO secrets VALUES (?,?)','vault:sec_'+id,s.encrypt('test'));
    s.run("INSERT INTO vault_items(id,workspace_id,owner_user_id,scene,form_json,secret_ref,created_by,created_at,updated_at) VALUES(?,'personal','local-owner',?,'{}',?,'user',1,1)",id,id,'vault:sec_'+id);
  }
  snapshot.inventory.vault_items=[{id:'soft',deleted_at:17}];
  snapshot.inventory.secrets=[{id:'vault:sec_soft'},{id:'model-key'}];
},s=>{
  assert.equal(s.get('SELECT deleted_at FROM vault_items').deleted_at,17);
  assert.ok(!s.get("SELECT 1 FROM secrets WHERE id='vault:sec_purge'"));
  assert.equal(s.get("SELECT count(*) n FROM vault_items").n,1);
});

scenario('WeCom history and attempted Feishu messages retain non-retry evidence',({s})=>{
  seedQueues(s);
  s.run("INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,url,transport,kind,created_at) VALUES('we','personal','local-owner','WeCom','','http','wecom',1)");
  s.run("INSERT INTO personal_wecom_apps(connector_id,wecom_bot_id,bot_secret,bot_id,connection,created_at) VALUES('we','wc',?,'b','connected',1)",s.encrypt('test'));
  s.run("INSERT INTO personal_wecom_task_origins VALUES('j','we','b',1,'chat','single','sender')");
  s.run("INSERT INTO agent_messages VALUES('reply','b','personal','local-owner',1,'assistant','message',NULL,'j','demo','answer:j',1,'c',NULL)");
  s.run("INSERT INTO feishu_delivery_parts(id,source_key,app_id,chat_id,conversation_id,content,part,uuid,state,created_at) VALUES('part','key','app','chat','c','text',0,'old-uuid','sending',1)");
},s=>{
  assert.equal(s.get("SELECT state FROM personal_wecom_outbound WHERE answer_id='reply'").state,'unknown');
  assert.equal(s.get("SELECT state FROM feishu_delivery_parts WHERE uuid='old-uuid'").state,'needs_reconciliation');
  assert.equal(s.get("SELECT seq FROM feishu_reply_cursors WHERE bot_id='b'").seq,1);
});

scenario('emergency revokes all clients and disables outbound connections',({s,ctx})=>{
  seedQueues(s);
  seedPrivacy(s);
  ctx.emergency=true;
  ctx.offline=true;
},s=>{
  assert.ok(s.get('SELECT revoked_at FROM user_sessions').revoked_at);
  assert.equal(s.get("SELECT enabled FROM personal_connectors").enabled,0);
  assert.equal(s.get("SELECT count(*) n FROM apns_devices").n,0);
});

scenario('matched forget record removes task text and projection before reopening',({s,runtime,snapshot})=>{
  seedQueues(s);
  s.run("INSERT INTO runtime_sessions(id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at) VALUES('rt','personal','local-owner','c','b','key','sdk',1,'active',1)");
  runtime.db.exec("INSERT INTO projections VALUES('rt','[]'); INSERT INTO projection_entries VALUES('rt',0,'head','{}')");
  snapshot.state.memory_forget_rules=[{id:'rule',selector_hash:'selector',plan_json:JSON.stringify({
    documents:[],tasks:['r'],messages:[],bots:[],selectorHash:'selector',revision:'revision'
  })}];
},(s,request,projection)=>{
  assert.equal(s.get("SELECT objective FROM tasks WHERE id='r'").objective,'[已遗忘]');
  assert.equal(projection.db.prepare("SELECT count(*) n FROM projections").get().n,0);
  assert.equal(projection.db.prepare("SELECT count(*) n FROM projection_entries").get().n,0);
  assert.ok(existsSync(join(request.ctx.candidate,'forget-journal.json')));
});

scenario('a deleted chat reference preserves an independently owned todo file',({s,snapshot})=>{
  seedPrivacy(s);
  s.run("INSERT INTO agent_messages VALUES('media','b','personal','local-owner',1,'user','message',NULL,NULL,?,'media',1,'c',NULL)",
    'kept ![file](/api/attachments/file)');
  s.run("UPDATE chat_attachments SET message_id='media' WHERE id='file'");
  snapshot.inventory.chat_attachments=[{id:'file',message_id:null}];
},s=>{
  assert.equal(s.get("SELECT content FROM agent_messages WHERE id='media'").content,'kept');
  assert.equal(s.get("SELECT message_id FROM chat_attachments WHERE id='file'").message_id,null);
  assert.equal(s.get('SELECT attachment_id FROM todo_attachments').attachment_id,'file');
});

scenario('offline refresh uses the last snapshot cursors and the original reminder day',({s,snapshot,ctx})=>{
  ctx.offline=true;
  snapshot.state.stock_report_cursors=[{instance_id:'i',cursor:123}];
  snapshot.state.stock_public_report_cursors=[{instance_id:'i',cursor:456}];
  snapshot.state.stock_history_cursors=[{scope_id:'history',cursor:77,has_more:0,tombstones:1,last_error:null,updated_at:11,cursor_version:2}];
  snapshot.state.user_preferences=[{key:'memory.reminders',value_json:'{"lastDay":"2026-01-02"}',version:3,updated_at:12}];
},(s,{ctx,snapshot})=>{
  assert.equal(s.get("SELECT cursor FROM stock_report_cursors").cursor,123);
  assert.equal(s.get("SELECT cursor FROM stock_public_report_cursors").cursor,456);
  assert.equal(s.get("SELECT cursor FROM stock_history_cursors").cursor,77);
  assert.equal(s.get("SELECT value_json FROM user_preferences WHERE key='memory.reminders'").value_json,'{"lastDay":"2026-01-02"}');
  assert.equal(JSON.parse(readFileSync(join(ctx.candidate,'details.json'))).reviewWindow.from,snapshot.captured_ms);
});

scenario('every current state mapping targets an old primary key and stale flags are dropped',({s,snapshot})=>{
  seedQueues(s);
  seedPrivacy(s);
  for (const table of stateOrder) snapshot.state[table]=s.all('SELECT * FROM '+table);
  snapshot.state.secrets=snapshot.state.secrets.filter(r=>r.id==='node-config');
  s.run("INSERT INTO account_flags VALUES('is_internal','1',1)");
},s=>{
  assert.equal(s.get("SELECT count(*) n FROM account_flags").n,0);
  assert.equal(s.get("SELECT count(*) n FROM user_sessions WHERE revoked_at IS NULL").n,1);
  assert.equal(s.get("SELECT count(*) n FROM feishu_group_members").n,1);
});
