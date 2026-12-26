// Run with Node 24 from server/core-rust. No provider requests or production data.
import {execFileSync} from 'node:child_process';
import {stripTypeScriptTypes} from 'node:module';
import {writeFileSync} from 'node:fs';
import {DatabaseSync} from 'node:sqlite';
import {runInNewContext} from 'node:vm';

const read = file => execFileSync('git',['show','origin/dev:server/personal-os/'+file+'.ts'],{encoding:'utf8'}).replaceAll('\r','');
const src=read('store');
const part=(start,end)=>{
 const a=src.indexOf(start), b=src.indexOf(end,a+1);
 if(a<0||b<0)throw Error('review store.ts');
 return src.slice(a,b);
};
const code=stripTypeScriptTypes([
 read('reasoning').replaceAll('export ',''),
 read('model-limits').split('export class ModelLimits')[0].split('\n').filter(line=>!line.startsWith('import ')).join('\n').replaceAll('export ',''),
 part('export function text(', 'export function optionalText(').replace('export ',''),
 'class Store {',
 part('  defaultConnection():','  saveImageModelSelection('),
 part('  modelOptions(', '  saveModelOptions('),
 part('  botConnection(', '  saveBotModel('),
 part('  private resolveModel(', '  userNicknameQuota('),
 '}\nStore'
].join('\n'));
const Store = runInNewContext(code,{URL});
const cases=[];
for (const assigned of ['second','gone','disabled',null]){
 for (const saved of [null,'off','low']){
  for(const input of [null,{connectionId:'default',model:'chat',reasoning:'off'},{connectionId:'second',model:'hidden'},
    {model:'chat',reasoning:'max'},{connectionId:'gone'},{connectionId:'disabled'},
    {model:'chat',provider:'anthropic'},{connectionId:'second',model:'hidden',botDefault:true}]){
   const db=new DatabaseSync(':memory:');
   db.exec(`CREATE TABLE model_connections(id,workspace_id,owner_user_id,provider_id,display_name,endpoint,credential_ref,default_model,status,enabled,is_default,version);
   INSERT INTO model_connections VALUES('default','personal','local-owner','openai','Main','https://main.example','k','main','active',1,1,1),
   ('second','personal','local-owner','openai','Second','https://second.example','k','other','active',1,0,1),
   ('disabled','personal','local-owner','openai','Off','https://old.example','k','old','active',0,0,1);
   CREATE TABLE bots(id,model_connection_id); CREATE TABLE secrets(id,ciphertext);INSERT INTO secrets VALUES('k','fixture');
   CREATE TABLE model_visibility(provider,endpoint,models_json,version); INSERT INTO model_visibility VALUES('openai','https://second.example','["chat","chosen"]',1);
   CREATE TABLE agent_model_settings(bot_id,provider,endpoint,model,reasoning,version); CREATE TABLE model_options(connection_id,model,image_input,version);
   CREATE TABLE tasks(id,bot_id);INSERT INTO tasks VALUES('t','b'); CREATE TABLE task_model_selections(task_id,selection_json);`);
   db.prepare("INSERT INTO bots VALUES('b',?)").run(assigned);
   if(saved)db.prepare("INSERT INTO agent_model_settings VALUES('b','openai','https://second.example','chosen',?,1)").run(saved);
   if(input?.botDefault)db.prepare("INSERT INTO task_model_selections VALUES('t',?)").run(JSON.stringify(input));
   const store=Object.assign(new Store(),{owner:'local-owner',workspace:'personal',isExternalBot:()=>false,
      get:(sql,...args)=>db.prepare(sql).get(...args),decrypt:()=>'',modelLimitSettings:()=>({contextWindow:256000,maxOutputTokens:32000,contextBudget:204800})});
   let expected;
   try{
     if(input?.botDefault){
       const {connectionId,model,provider,endpoint,reasoning}=store.taskModelConfig('t');
       expected={connectionId,model,provider,endpoint,reasoning,botDefault:true};
     }else expected=input?store.resolveInputModel('b',input):store.botTaskModel('b');
   }catch(error){expected=error.message;}
   db.close();
   cases.push({assigned,saved,input,expected});
  }
 }
}
writeFileSync(new URL('./selection.json',import.meta.url),JSON.stringify(cases,null,2)+'\n');
console.log(cases.length, [...new Set(cases.map(c=>typeof c.expected==='string'?c.expected:'ok'))]);
