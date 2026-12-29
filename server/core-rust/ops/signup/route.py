"""Generate routing maps from a pinned, offline copy of the base relay configuration."""
import os,hashlib,subprocess as sp,re,time,tempfile,json,socket,threading,http.server,socketserver
from pathlib import Path as P
os.umask(0o077)
if not __debug__:raise RuntimeError('validation requires assertions')
sha=lambda s:hashlib.sha256(s).hexdigest()

def base_location():
 path=P('relay-base.conf')
 raw=path.read_bytes()
 if sha(raw)!=P('relay-base.sha256').read_text('ascii').strip():raise ValueError('base relay configuration mismatch')
 text=raw.decode().rstrip()+chr(10);start=text.rindex('    location / {')
 assert text.endswith('    }\n}\n') and text.count('proxy_pass http://nexbot_mac;')==1
 ordinary=text[start:-2];assert not re.search(r'return |rewrite |if \(',ordinary)
 return ordinary

# Routing hints select a verifier only. A callback must always follow its own transaction, even across browser accounts.
Q=r'\\x22'
S=r'\\s*'
JKEY=r'\\x22[^\\x22\\x5c]*\\x22'
JSTR=r'\\x22[^\\x22\\x5c]*(?:\\x5c.[^\\x22\\x5c]*)*\\x22'
JNUM=r'-?(?:0|[1-9][0-9]*)(?:[.][0-9]+)?(?:[eE][+-]?[0-9]+)?'
JVAL=f'(?:{JSTR}|{JNUM}|true|false|null)'
PWD_METHOD=f'(?:{Q}(?:password)?{Q}|null)'
MAX_SIGNUP_SLOTS=999
# Leave room for JSON field matching in nginx's 4096-byte config token buffer.
EMAIL_PATTERN_BYTES=2048

def _validate_email(value):
 assert isinstance(value,str) and value==value.strip() and 0<len(value)<=254
 assert re.fullmatch(r'[A-Za-z0-9._+-]+@[A-Za-z0-9.-]+',value) and '..' not in value
 local,domain=value.split('@',1)
 assert local and not local.startswith('.') and not local.endswith('.')
 labels=domain.split('.')
 assert len(labels)>=2 and all(lbl and not lbl.startswith('-') and not lbl.endswith('-') for lbl in labels)
 return value.lower()

def _hex_literal(text_ascii):
 return ''.join(r'\\x%02x'%b for b in text_ascii.encode('ascii'))

def _other_pair(forbid):
 ex='|'.join(forbid)
 return f'(?!{Q}(?:{ex}){Q}{S}:){JKEY}{S}:{S}{JVAL}'

def _flat_one(uri_pat,key,val_pat,forbid=()):
 op=_other_pair((key,)+tuple(forbid))
 pair=f'{Q}{key}{Q}{S}:{S}{val_pat}'
 return f'    "~^{uri_pat}:{S}[{{]{S}(?:{op}{S},{S})*{pair}(?:{S},{S}{op})*{S}[}}]{S}$" https://nexbot_canary;\n'

def _flat_two(uri_pat,k1,v1,k2,v2):
 op=_other_pair((k1,k2))
 p1=f'{Q}{k1}{Q}{S}:{S}{v1}'
 p2=f'{Q}{k2}{Q}{S}:{S}{v2}'
 mid=f'(?:{S},{S}{op})*'
 return (
  f'    "~^{uri_pat}:{S}[{{]{S}(?:{op}{S},{S})*{p1}{mid}{S},{S}{p2}{mid}{S}[}}]{S}$" https://nexbot_canary;\n'
  f'    "~^{uri_pat}:{S}[{{]{S}(?:{op}{S},{S})*{p2}{mid}{S},{S}{p1}{mid}{S}[}}]{S}$" https://nexbot_canary;\n'
 )

def _email_patterns(emails):
 pattern=''
 for email in emails:
  literal=_hex_literal(email)
  if pattern and len(pattern)+1+len(literal)>EMAIL_PATTERN_BYTES:
   yield pattern
   pattern=''
  pattern=pattern+'|'+literal if pattern else literal
 if pattern:yield pattern

def _email_rules(uri_pat,key,emails,password_only=False):
 out=''
 for alt in _email_patterns(emails):
  val=f'{Q}{S}(?i:{alt}){S}{Q}'
  if password_only:
   out+=_flat_one(uri_pat,key,val,forbid=('method',))
   out+=_flat_two(uri_pat,key,val,'method',PWD_METHOD)
  else:
   out+=_flat_one(uri_pat,key,val)
 return out

def config(email,phone=None,signup_emails=()):
 primary_email=_validate_email(email)
 assert not isinstance(signup_emails,(str,bytes))
 signup_list=[]
 seen=set()
 for raw in signup_emails:
  norm=_validate_email(raw)
  assert norm!=primary_email and norm not in seen
  seen.add(norm)
  signup_list.append(norm)
 assert len(signup_list)<=MAX_SIGNUP_SLOTS
 signup=bool(signup_list)
 prefix='(?:nxc1_|nxc2_[0-9]{4}_)' if signup else 'nxc1_'
 ticket_prefix='(?:0|02[0-9]{4})' if signup else '0'
 hook_group='(?:8[0-9a-f]{3}|b[0-9]{3})' if signup else '8[0-9a-f]{3}'
 claim_code='(?:NXC1-?[A-Z2-9-]{12,14}|NXC2-?[0-9]{4}-?[A-Z2-9-]{12,14})' if signup else 'NXC1-?[A-Z2-9-]{12,14}'
 pair_code='(?:NXC1-?[A-Z2-9-]{8,9}|NXC2-?[0-9]{4}-?[A-Z2-9-]{8,9})' if signup else 'NXC1-?[A-Z2-9-]{8,9}'
 body_rules=_email_rules('/api/auth/start','account',[primary_email],password_only=True)
 if phone is not None:
  assert isinstance(phone,str) and re.fullmatch(r'\+861[3-9][0-9]{9}',phone)
  phone_pat=r'(?:(?:[+]|00)?86[ ()-]*)?'+r'[ ()-]*'.join(phone[3:])
  body_rules+=_flat_two('/api/auth/start','account',f'{Q}{S}{phone_pat}{S}{Q}','method',f'{Q}sms{Q}')
 if signup:
  body_rules+=_email_rules('/api/auth/(?:email/continue|register/code|register)','email',signup_list,password_only=False)
  body_rules+=_email_rules('/api/auth/start','account',signup_list,password_only=True)
 tok_val=f'{Q}{prefix}[a-zA-Z0-9_-]{{43}}{Q}'
 body_rules+=_flat_one('/api/auth/respond','bindingToken',tok_val)
 body_rules+=_flat_one('/api/auth/poll','bindingToken',tok_val)
 body_rules+=_flat_one('/api/session','token',tok_val)
 body_rules+=_flat_one('/api/devices/claim','code',f'{Q}{S}(?i:{claim_code}){S}{Q}')
 body_rules+=_flat_one('/api/ext/v1/pair','code',f'{Q}{S}(?i:{pair_code}){S}{Q}')
 return f'''
map $cookie_nex $nxc_session {{
    default 0;
    "~^{prefix}[a-zA-Z0-9_-]{{43}}$" 1;
}}
map $http_authorization $nxc_client {{
    default 0;
    "" $nxc_session;
    "~^Bearer (?:nbext_)?{prefix}[a-zA-Z0-9_-]{{43}}$" 1;
}}
map $http_x_nexbot_signal_key $nxc_signal {{
    default 0;
    "~^nbsig_{prefix}[a-zA-Z0-9_-]{{43}}$" 1;
}}
map $args $nxc_state {{
    default 0;
    "~(?:^|&)state(?:=|&|$).*&state(?:=|&|$)" 0;
    "~(?:^|&)state={prefix}[a-zA-Z0-9_-]{{43}}(?:&|$)" 1;
}}
map $args $nxc_auth_callback {{
    default 0;
    "~(?:^|&)binding(?:=|&|$)" 0;
    "~(?:^|&)state(?:=|&|$).*&state(?:=|&|$)" 0;
    "~(?:^|&)state={prefix}[a-zA-Z0-9_-]{{43}}(?:&|$)" 1;
}}
map $args $nxc_image_ticket {{
    default $nxc_client;
    "~(?:^|&)ticket(?:=|&|$).*&ticket(?:=|&|$)" 0;
    "~(?:^|&)ticket={ticket_prefix}[1-9][0-9]{{12}}[.][0-9a-f]{{64}}(?:&|$)" 1;
    "~(?:^|&)ticket(?:=|&|$)" 0;
}}
map $uri $nxc_selected {{
    default 0;
    /api/auth/start 0;
    /api/auth/respond 0;
    /api/auth/poll 0;
    /api/auth/callback $nxc_auth_callback;
    /api/auth/email/continue 0;
    /api/auth/register 0;
    /api/auth/register/code 0;
    /api/client/identity 0;
    /api/client/login 0;
    /api/client/downloads 0;
    /api/client/update 0;
    /api/ext/v1/signal $nxc_signal;
    /api/connectors/oauth/google/callback $nxc_state;
    /api/connectors/oauth/github/callback $nxc_state;
    /dcp/v1/connect $nxc_client;
    ~^/api/client/installer/ 0;
    "~^/feishu/s/{prefix}[a-zA-Z0-9_-]{{22}}$" 1;
    "~^/api/cli-agents/site/{prefix}[a-zA-Z0-9_-]{{43}}/" 1;
    ~^/api/cli-agents/site/ 0;
    "~*^/api/cli-agents/images/[0-9a-f]{{8}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{12}}$" $nxc_image_ticket;
    "~^/hooks/github/[0-9a-f]{{8}}-[0-9a-f]{{4}}-{hook_group}-[89ab][0-9a-f]{{3}}-[0-9a-f]{{12}}$" 1;
    ~^/api/ $nxc_client;
}}
map "$uri:$request_body" $nxc_body_upstream {{
    default http://nexbot_mac;
{body_rules}}}
'''

def relay_block(ordinary):
 block=ordinary[ordinary.index('        proxy_http_version'):ordinary.index('        # Fail over')]
 block=block.replace('proxy_ssl_name bot.nexorai.com.cn;', 'proxy_ssl_name rust-canary.local;').replace('/etc/nginx/ssl/nexbot/origin-trust.pem','/etc/nginx/nex-canary/mac.crt')
 block+='''        proxy_ssl_protocols TLSv1.3;
        proxy_ssl_certificate /etc/nginx/nex-canary/seoul.crt;
        proxy_ssl_certificate_key /etc/nginx/nex-canary/seoul.key;
        access_log off;
        error_log /dev/null crit;
        proxy_redirect off;
        proxy_next_upstream off;
'''
 return block

def locations(signup=False):
 ordinary=base_location()
 # The mirror is an internal 204 with no upstream. It makes nginx finish reading the body before resolving proxy_pass.
 # Match client_max_body_size and client_body_buffer_size at 64k so oversized requests reject with 413 instead of spilling with empty $request_body to Node.
 body_re='auth/email/continue|auth/register/code|auth/register|auth/start|auth/respond|auth/poll|session|devices/claim|ext/v1/pair' if signup else 'auth/start|auth/respond|auth/poll|session|devices/claim|ext/v1/pair'
 return f'''    location = /_nxc_read_body {{ internal; access_log off; return 204; }}
    location ~ ^/api/({body_re})$ {{
        client_max_body_size 64k;
        client_body_buffer_size 64k;
        mirror /_nxc_read_body;
        mirror_request_body on;
        proxy_pass $nxc_body_upstream;
'''+relay_block(ordinary)+'''    }
    location @nxc_account {
        proxy_pass https://nexbot_canary;
'''+relay_block(ordinary)+'''    }
'''+ordinary.replace('    location / {\n','''    location / {
        error_page 418 = @nxc_account;
        if ($nxc_selected) { return 418; }
''')

def _run_case(signup_emails):
 with tempfile.TemporaryDirectory(dir='/run') as td:
  d=P(td);names=['nexbot_mac','nexbot_canary'];servers=[]
  for name in names:
   class Reply(http.server.BaseHTTPRequestHandler):
    def log_message(self,*a):pass
    def do_GET(self):
     data=self.rfile.read(int(self.headers.get('content-length','0')));self.send_response(200);self.end_headers();self.wfile.write(json.dumps([self.server.name,self.command,self.path,sha(data)]).encode())
    do_POST=do_GET
   srv=socketserver.UnixStreamServer(str(d/name),Reply);srv.name=name;servers.append(srv);threading.Thread(target=srv.serve_forever,daemon=True).start()
  prefix='worker_processes 1; pid '+td+'/fixture.pid; error_log '+td+'/err notice; events {} http { access_log off; map $http_upgrade $nexbot_relay_connection { default upgrade; "" close; }\n'
  for name in names:prefix+='upstream '+name+' { server unix:'+td+'/'+name+'; }\n'
  generated=config('account+tag@example.invalid','+8613800000000',signup_emails)
  locs=locations(signup=bool(signup_emails))
  assert 'proxy_next_upstream off;' in locs and 'proxy_next_upstream error' not in locs
  model=generated+'server { listen unix:'+td+'/entry; server_name localhost;\n'+locs+'}\n}\n'
  model=re.sub(r'^\s*proxy_ssl_.*?;','',model,flags=re.M).replace('https://nexbot_canary','http://nexbot_canary')
  file=d/'fixture.conf';file.write_text(prefix+model);proc=sp.Popen(['nginx','-p',td+'/', '-c',str(file),'-g','daemon off; master_process off;'],stderr=sp.PIPE)
  try:
   end=time.monotonic()+3
   while not (d/'entry').exists() and proc.poll() is None and time.monotonic()<end:time.sleep(.03)
   if proc.poll() is not None:print(proc.stderr.read()[:350]);raise RuntimeError('isolated config failed')
   marked='nxc1_'+'a'*43;cookie='Cookie: nex='+marked;bearer='Authorization: Bearer '+marked;other='Authorization: Bearer other';calls=[]
   def check(yes,uri,body=None,headers=(),raw_body=None):
    data=raw_body if raw_body is not None else (json.dumps(body).encode() if body is not None else b'')
    is_post=body is not None or raw_body is not None
    cmd=['curl','-sfS','--noproxy','*','--max-time','3','--unix-socket',str(d/'entry')]
    for h in headers:cmd+=['-H',h]
    if is_post:cmd+=['-H','Content-Type: application/json','--data-binary','@-']
    res=sp.run(cmd+['http://localhost'+uri],input=data,capture_output=True)
    assert res.returncode==0,(uri,res.returncode,res.stderr[:70]);value=json.loads(res.stdout)
    assert value==[names[int(yes)],'POST' if is_post else 'GET',uri,sha(data)],(uri,yes,value[0:3]);calls.append(1)
   def check_status(expected_code,uri,raw_body,headers=()):
    cmd=['curl','-sS','-o','/dev/null','-w','%{http_code}','--noproxy','*','--max-time','3','--unix-socket',str(d/'entry'),'-H','Content-Type: application/json','--data-binary','@-']
    for h in headers:cmd+=['-H',h]
    res=sp.run(cmd+['http://localhost'+uri],input=raw_body,capture_output=True)
    assert res.returncode==0 and res.stdout.decode()==str(expected_code),(uri,expected_code,res.stdout);calls.append(1)
   check(True,'/api/auth/start',{'name':'web','account':'ACCOUNT+tag@EXAMPLE.invalid'})
   check(True,'/api/auth/start',{'method':'password','account':'account+tag@example.invalid'})
   check(False,'/api/auth/start',{'method':'browser','account':'account+tag@example.invalid'})
   check(False,'/api/auth/start',{'method':'sms','account':'account+tag@example.invalid'})
   check(False,'/api/state',None,['Cookie: nex=nxc1_'+'a'*38]);check(False,'/api/auth/start',{'account':'other@example.invalid'},[cookie]);check(False,'/api/auth/start',{'account':'account+tag@example.invalid.more'})
   check(False,'/api/auth/start',{'method':'browser','provider':'google'},[cookie]);check(False,'/api/auth/start',{'method':'browser','provider':'apple'},[cookie]);check(False,'/api/auth/start',{'method':'apple'},[cookie]);check(True,'/api/auth/start',{'method':'sms','account':'+86 138 0000 0000'});check(True,'/api/auth/start',{'account':'138-0000-0000','method':'sms'});check(False,'/api/auth/start',{'method':'sms','account':'13800000001'},[cookie]);check(True,'/api/auth/respond',{'transactionId':'fixture','bindingToken':marked,'password':'fixture-only'});check(False,'/api/auth/respond',{'bindingToken':'other'},[cookie]);check(True,'/api/auth/poll',{'transactionId':'fixture','bindingToken':marked});check(False,'/api/auth/poll',{'transactionId':'fixture','bindingToken':'other'},[cookie]);check(True,'/api/auth/callback?state='+marked+'&code=fixture');check(False,'/api/auth/callback?state=other&code=fixture',None,[cookie]);check(False,'/api/auth/callback?binding=1&state='+marked,None,[cookie]);check(False,'/api/auth/callback?state='+marked+'&state=other&code=fixture',None,[cookie]);check(True,'/api/session',{'token':marked});check(False,'/api/session',{'token':'other'},[cookie]);check(True,'/api/devices/claim',{'code':'NXC1-2345-6789-ABCD'});check(True,'/api/ext/v1/pair',{'code':'NXC1-2345-6789'});check(False,'/api/state');check(True,'/api/state',None,[cookie]);check(False,'/api/state',None,[other,cookie]);check(True,'/api/state',None,[bearer]);check(True,'/api/auth/refresh',{},[cookie]);check(True,'/api/auth/logout',{},[bearer]);check(True,'/dcp/v1/connect',None,[bearer]);check(False,'/health',None,[bearer]);check(False,'/api/client/update',None,[cookie]);check(True,'/api/connectors/oauth/google/callback?state='+marked);check(False,'/api/connectors/oauth/google/callback?state=other',None,[cookie]);check(False,'/api/connectors/oauth/google/callback?state='+marked+'&state=other',None,[cookie]);check(True,'/hooks/github/12345678-abcd-8123-9521-123456789abc',{});check(False,'/hooks/github/12345678-abcd-4123-9521-123456789abc',{});check(True,'/api/ext/v1/signal',None,['X-Nexbot-Signal-Key: nbsig_'+marked]);check(False,'/api/auth/poll',{},[cookie]);check(False,'/assets/test.js',None,[cookie])
   scan='nxc1_'+'b'*22;node_scan='b'*22;site='nxc1_'+'c'*43;node_site='c'*43;img='12345678-abcd-4123-9521-123456789abc';cticket='01799999999999.'+'a'*64;nticket='1799999999999.'+'a'*64;node_cookie='Cookie: nex='+'z'*43
   check(True,'/feishu/s/'+scan);check(True,'/feishu/s/'+scan,None,[node_cookie]);check(False,'/feishu/s/'+node_scan,None,[cookie])
   check(True,'/api/cli-agents/site/'+site+'/index.html');check(True,'/api/cli-agents/site/'+site+'/sub/app.js',None,[node_cookie]);check(False,'/api/cli-agents/site/'+node_site+'/index.html',None,[cookie]);check(False,'/api/cli-agents/site/'+site,None,[cookie])
   check(True,'/api/cli-agents/images/'+img+'?ticket='+cticket);check(True,'/api/cli-agents/images/'+img+'?download=1&ticket='+cticket,None,[node_cookie]);check(False,'/api/cli-agents/images/'+img+'?ticket='+nticket,None,[cookie]);check(False,'/api/cli-agents/images/'+img+'?ticket='+cticket+'&ticket='+nticket,None,[cookie]);check(True,'/api/cli-agents/images/'+img,None,[cookie]);check(False,'/api/cli-agents/images/'+img)
   m2='nxc2_0001_'+'d'*43;m2_unalloc='nxc2_0099_'+'e'*43;c2='Cookie: nex='+m2;b2='Authorization: Bearer '+m2;ext2='Authorization: Bearer nbext_'+m2;s2='nxc2_0001_'+'f'*22;site2='nxc2_0001_'+'g'*43;t2='0200011799999999999.'+'b'*64;t2_unalloc='0200991799999999999.'+'c'*64
   on=bool(signup_emails)
   for p in ('/api/auth/email/continue','/api/auth/register/code','/api/auth/register'):
    check(on,p,{'email':' New.User+1@EXAMPLE.invalid ','password':'p"w\\d','displayName':'测试'})
    check(False,p,{'email':'account+tag@example.invalid'})
    check(False,p,{'email':'unknown@example.invalid'},[c2])
    check(False,p,{'nested':{'email':'new.user+1@example.invalid'}})
    check(False,p,{'note':'"email":"new.user+1@example.invalid"'})
    check(False,p,raw_body=b'{"email":"other@example.invalid","email":"new.user+1@example.invalid"}')
    check(False,p,raw_body=b'{"email":"new.user+1@example.invalid","email":"other@example.invalid"}')
    check(False,p,raw_body=b'{"\\u0065mail":"other@example.invalid","email":"new.user+1@example.invalid"}')
   check(on,'/api/auth/start',{'account':'new.user+1@example.invalid','name':'web'})
   check(on,'/api/auth/start',{'method':'password','account':' NEW.USER+1@example.invalid '})
   check(on,'/api/auth/start',{'method':None,'account':'second@example.invalid'})
   check(False,'/api/auth/start',{'method':'sms','account':'new.user+1@example.invalid'})
   check(False,'/api/auth/start',{'method':'browser','account':'new.user+1@example.invalid'})
   check(False,'/api/auth/start',{'method':'apple','account':'new.user+1@example.invalid'})
   check(False,'/api/auth/start',{'nested':{'account':'new.user+1@example.invalid'}})
   check(False,'/api/auth/start',{'arr':[{'account':'new.user+1@example.invalid'}]})
   check(False,'/api/auth/start',raw_body=b'{"account":"new.user+1@example.invalid","method":"password","method":"sms"}')
   check(False,'/api/auth/start',raw_body=b'{"account":"other@example.invalid","account":"new.user+1@example.invalid"}')
   check(on,'/api/auth/respond',{'transactionId':'tx2','bindingToken':m2,'password':'p"w\\d'})
   check(on,'/api/auth/respond',{'transactionId':'tx2','bindingToken':m2_unalloc,'password':'x'})
   check(on,'/api/auth/poll',{'transactionId':'tx2','bindingToken':m2})
   check(on,'/api/session',{'token':m2})
   check(on,'/api/devices/claim',{'code':'NXC2-0001-2345-6789-ABCD'})
   check(on,'/api/devices/claim',{'code':' nxc2-0099-2345-6789-abcd '})
   check(on,'/api/ext/v1/pair',{'code':'NXC2-0001-2345-6789'})
   check(on,'/api/state',None,[c2]);check(on,'/api/state',None,[b2]);check(on,'/api/state',None,[ext2]);check(on,'/api/state',None,['Cookie: nex='+m2_unalloc]);check(False,'/api/state',None,[other,c2])
   check(on,'/api/auth/refresh',{},[c2]);check(on,'/api/auth/logout',{},[b2]);check(on,'/dcp/v1/connect',None,[b2])
   check(on,'/api/auth/callback?state='+m2+'&code=fixture');check(False,'/api/auth/callback?binding=1&state='+m2,None,[c2]);check(False,'/api/auth/callback?state='+m2+'&state=other',None,[c2])
   check(on,'/api/connectors/oauth/google/callback?state='+m2);check(on,'/api/connectors/oauth/github/callback?state='+m2);check(False,'/api/connectors/oauth/google/callback?state='+m2+'&state=other',None,[c2])
   check(on,'/api/ext/v1/signal',None,['X-Nexbot-Signal-Key: nbsig_'+m2])
   check(on,'/feishu/s/'+s2);check(on,'/feishu/s/'+s2,None,[node_cookie]);check(False,'/feishu/s/'+node_scan,None,[c2])
   check(on,'/api/cli-agents/site/'+site2+'/index.html');check(on,'/api/cli-agents/site/'+site2+'/app.js',None,[node_cookie]);check(False,'/api/cli-agents/site/'+node_site+'/index.html',None,[c2]);check(False,'/api/cli-agents/site/'+site2,None,[c2])
   check(on,'/api/cli-agents/images/'+img+'?ticket='+t2);check(on,'/api/cli-agents/images/'+img+'?ticket='+t2_unalloc);check(on,'/api/cli-agents/images/'+img+'?download=1&ticket='+t2,None,[node_cookie]);check(False,'/api/cli-agents/images/'+img+'?ticket='+nticket,None,[c2]);check(False,'/api/cli-agents/images/'+img+'?ticket='+t2+'&ticket='+nticket,None,[c2]);check(on,'/api/cli-agents/images/'+img,None,[c2])
   check(on,'/hooks/github/12345678-abcd-b001-9521-123456789abc',{});check(on,'/hooks/github/12345678-abcd-b099-9521-123456789abc',{})
   big=b'{"account":"new.user+1@example.invalid","pad":"'+b'x'*70000+b'"}'
   check_status(413,'/api/auth/start',big)
   if on:
    check_status(413,'/api/auth/register',b'{"email":"new.user+1@example.invalid","pad":"'+b'x'*70000+b'"}')
   return len(calls)
  finally:
   if proc.poll() is None:proc.terminate();proc.wait(timeout=4)
   for srv in servers:srv.server_close()

def fixture():
 for bad in ('not-a-list@example.invalid',['account+tag@example.invalid'],['dup@example.invalid','DUP@example.invalid'],['bad email@example.invalid'],['a..b@example.invalid']):
  try:
   config('account+tag@example.invalid',signup_emails=bad)
  except AssertionError:
   continue
  raise AssertionError('invalid signup selection accepted')
 c_off=_run_case(())
 c_on=_run_case(('New.User+1@example.invalid','second@example.invalid'))
 print('isolated routing fixture',c_off+c_on,'passed',flush=True)

if __name__=='__main__':fixture()
