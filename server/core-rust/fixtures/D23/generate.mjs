// Regenerate with Node 24. Only pure formatting and selection functions are
// evaluated. No runtime, databases, shell processes or account credentials.
import {execFileSync} from 'node:child_process'
import {stripTypeScriptTypes} from 'node:module'
import {writeFileSync} from 'node:fs'
import {runInNewContext} from 'node:vm'
const revision=process.argv[2]||'a71917ef0'
const read=file=>execFileSync('git',['show',revision+':'+file],{encoding:'utf8',maxBuffer:2e6})
const team=read('server/personal-os/cli-agents/team.ts')
const shared=read('shared/cli-team.ts')
const sender=read('server/personal-os/cli-agents/sender-label.ts')
function part(s,a,b){
 const i=s.indexOf(a),j=s.indexOf(b,i+1)
 if(i<0||j<0)throw new Error('Legacy definition changed: '+a)
 return s.slice(i,j).trim()
}
const shots=read('server/personal-os/cli-agents/dispatch-shots.ts')
const collaboration=read('server/personal-os/cli-agents/bot-collaborations.ts')
const relay=read('server/personal-os/cli-agents/dispatch-relay.ts')
const literals=(file,names)=>names.map(k=>file.match(new RegExp('const '+k+' = [^;]+;'))[0]).join('\n')
const bot=read('server/personal-os/cli-agents/bot-links.ts')
const code=[
 literals(read('shared/cli-agents.ts'),['CLI_OUTDATED_TEXT']),
 team.match(/const ENGINE_DISPLAY:[^;]+;/)[0],
 part(team,'function asStr','function firstLine'),
 literals(team,['LEAD_APPROVAL_TIMEOUT_MS','LEAD_APPROVAL_MIN_REMAINING_MS','LEAD_APPROVAL_EXPIRY_BUFFER_MS','STEER_RECEIPT_GRACE_MS']),
 literals(bot,['BOT_APPROVAL_TIMEOUT_MS','BOT_APPROVAL_MIN_REMAINING_MS','BOT_APPROVAL_EXPIRY_BUFFER_MS']),
 'function steer({hasAnchor,endAt,deviceEnd,previousEnd,since,mailCreatedAt,sentAt,latest,ts}) {',
 part(team,'const turnEndedForSteer','if (!delivered && !complete && !expired)'),
 'return expired}',
 'function hold(remainingMs){',
 team.match(/if \(remainingMs <= LEAD_APPROVAL_MIN_REMAINING_MS\) return;/)[0],
 team.match(/const leadTimeoutMs = [^;]+;/)[0],
 'return leadTimeoutMs}',
 'function botHold(remainingMs){const options={}',bot.match(/this\.approvalTimeoutMs = options\.approvalTimeoutMs [^;]+;/)[0],
 part(bot,'if (remainingMs <= BOT_APPROVAL_MIN_REMAINING_MS)','const timer = setTimeout'),
 'return timeoutMs}',
 'class Accounts { constructor(d){this.hub={hasFeature:()=>d.accountApi,accounts:()=>d.accounts}}',
 part(team,'private teamAccounts','private safeApiHost'),'}',
 part(collaboration,'function leadStatus','/** Every Bot'),
 relay.slice(relay.indexOf('function finalLabel')),
 part(shots,'export const SHOTS_MAX','/** Migration'),
 part(shots,'function shotRoot','export interface ShotSource'),
 part(shots,'export function mergeShots','export const shotIds'),
 part(team,'function formatModelEntry','interface PlannedLaunchSpec'),
 part(team,'function firstLine','function pendingRequestView'),
 part(shared,'export const TEAM_FINDING_SEVERITY_LABEL','export interface CliTeamFindingCount'),
 part(shared,'const TEAM_HEADER_LINE_RE','export function buildTeamTaskBrief'),
 'const PULL_MAX_BYTES=8192, TEAM_REPORT_HEADER='+sender.match(/const TEAM_REPORT_HEADER = (".*?");/)[1],
 'class Formatter {',
 part(team,'private formatPullText','/** Internal native-lead pull:'),
 part(team,'private teamScriptBlock','private markScriptInjected'),
 'senderLabel(runId,id){return id} decryptText(text){return text} parseJson(text){return JSON.parse(text)} }',
 '({Accounts,steer,hold,botHold,leadStatus,totalChanges,dispatchRelay,splitShots,mergeShots,matchHarnessModel,formatModelList,buildTeamReportBrief,formatter:new Formatter()})',
].join('\n').replaceAll('export ','')
const lib=runInNewContext(stripTypeScriptTypes(code),{utf8ByteLength:s=>Buffer.byteLength(s)},{timeout:1000})
const sample=(id,type,body,payload={})=>({id,sender:'pi-1',subject:'验证变更',type,body,payload_json:JSON.stringify(payload)})
const report=sample('r1','report','已检查。',{brief:'发现一项',outcome:'succeeded',files:['a.rs'],findings:[{severity:'p1',file:'a.rs',line:7,issue:'缺少恢复'}]})
const pull=[[report,sample('q2','question','选哪个？')],[sample('long','report','测'.repeat(3000),{outcome:'failed'})],Array.from({length:45},(_,i)=>sample(String(i),'report','x'.repeat(300),{brief:'🚀'.repeat(130),findingCounts:[{count:2,label:'P1'}]}))]
const models=[{id:'a-pro',label:'Agent Pro',efforts:['low','high']},{id:'a-pro-tiny',label:'Agent Tiny'},{id:'b1',label:'蓝鲸'}]
const summaries=[{brief:'一\n二\n三\n四\n五'},{body:'# 标题\n已更新。\n- a\n- b\n- c\n- d'},{body:'结论：应修复\n- [P2] 说明\n- [P1] 说明\n- [P1] 说明',isReview:true},{body:'',isReview:true,outcome:'failed'},{body:'审查\n已完成检查。',isReview:true,findings:[{severity:'critical'},{severity:'高'}]},{body:'',outcome:'failed'}]
const dir='nex-shots-0123456789ab'
const picture=entries=>'completed\n```nex-shots\n'+JSON.stringify(entries)+'\n```'
const old=[{name:'home',before:{id:'old'},after:{id:'initial'},at:10}]
const taken=[{name:'home',before:{id:'later'},after:{id:'revised'},at:30}]
const images={old,new:taken,merged:lib.mergeShots(old,taken),cases:[
 picture([{name:'   home ',before:'/tmp/'+dir+'/a.png',after:'/tmp/'+dir+'/b.png'}]),
 picture([{name:'other',after:'/tmp/untrusted/abc.jpg'}]),
 picture([{after:'C:/Temp/'+dir+'/a.webp'},{after:'/etc/../'+dir+'/c.jpg'}]),
].map(text=>({text,expected:lib.splitShots(text,dir)}))}
const statuses=['cancelled','accepted','reviewing','needs_user','running'].flatMap(status=>['end','interrupted','error'].flatMap(reason=>[true,false].map(waiting=>({status,reason,waiting,expected:lib.leadStatus(status,reason,waiting)}))))
const samples=[{files:2,added:5,removed:1,committed:{files:1,added:10,removed:15}},{files:1,added:3,removed:1}]
const row={id:'d',status:'reviewing',result_reason:'end',result_at:50,created_at:10,sent_at:30,updated_at:50,rework_count:1,relay_json:JSON.stringify([{round:1,at:30,previous:20,reason:'error'}])}
const progress=lib.dispatchRelay({}, {}, row, [],{engine:'pi',status:'reported'},new Map())
const changes=lib.totalChanges(new Map(samples.map((changes,i)=>[i,{changes}])))
const device={accountApi:true,accounts:[{id:'private',name:'no',engine:'pi'},{id:'public',name:'private',engine:'pi',team:true},{id:'one',name:'same',engine:'pi',isDefault:true},{id:'two',name:'same',engine:'pi',team:true}]}
const accounts=['private','public','missing','SAME','no','  ','old'].map(name=>{const d={...device,accountApi:name!=='old'},result=new lib.Accounts(d).selectAccount('device','pi',name);return {name,device:d,expected:result.ok?{ok:true,id:result.account?.id??null}:result}})
const holds=[20000,20001,26000,45000,60000,600000].map(left=>({left,lead:lib.hold(left)??null,bot:lib.botHold(left)??null}))
if (holds.some(entry=>Number.isNaN(entry.bot)||Number.isNaN(entry.lead)))throw new Error('uninitialized legacy hold timeout')
const steer=[29999,30000,30001].flatMap(t=>[true,false].map(hasAnchor=>{const input={hasAnchor,previousEnd:40,since:50,endAt:100,deviceEnd:60,mailCreatedAt:70,sentAt:90,latest:{state:'done'},ts:t+100};return {...input,expected:lib.steer(input)}}))
const data={revision,accounts,holds,steer,relay:{statuses,samples,changes,row,progress},shots:images,pull:pull.map((rows,i)=>({sample:i,expected:lib.formatter.formatPullText('r',rows)})),models,choices:['A-PRO','agent pro','pro tiny','蓝鲸','pro','none'].map(name=>({name,expected:lib.matchHarnessModel({models},name)})),modelList:lib.formatModelList({models}),summaries:summaries.map(input=>({input,expected:lib.buildTeamReportBrief(input)})),script:lib.formatter.teamScriptBlock('  test  ')}
writeFileSync(new URL('legacy.json',import.meta.url),JSON.stringify(data,null,2)+'\n')
