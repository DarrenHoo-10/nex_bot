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
const code=[
 part(team,'function formatModelEntry','interface PlannedLaunchSpec'),
 part(team,'function firstLine','function pendingRequestView'),
 part(shared,'export const TEAM_FINDING_SEVERITY_LABEL','export interface CliTeamFindingCount'),
 part(shared,'const TEAM_HEADER_LINE_RE','export function buildTeamTaskBrief'),
 'const PULL_MAX_BYTES=8192, TEAM_REPORT_HEADER='+sender.match(/const TEAM_REPORT_HEADER = (".*?");/)[1],
 'class Formatter {',
 part(team,'private formatPullText','/** Internal native-lead pull:'),
 part(team,'private teamScriptBlock','private markScriptInjected'),
 'senderLabel(runId,id){return id} decryptText(text){return text} parseJson(text){return JSON.parse(text)} }',
 '({matchHarnessModel,formatModelList,buildTeamReportBrief,formatter:new Formatter()})',
].join('\n').replaceAll('export ','')
const lib=runInNewContext(stripTypeScriptTypes(code),{utf8ByteLength:s=>Buffer.byteLength(s)},{timeout:1000})
const sample=(id,type,body,payload={})=>({id,sender:'pi-1',subject:'验证变更',type,body,payload_json:JSON.stringify(payload)})
const report=sample('r1','report','已检查。',{brief:'发现一项',outcome:'succeeded',files:['a.rs'],findings:[{severity:'p1',file:'a.rs',line:7,issue:'缺少恢复'}]})
const pull=[[report,sample('q2','question','选哪个？')],[sample('long','report','测'.repeat(3000),{outcome:'failed'})],Array.from({length:45},(_,i)=>sample(String(i),'report','x'.repeat(300),{brief:'🚀'.repeat(130),findingCounts:[{count:2,label:'P1'}]}))]
const models=[{id:'a-pro',label:'Agent Pro',efforts:['low','high']},{id:'a-pro-tiny',label:'Agent Tiny'},{id:'b1',label:'蓝鲸'}]
const summaries=[{brief:'一\n二\n三\n四\n五'},{body:'# 标题\n已更新。\n- a\n- b\n- c\n- d'},{body:'结论：应修复\n- [P2] 说明\n- [P1] 说明\n- [P1] 说明',isReview:true},{body:'',isReview:true,outcome:'failed'},{body:'审查\n已完成检查。',isReview:true,findings:[{severity:'critical'},{severity:'高'}]},{body:'',outcome:'failed'}]
const data={revision,pull:pull.map((rows,i)=>({sample:i,expected:lib.formatter.formatPullText('r',rows)})),models,choices:['A-PRO','agent pro','pro tiny','蓝鲸','pro','none'].map(name=>({name,expected:lib.matchHarnessModel({models},name)})),modelList:lib.formatModelList({models}),summaries:summaries.map(input=>({input,expected:lib.buildTeamReportBrief(input)})),script:lib.formatter.teamScriptBlock('  test  ')}
writeFileSync(new URL('legacy.json',import.meta.url),JSON.stringify(data,null,2)+'\n')
