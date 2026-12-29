import https from 'node:https';
import http from 'node:http';
import {closeSync,constants,existsSync,fstatSync,openSync,readFileSync as read,realpathSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {isIP} from 'node:net';
import {fileURLToPath,pathToFileURL} from 'node:url';

const host='bot.nexorai.com.cn', origin='https://'+host;
const LEGACY_PORT=18901;
const MAX_BODY_BYTES=65536;
const utf8=new TextDecoder('utf-8',{fatal:true});
const sha256=s=>createHash('sha256').update(s).digest('hex');

const SLOT_RE=/^(?:000[1-9]|00[1-9][0-9]|0[1-9][0-9]{2})$/;
const SHA256_RE=/^[a-f0-9]{64}$/;
const MARKER_N1_RE=/^nxc1_[a-zA-Z0-9_-]{43}$/;
const MARKER_N2_RE=/^nxc2_([0-9]{4})_[a-zA-Z0-9_-]{43}$/;
const BEARER_RE=/^Bearer (?:nbext_)?(?:nxc1_[a-zA-Z0-9_-]{43}|nxc2_([0-9]{4})_[a-zA-Z0-9_-]{43})$/;
const SIGNAL_RE=/^nbsig_(?:nxc1_[a-zA-Z0-9_-]{43}|nxc2_([0-9]{4})_[a-zA-Z0-9_-]{43})$/;
const FEISHU_N1_RE=/^\/feishu\/s\/nxc1_[a-zA-Z0-9_-]{22}$/;
const FEISHU_N2_RE=/^\/feishu\/s\/nxc2_([0-9]{4})_[a-zA-Z0-9_-]{22}$/;
const SITE_N1_RE=/^\/api\/cli-agents\/site\/nxc1_[a-zA-Z0-9_-]{43}\//;
const SITE_N2_RE=/^\/api\/cli-agents\/site\/nxc2_([0-9]{4})_[a-zA-Z0-9_-]{43}\//;
const CLI_IMAGE_RE=/^\/api\/cli-agents\/images\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const TICKET_N1_RE=/^0[1-9][0-9]{12}\.[0-9a-f]{64}$/;
const TICKET_N2_RE=/^02([0-9]{4})[1-9][0-9]{12}\.[0-9a-f]{64}$/;
const HOOK_N1_RE=/^\/hooks\/github\/[0-9a-f]{8}-[0-9a-f]{4}-8[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const HOOK_N2_RE=/^\/hooks\/github\/[0-9a-f]{8}-[0-9a-f]{4}-b([0-9]{3})-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const CLAIM_N1_RE=/^NXC1-?[A-Z2-9-]{12,14}$/i;
const CLAIM_N2_RE=/^NXC2-?([0-9]{4})-?[A-Z2-9-]{12,14}$/i;
const PAIR_N1_RE=/^NXC1-?[A-Z2-9-]{8,9}$/i;
const PAIR_N2_RE=/^NXC2-?([0-9]{4})-?[A-Z2-9-]{8,9}$/i;
const NUM_RE=/-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/y;

const registerPaths=new Set(['/api/auth/email/continue','/api/auth/register/code','/api/auth/register']);
const bodyPaths=new Set([...registerPaths,'/api/auth/start','/api/auth/respond','/api/auth/poll','/api/session','/api/devices/claim','/api/ext/v1/pair']);
const ALLOWED_HEADERS=['accept','accept-language','content-type','content-length','content-encoding','range','if-none-match','if-modified-since','last-event-id','user-agent','origin','sec-fetch-site','sec-fetch-mode','sec-fetch-dest','x-csrf-token','x-request-id','x-github-delivery','x-github-event','x-hub-signature-256','x-github-hook-id'];
const HOP_BY_HOP=['transfer-encoding','connection','keep-alive','upgrade','proxy-authenticate','proxy-authorization','trailer','te'];

export function slotPort(slot){
  if(!SLOT_RE.test(slot)) throw Error('invalid slot');
  return 20000+5*Number(slot)+1;
}

export function parseStrictJson(text,{flatObjectOnly=false}={}){
  if(typeof text!=='string') throw new SyntaxError('expected string');
  const len=text.length;let i=0;
  function skipWs(){while(i<len){const c=text.charCodeAt(i);if(c===0x20||c===0x09||c===0x0a||c===0x0d)i++;else break}}
  function parseString(){
    if(text.charCodeAt(i)!==0x22) throw new SyntaxError('expected string');
    i++;let out='';
    while(i<len){
      const c=text.charCodeAt(i);
      if(c===0x22){i++;return out}
      if(c<0x20) throw new SyntaxError('control character in string');
      if(c===0x5c){
        i++;if(i>=len) throw new SyntaxError('unterminated escape');
        const esc=text[i++];
        switch(esc){
          case '"':case '\\':case '/':out+=esc;break;
          case 'b':out+='\b';break;
          case 'f':out+='\f';break;
          case 'n':out+='\n';break;
          case 'r':out+='\r';break;
          case 't':out+='\t';break;
          case 'u':{
            const hex=text.slice(i,i+4);
            if(!/^[0-9a-fA-F]{4}$/.test(hex)) throw new SyntaxError('invalid unicode escape');
            out+=String.fromCharCode(parseInt(hex,16));i+=4;break;
          }
          default:throw new SyntaxError('invalid escape');
        }
      }else{out+=text[i++]}
    }
    throw new SyntaxError('unterminated string');
  }
  function parseNumber(){
    NUM_RE.lastIndex=i;
    const m=NUM_RE.exec(text);
    if(!m) throw new SyntaxError('invalid number');
    i=NUM_RE.lastIndex;
    return Number(m[0]);
  }
  function parseArray(depth){
    if(depth>8) throw new SyntaxError('max depth exceeded');
    i++;skipWs();const arr=[];
    if(i<len&&text.charCodeAt(i)===0x5d){i++;return arr}
    while(true){
      arr.push(parseValue(depth+1,false));
      skipWs();
      if(i<len&&text.charCodeAt(i)===0x5d){i++;return arr}
      if(i>=len||text.charCodeAt(i)!==0x2c) throw new SyntaxError('expected comma or ]');
      i++;skipWs();
    }
  }
  function parseObject(depth,flat){
    if(depth>8) throw new SyntaxError('max depth exceeded');
    i++;skipWs();const obj=Object.create(null);
    if(i<len&&text.charCodeAt(i)===0x7d){i++;return obj}
    while(true){
      if(i>=len||text.charCodeAt(i)!==0x22) throw new SyntaxError('expected key');
      const key=parseString();
      if(Object.prototype.hasOwnProperty.call(obj,key)) throw new SyntaxError('duplicate key');
      skipWs();
      if(i>=len||text.charCodeAt(i)!==0x3a) throw new SyntaxError('expected colon');
      i++;skipWs();
      if(flat&&(text[i]==='{'||text[i]==='[')) throw new SyntaxError('nested value forbidden');
      obj[key]=parseValue(depth+1,false);
      skipWs();
      if(i<len&&text.charCodeAt(i)===0x7d){i++;return obj}
      if(i>=len||text.charCodeAt(i)!==0x2c) throw new SyntaxError('expected comma or }');
      i++;skipWs();
    }
  }
  function parseValue(depth,flat){
    skipWs();if(i>=len) throw new SyntaxError('unexpected end');
    const ch=text[i];
    if(ch==='{') return parseObject(depth,flat);
    if(flat) throw new SyntaxError('expected flat object');
    if(ch==='[') return parseArray(depth);
    if(ch==='"') return parseString();
    if(ch==='t'&&text.startsWith('true',i)){i+=4;return true}
    if(ch==='f'&&text.startsWith('false',i)){i+=5;return false}
    if(ch==='n'&&text.startsWith('null',i)){i+=4;return null}
    return parseNumber();
  }
  const value=parseValue(0,flatObjectOnly);
  skipWs();
  if(i!==len) throw new SyntaxError('trailing characters');
  return value;
}

export function loadSignupRoutes(rawText,expected,portFn=slotPort,legacyPort=LEGACY_PORT){
  const emailToSlot=new Map(),slotToPort=new Map();
  if(rawText===null||rawText===undefined) return {emailToSlot,slotToPort};
  const doc=parseStrictJson(rawText,{flatObjectOnly:false});
  if(!doc||typeof doc!=='object'||Array.isArray(doc)) throw Error('invalid signup routes');
  const topKeys=Object.keys(doc);
  if(topKeys.some(k=>k!=='version'&&k!=='routes')||doc.version!==1||!Array.isArray(doc.routes)||doc.routes.length>999) throw Error('invalid signup routes');
  for(const entry of doc.routes){
    if(!entry||typeof entry!=='object'||Array.isArray(entry)) throw Error('invalid signup route entry');
    const keys=Object.keys(entry);
    if(keys.length!==2||!('slot' in entry)||!('emailSha256' in entry)) throw Error('invalid signup route entry');
    const {slot,emailSha256}=entry;
    if(typeof slot!=='string'||!SLOT_RE.test(slot)) throw Error('invalid signup slot');
    if(typeof emailSha256!=='string'||!SHA256_RE.test(emailSha256)) throw Error('invalid signup email digest');
    if(emailSha256===expected) throw Error('signup email overlaps legacy account');
    if(slotToPort.has(slot)||emailToSlot.has(emailSha256)) throw Error('duplicate signup route');
    const port=portFn(slot);
    if(!Number.isInteger(port)||port<=0||port>65535||port===legacyPort) throw Error('invalid signup slot port');
    slotToPort.set(slot,port);
    emailToSlot.set(emailSha256,slot);
  }
  return {emailToSlot,slotToPort};
}

function normalizeCnPhone(value){
  if(typeof value!=='string') return null;
  const trimmed=value.trim();
  if(!/^\+?[0-9][0-9 ()-]{5,30}$/.test(trimmed)) return null;
  const raw=trimmed.replace(/[\s()-]/g,'');
  if(/^(?:\+|00)(?!86)/.test(raw)) return null;
  const m=raw.match(/^(?:\+86|0086|86)?(1[3-9][0-9]{9})$/);
  return m?'+86'+m[1]:null;
}

export function createRouter({expected,expectedPhone=null,signupRoutesText=null,legacyPort=LEGACY_PORT,portFn=slotPort}){
  if(typeof expected!=='string'||!SHA256_RE.test(expected)) throw Error('invalid account selection');
  if(expectedPhone!==null&&(typeof expectedPhone!=='string'||!SHA256_RE.test(expectedPhone))) throw Error('invalid phone selection');
  const {emailToSlot,slotToPort}=loadSignupRoutes(signupRoutesText,expected,portFn,legacyPort);
  const LEGACY_TARGET=Object.freeze({port:legacyPort,slot:null});

  function resolveSlot(slot){
    const port=slotToPort.get(slot);
    return port!==undefined?{port,slot}:null;
  }
  function resolveMarker(token){
    if(typeof token!=='string') return null;
    if(MARKER_N1_RE.test(token)) return LEGACY_TARGET;
    const m=token.match(MARKER_N2_RE);
    return m?resolveSlot(m[1]):null;
  }
  function resolveBearer(auth){
    if(typeof auth!=='string') return null;
    const m=auth.match(BEARER_RE);
    if(!m) return null;
    return m[1]!==undefined?resolveSlot(m[1]):LEGACY_TARGET;
  }
  function resolveSignalKey(key){
    if(typeof key!=='string') return null;
    const m=key.match(SIGNAL_RE);
    if(!m) return null;
    return m[1]!==undefined?resolveSlot(m[1]):LEGACY_TARGET;
  }
  function resolveSignupEmail(value){
    if(typeof value!=='string') return null;
    const norm=value.trim().toLowerCase();
    if(!norm||norm.length>254) return null;
    const slot=emailToSlot.get(sha256(norm));
    return slot!==undefined?resolveSlot(slot):null;
  }
  function resolvePairCode(path,code){
    if(typeof code!=='string') return null;
    const trimmed=code.trim();
    if(path==='/api/devices/claim'){
      if(CLAIM_N1_RE.test(trimmed)) return LEGACY_TARGET;
      const m=trimmed.match(CLAIM_N2_RE);
      return m?resolveSlot(m[1]):null;
    }
    if(PAIR_N1_RE.test(trimmed)) return LEGACY_TARGET;
    const m=trimmed.match(PAIR_N2_RE);
    return m?resolveSlot(m[1]):null;
  }
  function resolveBodyTarget(path,data){
    if(!data||Array.isArray(data)||typeof data!=='object') return null;
    if(registerPaths.has(path)) return resolveSignupEmail(data.email);
    switch(path){
      case '/api/auth/start':{
        if(typeof data.account!=='string') return null;
        if(data.method===undefined||data.method===null||data.method===''||data.method==='password'){
          const norm=data.account.trim().toLowerCase();
          if(!norm||norm.length>254) return null;
          const digest=sha256(norm);
          if(digest===expected) return LEGACY_TARGET;
          const slot=emailToSlot.get(digest);
          return slot!==undefined?resolveSlot(slot):null;
        }
        if(data.method==='sms'&&expectedPhone!==null){
          const phone=normalizeCnPhone(data.account);
          return phone!==null&&sha256(phone)===expectedPhone?LEGACY_TARGET:null;
        }
        return null;
      }
      case '/api/auth/respond':
        return resolveMarker(data.bindingToken);
      case '/api/auth/poll':
        if(typeof data.transactionId!=='string'||data.transactionId.trim().length===0||data.transactionId.length>100) return null;
        return resolveMarker(data.bindingToken);
      case '/api/session':
        return resolveMarker(data.token);
      case '/api/devices/claim':
      case '/api/ext/v1/pair':
        return resolvePairCode(path,data.code);
      default:
        return null;
    }
  }
  function resolveFeishu(path){
    if(FEISHU_N1_RE.test(path)) return LEGACY_TARGET;
    const m=path.match(FEISHU_N2_RE);
    return m?resolveSlot(m[1]):null;
  }
  function resolveSite(path){
    if(SITE_N1_RE.test(path)) return LEGACY_TARGET;
    const m=path.match(SITE_N2_RE);
    return m?resolveSlot(m[1]):null;
  }
  function resolveTicket(ticket){
    if(TICKET_N1_RE.test(ticket)) return LEGACY_TARGET;
    const m=ticket.match(TICKET_N2_RE);
    return m?resolveSlot(m[1]):null;
  }
  function resolveHook(path){
    if(HOOK_N1_RE.test(path)) return LEGACY_TARGET;
    const m=path.match(HOOK_N2_RE);
    return m?resolveSlot('0'+m[1]):null;
  }

  return async function route(req,res,head){
    const h=req.headers,ws=head!==undefined,url=req.url,path=url.split('?')[0];
    function deny(code=403,extra){if(res.destroyed)return;if(ws||res.headersSent)return res.destroy();res.writeHead(code,{'cache-control':'no-store',...extra});res.end()}
    const ip=h['x-real-ip'];
    if(!req.socket.authorized||h.host!==host||h['x-forwarded-proto']!=='https'||!isIP(ip)||ip.startsWith('127.')||ip==='::1'||ip.toLowerCase().startsWith('::ffff:127.')) return deny();
    if(!['GET','HEAD','POST','PUT','PATCH','DELETE'].includes(req.method)||path.includes('\\')||path.includes('//')||/(?:%2e|%2f|%5c|(?:^|\/)\.{1,2}(?:$|\/))/i.test(path)) return deny();
    const readMethod=req.method==='GET'||req.method==='HEAD';
    const body=bodyPaths.has(path);
    const authCallback=path==='/api/auth/callback';
    const callback=/^\/api\/connectors\/oauth\/(google|github)\/callback$/.test(path)||authCallback;
    const hook=HOOK_N1_RE.test(path)||HOOK_N2_RE.test(path);
    const signal=path==='/api/ext/v1/signal';
    const scan=FEISHU_N1_RE.test(path)||FEISHU_N2_RE.test(path);
    const site=SITE_N1_RE.test(path)||SITE_N2_RE.test(path);
    const imageTickets=CLI_IMAGE_RE.test(path)?new URL(url,origin).searchParams.getAll('ticket'):[];
    const imageCap=imageTickets.length>0;
    const ping=path==='/health';
    const allowOpaqueOrigin=site&&!ws&&readMethod&&h.origin==='null';
    if(h.origin!==undefined&&h.origin!==origin&&!allowOpaqueOrigin) return deny();

    let raw,target=null;
    if(body){
      if(ws||req.method!=='POST'||h['content-encoding']) return deny();
      const declared=h['content-length']!==undefined?Number(h['content-length']):NaN;
      if(Number.isFinite(declared)&&declared>MAX_BODY_BYTES) return deny(413);
      const chunks=[];let n=0;
      for await(const part of req){if((n+=part.length)>MAX_BODY_BYTES) return deny(413);chunks.push(part)}
      raw=Buffer.concat(chunks);
      let parsed;
      try{parsed=parseStrictJson(utf8.decode(raw),{flatObjectOnly:true})}catch{return deny(400)}
      target=resolveBodyTarget(path,parsed);
      if(!target) return deny();
    }else if(callback){
      const params=new URL(url,origin).searchParams,states=params.getAll('state');
      if(ws||req.method!=='GET'||states.length!==1||(authCallback&&params.has('binding'))) return deny(400);
      if(!MARKER_N1_RE.test(states[0])&&!MARKER_N2_RE.test(states[0])) return deny(400);
      target=resolveMarker(states[0]);
      if(!target) return deny();
    }else if(hook){
      if(ws||req.method!=='POST'||!/^sha256=[a-f0-9]{64}$/i.test(h['x-hub-signature-256']||'')) return deny(401);
      target=resolveHook(path);
      if(!target) return deny();
    }else if(signal){
      if(ws||req.method!=='GET') return deny();
      target=resolveSignalKey(h['x-nexbot-signal-key']);
      if(!target) return deny();
    }else if(scan){
      if(ws) return deny();
      if(!readMethod) return deny(405,{allow:'GET, HEAD'});
      target=resolveFeishu(path);
      if(!target) return deny();
    }else if(site){
      if(ws) return deny();
      if(!readMethod) return deny(405,{allow:'GET, HEAD'});
      target=resolveSite(path);
      if(!target) return deny();
    }else if(path.startsWith('/api/cli-agents/site/')){
      return deny();
    }else if(imageCap){
      if(ws) return deny();
      if(!readMethod) return deny(405,{allow:'GET, HEAD'});
      if(imageTickets.length!==1||(!TICKET_N1_RE.test(imageTickets[0])&&!TICKET_N2_RE.test(imageTickets[0]))) return deny(400);
      target=resolveTicket(imageTickets[0]);
      if(!target) return deny();
    }else if(ping){
      if(ws||req.method!=='GET') return deny();
      target=LEGACY_TARGET;
    }else if(!path.startsWith('/api/')&&path!=='/dcp/v1/connect'){
      return deny();
    }

    if(/^\/api\/(?:internal|admin|local|bootstrap|initialize|desktop|control)(?:\/|$)/i.test(path)) return deny();
    if(ws&&(req.method!=='GET'||h.upgrade?.toLowerCase()!=='websocket')) return deny();

    const headers={host,'x-real-ip':ip,'x-forwarded-proto':'https'};
    for(const k of ALLOWED_HEADERS) if(h[k]!==undefined) headers[k]=h[k];
    if(signal&&h['x-nexbot-signal-key']!==undefined) headers['x-nexbot-signal-key']=h['x-nexbot-signal-key'];
    if(!(body||callback||hook||signal||ping||scan||site||imageCap)){
      if(h.authorization!==undefined){
        target=resolveBearer(h.authorization);
        if(!target) return deny();
        headers.authorization=h.authorization;
      }else if(h.cookie){
        const cookies=h.cookie.split(';').map(s=>s.trim()).filter(s=>s.startsWith('nex='));
        if(cookies.length!==1) return deny();
        target=resolveMarker(cookies[0].slice(4));
        if(!target) return deny();
        headers.cookie=cookies[0];
      }else{
        return deny();
      }
    }
    if(!target) return deny();
    if(raw) headers['content-length']=String(raw.length);
    if(ws){headers.connection='Upgrade';headers.upgrade='websocket';for(const k of ['sec-websocket-key','sec-websocket-version','sec-websocket-protocol']) if(h[k]) headers[k]=h[k]}

    const allowedSetCookie=target.slot===null
      ?/^nex=(?:nxc1_[a-zA-Z0-9_-]{43})?;/
      :new RegExp(`^nex=(?:nxc2_${target.slot}_[a-zA-Z0-9_-]{43})?;`);

    const out=http.request({host:'127.0.0.1',port:target.port,path:url,method:req.method,headers,agent:false});
    out.on('error',()=>deny(502));res.on('error',()=>out.destroy());res.on('close',()=>out.destroy());req.on('aborted',()=>out.destroy());
    out.on('upgrade',(up,sock,rest)=>{
      if(!ws||up.statusCode!==101){sock.destroy();return res.destroy()}
      let response='HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n';
      for(const key of ['sec-websocket-accept','sec-websocket-protocol']) if(up.headers[key]) response+=`${key}: ${up.headers[key]}\r\n`;
      res.write(response+'\r\n');if(rest.length) res.write(rest);if(head.length) sock.write(head);
      sock.on('error',()=>res.destroy());sock.on('close',()=>res.destroy());res.on('close',()=>sock.destroy());sock.pipe(res).pipe(sock);
    });
    out.on('response',up=>{
      if(ws){up.resume();return deny()}
      const reply={...up.headers,'x-nexbot-core':'rust-canary','cache-control':'private, no-store'};
      for(const k of HOP_BY_HOP) delete reply[k];
      if(reply['set-cookie']?.some(c=>!allowedSetCookie.test(c))){up.destroy();return deny(502)}
      res.writeHead(up.statusCode,reply);up.on('error',()=>res.destroy());up.pipe(res);
    });
    if(raw||ws) out.end(raw);else req.pipe(out);
  };
}

function readSignupRoutes(){
  let fd;
  try{
    fd=openSync('signup-routes.json',constants.O_RDONLY|constants.O_NOFOLLOW|constants.O_NONBLOCK);
  }catch(error){
    if(error.code==='ENOENT') return null;
    throw error;
  }
  try{
    const info=fstatSync(fd);
    if(!info.isFile()||info.uid!==process.getuid()||(info.mode&0o077)!==0||info.size>256*1024) throw Error('unsafe signup routes');
    return utf8.decode(read(fd));
  }finally{closeSync(fd)}
}

function startServer(){
  const expected=read('account.sha256','ascii');
  const expectedPhone=existsSync('phone.sha256')?read('phone.sha256','ascii').trim():null;
  const signupRoutesText=readSignupRoutes();
  const tls={key:read('mac.key'),cert:read('mac.crt'),ca:read('seoul.crt'),requestCert:true,rejectUnauthorized:true,minVersion:'TLSv1.3'};
  const route=createRouter({expected,expectedPhone,signupRoutesText});
  const dispatch=(...args)=>route(...args).catch(()=>args[1].destroy());
  const server=https.createServer(tls,dispatch);
  server.on('upgrade',dispatch);
  server.maxConnections=256;
  server.listen(18906,'127.0.0.1');
}

export async function runFixture(){
  const assert=(cond,msg)=>{if(!cond) throw new Error('fixture assertion failed: '+msg)};
  assert(slotPort('0001')===20006,'slot 0001 port');
  assert(slotPort('0002')===20011,'slot 0002 port');
  assert(slotPort('0999')===24996,'slot 0999 port');

  const legacyEmail='account+tag@example.invalid';
  const expected=sha256(legacyEmail);
  const expectedPhone=sha256('+8613800000000');
  const s1Email='new.user+1@example.invalid';
  const s2Email='second@example.invalid';
  const s1Hash=sha256(s1Email),s2Hash=sha256(s2Email);

  for(const bad of [
    '{"version":2,"routes":[]}',
    `{"version":1,"routes":[{"slot":"0000","emailSha256":"${s1Hash}"}]}`,
    `{"version":1,"routes":[{"slot":"1000","emailSha256":"${s1Hash}"}]}`,
    `{"version":1,"routes":[{"slot":"0001","emailSha256":"${expected}"}]}`,
    `{"version":1,"routes":[{"slot":"0001","emailSha256":"${s1Hash}"},{"slot":"0001","emailSha256":"${s2Hash}"}]}`,
    `{"version":1,"routes":[{"slot":"0001","emailSha256":"${s1Hash}"},{"slot":"0002","emailSha256":"${s1Hash}"}]}`,
    `{"version":1,"routes":[{"slot":"0001","emailSha256":"${s1Hash}"}],"routes":[]}`
  ]){
    let failed=false;
    try{loadSignupRoutes(bad,expected)}catch{failed=true}
    assert(failed,'bad manifest rejected: '+bad);
  }

  function makeBackend(name){
    let nextCookie=null;
    const srv=http.createServer((req,res)=>{
      const chunks=[];
      req.on('data',c=>chunks.push(c));
      req.on('end',()=>{
        const hdrs={'content-type':'application/json'};
        if(nextCookie!==null){hdrs['set-cookie']=[nextCookie];nextCookie=null}
        res.writeHead(200,hdrs);
        res.end(JSON.stringify({
          backend:name,method:req.method,url:req.url,
          body:Buffer.concat(chunks).toString('utf8'),
          cookie:req.headers.cookie||null,
          auth:req.headers.authorization||null,
          signal:req.headers['x-nexbot-signal-key']||null
        }));
      });
    });
    srv.on('upgrade',(req,sock)=>{
      sock.write('HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: '+name+'\r\n\r\n');
      sock.end();
    });
    return {srv,setCookie:c=>{nextCookie=c}};
  }

  const backends={legacy:makeBackend('legacy'),s0001:makeBackend('0001'),s0002:makeBackend('0002')};
  for(const b of Object.values(backends)) await new Promise(r=>b.srv.listen(0,'127.0.0.1',r));
  const ports={legacy:backends.legacy.srv.address().port,'0001':backends.s0001.srv.address().port,'0002':backends.s0002.srv.address().port};

  async function withGate(signupRoutesText,fn){
    const route=createRouter({expected,expectedPhone,signupRoutesText,legacyPort:ports.legacy,portFn:s=>ports[s]});
    const gate=http.createServer((req,res)=>{req.socket.authorized=req.headers['x-test-unauth']!=='1';route(req,res).catch(()=>res.destroy())});
    gate.on('upgrade',(req,sock,head)=>{req.socket.authorized=req.headers['x-test-unauth']!=='1';route(req,sock,head).catch(()=>sock.destroy())});
    await new Promise(r=>gate.listen(0,'127.0.0.1',r));
    const gatePort=gate.address().port;
    const req=(method,path,{body=null,headers={}}={})=>new Promise((resolve,reject)=>{
      const raw=body===null?null:(typeof body==='string'?Buffer.from(body,'utf8'):Buffer.from(JSON.stringify(body),'utf8'));
      const h={host,'x-real-ip':'203.0.113.10','x-forwarded-proto':'https',...headers};
      if(raw!==null) h['content-type']=h['content-type']||'application/json';
      const r=http.request({host:'127.0.0.1',port:gatePort,method,path,headers:h},res=>{
        const cs=[];res.on('data',c=>cs.push(c));
        res.on('end',()=>resolve({status:res.statusCode,headers:res.headers,body:Buffer.concat(cs).toString('utf8')}));
      });
      r.on('error',reject);
      if(raw!==null) r.end(raw);else r.end();
    });
    const wsReq=(path,headers={})=>new Promise(resolve=>{
      const r=http.request({host:'127.0.0.1',port:gatePort,method:'GET',path,headers:{host,'x-real-ip':'203.0.113.10','x-forwarded-proto':'https',connection:'Upgrade',upgrade:'websocket','sec-websocket-key':'dGhlIHNhbXBsZSBub25jZQ==','sec-websocket-version':'13',...headers}});
      r.on('upgrade',(res,sock)=>{sock.destroy();resolve({upgraded:true,accept:res.headers['sec-websocket-accept']})});
      r.on('response',res=>{res.resume();resolve({upgraded:false,status:res.statusCode})});
      r.on('error',()=>resolve({upgraded:false,status:0}));
      r.end();
    });
    try{await fn(req,wsReq)}finally{gate.close()}
  }

  const m1='nxc1_'+'a'.repeat(43),m2_1='nxc2_0001_'+'b'.repeat(43),m2_2='nxc2_0002_'+'c'.repeat(43),m2_bad='nxc2_0099_'+'d'.repeat(43);
  const img='12345678-abcd-4123-9521-123456789abc';
  const t1='01799999999999.'+'a'.repeat(64),t2_1='0200011799999999999.'+'b'.repeat(64),t2_bad='0200991799999999999.'+'c'.repeat(64);
  const sig={'x-hub-signature-256':'sha256='+'0'.repeat(64)};

  try{
    // 1. Default OFF (no signup-routes.json)
    await withGate(null,async(req)=>{
      let r=await req('POST','/api/auth/start',{body:{account:legacyEmail}});
      assert(r.status===200&&JSON.parse(r.body).backend==='legacy','off legacy start');
      r=await req('POST','/api/auth/email/continue',{body:{email:s1Email}});
      assert(r.status===403,'off register blocked');
      r=await req('GET','/api/state',{headers:{cookie:'nex='+m2_1}});
      assert(r.status===403,'off nxc2 blocked');
      r=await req('GET','/health');
      assert(r.status===200&&JSON.parse(r.body).backend==='legacy','off health');
    });

    // 2. Signup ON (slots 0001 and 0002)
    const manifest=JSON.stringify({version:1,routes:[{slot:'0001',emailSha256:s1Hash},{slot:'0002',emailSha256:s2Hash}]});
    await withGate(manifest,async(req,wsReq)=>{
      for(const p of registerPaths){
        let r=await req('POST',p,{body:{email:' '+s1Email.toUpperCase()+' '}});
        assert(r.status===200&&JSON.parse(r.body).backend==='0001',p+' -> 0001');
        r=await req('POST',p,{body:{email:s2Email}});
        assert(r.status===200&&JSON.parse(r.body).backend==='0002',p+' -> 0002');
        r=await req('POST',p,{body:{email:legacyEmail}});
        assert(r.status===403,p+' rejects legacy email');
        r=await req('POST',p,{body:`{"email":"other@example.invalid","email":"${s1Email}"}`});
        assert(r.status===400,p+' rejects duplicate key');
        r=await req('POST',p,{body:`{"\\u0065mail":"other@example.invalid","email":"${s1Email}"}`});
        assert(r.status===400,p+' rejects escaped duplicate key');
        r=await req('POST',p,{body:{email:s1Email,nested:{a:1}}});
        assert(r.status===400,p+' rejects nested object');
      }
      let r=await req('POST','/api/auth/start',{body:{account:s1Email,method:'password'}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0001','start password 0001');
      r=await req('POST','/api/auth/start',{body:{account:s1Email,method:'sms'}});
      assert(r.status===403,'start sms blocked for signup');
      r=await req('POST','/api/auth/start',{body:{account:'+86 138 0000 0000',method:'sms'}});
      assert(r.status===200&&JSON.parse(r.body).backend==='legacy','start sms legacy');
      r=await req('POST','/api/auth/start',{body:`{"account":"${s1Email}","pad":"${'x'.repeat(70000)}"}`});
      assert(r.status===413,'oversized rejected 413');

      r=await req('POST','/api/auth/respond',{body:{bindingToken:m2_1}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0001','respond 0001');
      r=await req('POST','/api/auth/respond',{body:{bindingToken:m2_bad}});
      assert(r.status===403,'respond unallocated 403');
      r=await req('POST','/api/auth/poll',{body:{transactionId:'tx1',bindingToken:m2_2}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0002','poll 0002');
      r=await req('POST','/api/session',{body:{token:m2_1}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0001','session 0001');
      r=await req('POST','/api/devices/claim',{body:{code:'nxc2-0001-2345-6789-abcd'}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0001','claim 0001');
      r=await req('POST','/api/devices/claim',{body:{code:'NXC2-0099-2345-6789-ABCD'}});
      assert(r.status===403,'claim unallocated 403');
      r=await req('POST','/api/ext/v1/pair',{body:{code:'NXC2-0002-2345-6789'}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0002','pair 0002');

      r=await req('GET','/api/auth/callback?state='+m2_1+'&code=ok');
      assert(r.status===200&&JSON.parse(r.body).backend==='0001','auth cb 0001');
      r=await req('GET','/api/auth/callback?binding=1&state='+m2_1);
      assert(r.status===400,'auth cb binding 400');
      r=await req('GET','/api/connectors/oauth/google/callback?state='+m2_2);
      assert(r.status===200&&JSON.parse(r.body).backend==='0002','oauth cb 0002');
      r=await req('GET','/api/connectors/oauth/github/callback?state='+m2_bad);
      assert(r.status===403,'oauth cb unallocated 403');

      r=await req('GET','/api/ext/v1/signal',{headers:{'x-nexbot-signal-key':'nbsig_'+m2_1,cookie:'nex='+m1,authorization:'Bearer '+m1}});
      const sigJson=JSON.parse(r.body);
      assert(r.status===200&&sigJson.backend==='0001'&&sigJson.cookie===null&&sigJson.auth===null,'signal 0001 strips cookie/auth');

      r=await req('GET','/feishu/s/nxc2_0001_'+'f'.repeat(22),{headers:{cookie:'nex='+m1}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0001'&&JSON.parse(r.body).cookie===null,'feishu 0001');
      r=await req('POST','/feishu/s/nxc2_0001_'+'f'.repeat(22));
      assert(r.status===405,'feishu POST 405');
      r=await req('GET','/api/cli-agents/site/nxc2_0002_'+'g'.repeat(43)+'/index.html',{headers:{origin:'null',cookie:'nex='+m1}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0002'&&JSON.parse(r.body).cookie===null,'site 0002 opaque origin');
      r=await req('GET','/api/cli-agents/site/other/index.html');
      assert(r.status===403,'unknown site 403');
      r=await req('GET',`/api/cli-agents/images/${img}?ticket=${t2_1}`,{headers:{cookie:'nex='+m1}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0001'&&JSON.parse(r.body).cookie===null,'image ticket 0001');
      r=await req('GET',`/api/cli-agents/images/${img}?ticket=${t2_bad}`);
      assert(r.status===403,'image ticket unallocated 403');
      r=await req('GET',`/api/cli-agents/images/${img}?ticket=${t1}`);
      assert(r.status===200&&JSON.parse(r.body).backend==='legacy','image ticket legacy');
      r=await req('GET',`/api/cli-agents/images/${img}`,{headers:{cookie:'nex='+m2_2}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0002','image cookie 0002');

      r=await req('POST','/hooks/github/12345678-abcd-b001-9521-123456789abc',{body:{},headers:sig});
      assert(r.status===200&&JSON.parse(r.body).backend==='0001','hook 0001');
      r=await req('POST','/hooks/github/12345678-abcd-b099-9521-123456789abc',{body:{},headers:sig});
      assert(r.status===403,'hook unallocated 403');
      r=await req('POST','/hooks/github/12345678-abcd-b000-9521-123456789abc',{body:{},headers:sig});
      assert(r.status===403,'hook 0000 403');

      r=await req('GET','/api/state',{headers:{authorization:'Bearer nbext_'+m2_1}});
      assert(r.status===200&&JSON.parse(r.body).backend==='0001','bearer ext 0001');
      r=await req('GET','/api/state',{headers:{authorization:'Bearer other',cookie:'nex='+m2_1}});
      assert(r.status===403,'bad bearer overrides cookie');
      r=await req('GET','/api/state');
      assert(r.status===403,'no creds rejected');

      let ws=await wsReq('/dcp/v1/connect',{authorization:'Bearer '+m2_1});
      assert(ws.upgraded&&ws.accept==='0001','ws 0001');
      ws=await wsReq('/dcp/v1/connect',{authorization:'Bearer '+m2_bad});
      assert(!ws.upgraded,'ws unallocated rejected');

      backends.s0001.setCookie(`nex=${m2_1}; Path=/; HttpOnly`);
      r=await req('GET','/api/state',{headers:{cookie:'nex='+m2_1}});
      assert(r.status===200,'same-slot set-cookie allowed');
      backends.s0001.setCookie('nex=; Path=/; Max-Age=0');
      r=await req('GET','/api/state',{headers:{cookie:'nex='+m2_1}});
      assert(r.status===200,'clear set-cookie allowed');
      backends.s0001.setCookie(`nex=${m2_2}; Path=/; HttpOnly`);
      r=await req('GET','/api/state',{headers:{cookie:'nex='+m2_1}});
      assert(r.status===502,'cross-slot set-cookie blocked');
      backends.s0001.setCookie(`nex=${m1}; Path=/; HttpOnly`);
      r=await req('GET','/api/state',{headers:{cookie:'nex='+m2_1}});
      assert(r.status===502,'slot->legacy set-cookie blocked');
      backends.legacy.setCookie(`nex=${m2_1}; Path=/; HttpOnly`);
      r=await req('GET','/api/state',{headers:{cookie:'nex='+m1}});
      assert(r.status===502,'legacy->slot set-cookie blocked');

      r=await req('GET','/api/state',{headers:{cookie:'nex='+m2_1,'x-real-ip':'127.0.0.1'}});
      assert(r.status===403,'loopback ip rejected');
      r=await req('GET','/api/state',{headers:{cookie:'nex='+m2_1,origin:'null'}});
      assert(r.status===403,'opaque origin rejected outside site');
      r=await req('GET','/api/internal/ping',{headers:{cookie:'nex='+m2_1}});
      assert(r.status===403,'internal prefix rejected');
      r=await req('GET','/api/state',{headers:{cookie:'nex='+m2_1,'x-test-unauth':'1'}});
      assert(r.status===403,'unauth client cert rejected');
    });
    console.log('isolated gate fixture passed');
  }finally{
    for(const b of Object.values(backends)) b.srv.close();
  }
}

const isEntry=process.argv[1]&&pathToFileURL(realpathSync(process.argv[1])).href===pathToFileURL(realpathSync(fileURLToPath(import.meta.url))).href;
if(isEntry){
  if(process.argv.includes('--fixture')) await runFixture();
  else startServer();
}
