"""macOS supervisor for isolated signup slots, never the original account."""
import fcntl, hashlib, json, os, pathlib, plistlib, re, signal, socket, subprocess, sys, time, uuid
P=pathlib.Path
r=P(__file__).resolve().parents[1];os.umask(0o077)
if not __debug__ or os.getuid()==0 or r!=P.home()/'nex-work/rust-canary' or r.stat().st_uid!=os.getuid() or r.stat().st_mode&0o077:sys.exit('unexpected canary root')
s=r/'state'
domain='gui/'+str(os.getuid())
cmd=sys.argv[1] if len(sys.argv)>=2 else ''
arg=sys.argv[2] if len(sys.argv)==3 else None
launch='/bin/launchctl'
SIGNUP_STATE_KEYS=('g_to_n','g_to_w','w_to_g','bridge','index','root','workspace_key')
SIGNUP_STATE_FILES=('database','lab.json','edge.json','workspace.json',*SIGNUP_STATE_KEYS,'ready')
def loaded(target_job):return subprocess.run([launch,'print',target_job],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL).returncode==0
def port(p):
    with socket.socket() as c:
        c.settimeout(0.4)
        return c.connect_ex(('127.0.0.1',p))==0
def egress(mode):
    config=s/'egress.json'
    if config.is_symlink() or config.stat().st_uid!=os.getuid() or config.stat().st_mode&0o077:sys.exit('unsafe network settings')
    cfg=json.loads(config.read_bytes())
    proxy='http://127.0.0.1:12001'
    if cfg['HTTP_PROXY']!=proxy or cfg['HTTPS_PROXY']!=proxy or not re.fullmatch(r'[A-Za-z\d\[\]_:.,*\-/]+',cfg['NO_PROXY']):sys.exit('invalid network settings')
    rules=cfg['NO_PROXY'].split(',')
    if mode in ('edge','workspace'):
        # NO_PROXY matches suffixes. Parent-domain entries force nexorai.com.cn hosts onto a blocked private route (NECP error 65 on feth2499).
        rules=[rule for rule in rules if rule.lower().strip('.') not in ('nexorai.com.cn','user.nexorai.com.cn','api.nexorai.com.cn')]
    bypass=','.join(dict.fromkeys(['localhost','127.0.0.1','::1',*rules]))
    env=dict(HTTP_PROXY=proxy,HTTPS_PROXY=proxy,NO_PROXY=bypass,no_proxy=bypass)
    if mode=='workspace':
        env.update(NODE_USE_ENV_PROXY='1',NEX_TRANSLATION_JEV_PROXY=proxy,TYPESAFE_JEV_PROXY=proxy)
        for name in ['NEX_ALLOWED_PRIVATE_MODEL_HOSTS','NEX_EMBEDDINGS_BASE_URL','NEX_EMBEDDINGS_MODEL','NEX_EMBEDDINGS_DIMENSIONS','NEX_RERANK_BASE_URL','NEX_RERANK_FORMAT','NEX_RERANK_MODEL']:
            env[name]=cfg[name]
        allow=cfg.get('NEX_JEV_ALLOWED_CORE_IDS')
        if allow is not None:
            if not isinstance(allow,str):sys.exit('invalid jev allowlist')
            if allow.strip():
                ids=[x.strip() for x in allow.split(',') if x.strip()]
                if not ids or not all(re.fullmatch(r'[A-Za-z0-9_.-]+',x) for x in ids):sys.exit('invalid jev allowlist')
                env['NEX_JEV_ALLOWED_CORE_IDS']=','.join(ids)
        jev_base=cfg.get('TYPESAFE_JEV_BASE_URL')
        if jev_base is not None:
            if not isinstance(jev_base,str):sys.exit('invalid jev base url')
            jev_base=jev_base.strip()
            if jev_base:
                if not re.fullmatch(r'https://[A-Za-z0-9.-]+(?:/[A-Za-z0-9._~/-]*)?',jev_base):sys.exit('invalid jev base url')
                env['TYPESAFE_JEV_BASE_URL']=jev_base
    return env
def linked_config():
    settings=json.loads(check_private_file(s/'signup-services.json',s).read_bytes())
    if not isinstance(settings,dict):sys.exit('invalid signup service settings')
    def opt(name):
        value=settings.get(name)
        if value is None:return None
        if not isinstance(value,str) or not value.strip() or any(ord(c)<32 for c in value):sys.exit('invalid setting: '+name)
        return value.strip()
    def get(name):
        value=opt(name)
        if value is None:sys.exit('missing setting: '+name)
        return value
    keys=['NEX_ATTACHMENT_STORAGE','OSS_ENDPOINT','OSS_BUCKET','OSS_ACCESS_KEY_ID','OSS_ACCESS_KEY_SECRET',
          'NEXBOT_DICTATION_PROVIDER','NEXBOT_GOOGLE_STT_PROJECT_ID','GOOGLE_APPLICATION_CREDENTIALS',
          'NEX_GOOGLE_CLIENT_ID','NEX_GOOGLE_CLIENT_SECRET']
    cfg={k:get(k) for k in keys}
    if cfg['NEX_ATTACHMENT_STORAGE']!='oss' or cfg['NEXBOT_DICTATION_PROVIDER']!='google':sys.exit('service configuration changed')
    if not cfg['NEX_GOOGLE_CLIENT_ID'].endswith('.apps.googleusercontent.com'):sys.exit('invalid OAuth application')
    if not re.fullmatch(r'[a-z0-9-]{3,63}',cfg['OSS_BUCKET']) or not re.fullmatch(r'(?:https?://)?(?:[a-z0-9-]+\.)?oss-[a-z0-9-]+\.aliyuncs\.com/?',cfg['OSS_ENDPOINT']):sys.exit('invalid OSS destination')
    key=P(cfg['GOOGLE_APPLICATION_CREDENTIALS'])
    if not key.is_absolute() or key.is_symlink() or not key.is_file() or key.stat().st_uid!=os.getuid() or key.stat().st_mode&0o077:sys.exit('unsafe speech credentials')
    speech=json.loads(key.read_bytes())
    if speech.get('type')!='service_account' or speech.get('project_id')!=cfg['NEXBOT_GOOGLE_STT_PROJECT_ID'] or speech.get('token_uri')!='https://oauth2.googleapis.com/token':sys.exit('unexpected speech account')
    if get('NEX_CORE_PUBLIC_ORIGIN')!='https://bot.nexorai.com.cn':sys.exit('wrong origin')
    cfg['NEX_GOOGLE_REDIRECT_URI']=get('NEX_GOOGLE_REDIRECT_URI')
    if cfg['NEX_GOOGLE_REDIRECT_URI']!='https://bot.nexorai.com.cn/api/connectors/oauth/google/callback':sys.exit('wrong callback')
    # Only the workspace receives TokenDance credentials. Unified launchers
    # also use this function without importing the rest of the supervisor.
    stats_base=opt('NEX_TOKENDANCE_API_BASE_URL')
    stats_secret=opt('NEX_TOKENDANCE_INTERNAL_SECRET')
    stats_public=opt('NEX_TOKENDANCE_PUBLIC_BASE_URL')
    if stats_base or stats_secret or stats_public:
        if not stats_base or not stats_secret:sys.exit('incomplete TokenDance settings')
        for name,url in (('NEX_TOKENDANCE_API_BASE_URL',stats_base),('NEX_TOKENDANCE_PUBLIC_BASE_URL',stats_public)):
            if url:
                if not re.fullmatch(r'https://[A-Za-z0-9.-]+(?:/[A-Za-z0-9._~/-]*)?',url):sys.exit('invalid TokenDance URL')
                cfg[name]=url
        cfg['NEX_TOKENDANCE_INTERNAL_SECRET']=stats_secret
    # Optional Feishu interaction model (Jev) settings stay isolated to workspace; edge never receives them.
    for name in ('TYPESAFE_API_KEY','OMB_JEV_API_KEY'):
        val=opt(name)
        if val is not None:cfg[name]=val
    jev_allow=opt('NEX_JEV_ALLOWED_CORE_IDS')
    if jev_allow is not None:
        ids=[x.strip() for x in jev_allow.split(',') if x.strip()]
        if not ids or not all(re.fullmatch(r'[A-Za-z0-9_.-]+',x) for x in ids):sys.exit('invalid jev allowlist')
        cfg['NEX_JEV_ALLOWED_CORE_IDS']=','.join(ids)
    jev_base=opt('TYPESAFE_JEV_BASE_URL')
    if jev_base is not None:
        if not re.fullmatch(r'https://[A-Za-z0-9.-]+(?:/[A-Za-z0-9._~/-]*)?',jev_base):sys.exit('invalid jev base url')
        cfg['TYPESAFE_JEV_BASE_URL']=jev_base
    key=get('NEX_CORE_USER_SERVICE_SECRET')
    if not re.fullmatch('[a-fA-F0-9]{64,}',key):sys.exit('invalid identity signer')
    return cfg,key

def verify_namespace(core):
    import sqlite3
    if not re.fullmatch('[a-f0-9-]{36}',core):sys.exit('unexpected lab workspace')
    prefix='nexbot/attachments/v1/'+hashlib.sha256(core.encode()).hexdigest()+'/'
    root=P.home()/'nexbot/data';dbs=[root/'core.db',*sorted((root/'account-workspaces').glob('*/core.db'))]
    for path in dbs:
        if not path.resolve().is_relative_to(root):sys.exit('unexpected workspace path')
        db=sqlite3.connect(path.as_uri()+'?mode=ro',uri=True,timeout=2)
        try:
            db.execute('PRAGMA query_only=ON')
            if db.execute('SELECT 1 FROM workspaces WHERE core_id=? LIMIT 1',(core,)).fetchone() or db.execute('SELECT 1 FROM attachment_objects WHERE object_key LIKE ? LIMIT 1',(prefix+'%',)).fetchone():sys.exit('attachment namespace conflict')
        finally:db.close()

def check_private_dir(path,under):
    if path.is_symlink() or not path.is_dir():sys.exit(f'missing or unsafe dir: {path}')
    st=path.stat()
    if st.st_uid!=os.getuid() or st.st_mode&0o077:sys.exit(f'unsafe dir permissions: {path}')
    resolved=path.resolve()
    if resolved!=path or not resolved.is_relative_to(under):sys.exit(f'dir escapes boundary: {path}')
    return resolved

def check_private_file(path,under):
    if path.is_symlink() or not path.is_file():sys.exit(f'missing or unsafe file: {path}')
    st=path.stat()
    if st.st_uid!=os.getuid() or st.st_mode&0o077:sys.exit(f'unsafe file permissions: {path}')
    resolved=path.resolve()
    if resolved!=path or not resolved.is_relative_to(under):sys.exit(f'file escapes boundary: {path}')
    return resolved

def check_uuid_str(value,label_name):
    if not isinstance(value,str):sys.exit(f'invalid {label_name}')
    try:u=uuid.UUID(value)
    except Exception:sys.exit(f'invalid {label_name}')
    if u.int==0 or str(u)!=value:sys.exit(f'invalid {label_name}')
    return value

def valid_slot(slot):
    if not isinstance(slot,str) or not re.fullmatch(r'[0-9]{4}',slot):sys.exit(f'invalid signup slot: {slot!r}')
    num=int(slot)
    if not (1<=num<=999):sys.exit(f'signup slot out of range: {slot}')
    return num

def signup_ports(slot):
    base=20000+5*valid_slot(slot)
    ports={'edge_public':base+1,'workspace':base+2,'edge_internal':base+3,'node':base+4,'issuer':base+5}
    reserved={56434,*range(18901,18906)}
    if any(p in reserved for p in ports.values()):sys.exit(f'signup slot {slot} port conflict with reserved range')
    return ports

def signup_label(slot):
    valid_slot(slot)
    return f'local.rust-canary.signup.{slot}'

def signup_job(slot):
    return domain+'/'+signup_label(slot)

def signup_plist(slot):
    valid_slot(slot)
    return r/'signup'/slot/'run'/f'{signup_label(slot)}.plist'

def load_signup_routes():
    manifest=r/'relay/signup-routes.json'
    check_private_file(manifest,r/'relay')
    raw=json.loads(manifest.read_bytes())
    if not isinstance(raw,dict) or raw.get('version')!=1 or not isinstance(raw.get('routes'),list) or set(raw.keys())!={'version','routes'}:
        sys.exit('invalid signup-routes.json schema')
    account_hash=None
    acct_file=r/'relay/account.sha256'
    if os.path.lexists(acct_file):
        check_private_file(acct_file,r/'relay')
        account_hash=acct_file.read_text('ascii').strip()
    routes={}
    seen_emails=set()
    for item in raw['routes']:
        if not isinstance(item,dict) or set(item.keys())!={'slot','emailSha256'}:
            sys.exit('invalid route entry in signup-routes.json')
        slot=item['slot'];email_sha=item['emailSha256']
        valid_slot(slot)
        if not isinstance(email_sha,str) or not re.fullmatch(r'[0-9a-f]{64}',email_sha):
            sys.exit(f'invalid emailSha256 for slot {slot}')
        if slot in routes or email_sha in seen_emails:
            sys.exit(f'duplicate slot or emailSha256 in signup-routes.json: {slot}')
        if account_hash and email_sha==account_hash:
            sys.exit(f'signup slot {slot} collides with single-account canary email')
        routes[slot]=email_sha
        seen_emails.add(email_sha)
    return routes

def load_primary_baseline():
    db_name=check_private_file(s/'database',s).read_text('ascii').strip()
    if not re.fullmatch(r'test_canary_[0-9a-f]{32}',db_name):sys.exit('invalid primary canary database name')
    lab=json.loads(check_private_file(s/'lab.json',s).read_bytes())
    ws=json.loads(check_private_file(s/'workspace.json',s).read_bytes())
    key_digests={hashlib.sha256(check_private_file(s/k,s).read_bytes()).hexdigest() for k in SIGNUP_STATE_KEYS}
    return {
        'database':db_name,
        'core_id':ws['core_id'],
        'workspace_core_id':ws['workspace_core_id'],
        'ids':{lab['edge'],lab['primary'],lab['cut'],ws['workspace_core_id']},
        'passwords':{lab['edge_pw'],lab['workspace_pw']},
        'key_digests':key_digests,
    }

def check_pg_password(value,name):
    if not isinstance(value,str) or len(value)<32 or not re.fullmatch(r'[0-9a-fA-F]+',value):
        sys.exit(f'invalid {name}')
    return value

def load_signup_slot(slot,routes=None,baseline=None):
    valid_slot(slot)
    ports=signup_ports(slot)
    if routes is None:routes=load_signup_routes()
    if slot not in routes:sys.exit(f'slot {slot} not present in relay/signup-routes.json')
    if baseline is None:baseline=load_primary_baseline()

    signup_root=check_private_dir(r/'signup',r)
    slot_root=check_private_dir(signup_root/slot,signup_root)
    slot_state=check_private_dir(slot_root/'state',slot_root)
    slot_run=check_private_dir(slot_root/'run',slot_root)
    slot_logs=check_private_dir(slot_root/'logs',slot_root)
    for sub in ('edge','workspace','protection'):
        check_private_dir(slot_run/sub,slot_run)
    for name in SIGNUP_STATE_FILES:
        check_private_file(slot_state/name,slot_state)

    db_name=(slot_state/'database').read_text('ascii').strip()
    if db_name!=baseline['database'] or not re.fullmatch(r'test_canary_[0-9a-f]{32}',db_name):
        sys.exit(f'slot {slot} database mismatch')

    lab=json.loads((slot_state/'lab.json').read_bytes())
    expected_lab_keys={'slot','email_sha256','edge','primary','cut','edge_pw','workspace_pw'}
    if not isinstance(lab,dict) or set(lab.keys())!=expected_lab_keys:
        sys.exit(f'slot {slot} invalid lab.json keys')
    if lab['slot']!=slot:sys.exit(f'slot {slot} lab.json slot mismatch')
    email_sha=lab['email_sha256']
    if not isinstance(email_sha,str) or not re.fullmatch(r'[0-9a-f]{64}',email_sha) or email_sha!=routes[slot]:
        sys.exit(f'slot {slot} email_sha256 mismatch with manifest')
    edge_wid=check_uuid_str(lab['edge'],'edge wid')
    primary_wid=check_uuid_str(lab['primary'],'primary wid')
    cut_id=check_uuid_str(lab['cut'],'cut_id')
    if len({edge_wid,primary_wid,cut_id})!=3:sys.exit(f'slot {slot} duplicate wid/cut')
    if {edge_wid,primary_wid,cut_id}&baseline['ids']:sys.exit(f'slot {slot} wid/cut collides with primary canary')
    edge_pw=check_pg_password(lab['edge_pw'],'edge_pw')
    workspace_pw=check_pg_password(lab['workspace_pw'],'workspace_pw')
    if edge_pw==workspace_pw or edge_pw in baseline['passwords'] or workspace_pw in baseline['passwords']:
        sys.exit(f'slot {slot} password reuse detected')

    ready=json.loads((slot_state/'ready').read_bytes())
    if not isinstance(ready,dict) or ready!=dict(version=1,slot=slot,edge=edge_wid,primary=primary_wid,cut=cut_id):
        sys.exit(f'slot {slot} ready marker mismatch')

    key_digests={}
    for k in SIGNUP_STATE_KEYS:
        raw=check_private_file(slot_state/k,slot_state).read_bytes()
        if len(raw)!=32:sys.exit(f'slot {slot} invalid key length: {k}')
        d=hashlib.sha256(raw).hexdigest()
        if d in key_digests.values() or d in baseline['key_digests']:
            sys.exit(f'slot {slot} key material reused: {k}')
        key_digests[k]=d

    edge_cfg=json.loads((slot_state/'edge.json').read_bytes())
    if not isinstance(edge_cfg,dict):sys.exit(f'slot {slot} invalid edge.json')
    if (edge_cfg.get('wid')!=edge_wid or edge_cfg.get('primary')!=primary_wid or edge_cfg.get('cut_id')!=cut_id
            or edge_cfg.get('cut_epoch')!=1 or edge_cfg.get('workspace_epoch')!=1
            or edge_cfg.get('core_id')!=baseline['core_id'] or edge_cfg.get('origin')!='https://bot.nexorai.com.cn'
            or edge_cfg.get('legacy')!=[] or edge_cfg.get('ui') is not None
            or edge_cfg.get('shared_feishu') is not None
            or edge_cfg.get('wecom_inventory') is not None or edge_cfg.get('wecom_inventory_sha256') is not None
            or edge_cfg.get('workspace_socket') is not None or edge_cfg.get('node_socket') is not None
            or edge_cfg.get('workspace')!=f"127.0.0.1:{ports['workspace']}"
            or edge_cfg.get('node')!=f"127.0.0.1:{ports['node']}"
            or edge_cfg.get('issuer')!=f"127.0.0.1:{ports['issuer']}"
            or edge_cfg.get('protection')!=str(slot_run/'protection')):
        sys.exit(f'slot {slot} edge.json admission mismatch')
    for k in ('g_to_n','g_to_w','w_to_g','bridge','index','root'):
        if edge_cfg.get(k)!=str(slot_state/k):sys.exit(f'slot {slot} edge.json key path mismatch: {k}')

    ws_cfg=json.loads((slot_state/'workspace.json').read_bytes())
    if not isinstance(ws_cfg,dict):sys.exit(f'slot {slot} invalid workspace.json')
    ws_core=check_uuid_str(ws_cfg.get('workspace_core_id'),'workspace_core_id')
    if ws_core in {baseline['core_id'],baseline['workspace_core_id'],'personal',edge_wid,primary_wid,cut_id}:
        sys.exit(f'slot {slot} workspace_core_id conflict')
    if (ws_cfg.get('wid')!=primary_wid or ws_cfg.get('cut_id')!=cut_id or ws_cfg.get('cut_epoch')!=1
            or ws_cfg.get('core_id')!=baseline['core_id'] or ws_cfg.get('origin')!='https://bot.nexorai.com.cn'
            or ws_cfg.get('shared_feishu') is not None or ws_cfg.get('edge_internal_socket') is not None
            or ws_cfg.get('edge_internal')!=f"127.0.0.1:{ports['edge_internal']}"
            or ws_cfg.get('protection')!=str(slot_run/'protection')
            or ws_cfg.get('incoming')!=str(slot_state/'g_to_w')
            or ws_cfg.get('outgoing')!=str(slot_state/'w_to_g')
            or ws_cfg.get('bridge')!=str(slot_state/'bridge')
            or ws_cfg.get('workspace_key')!=str(slot_state/'workspace_key')):
        sys.exit(f'slot {slot} workspace.json admission mismatch')

    verify_namespace(ws_core)
    return {
        'slot':slot,'ports':ports,'database':db_name,'email_sha256':email_sha,
        'edge':edge_wid,'primary':primary_wid,'cut':cut_id,'workspace_core_id':ws_core,
        'edge_pw':edge_pw,'workspace_pw':workspace_pw,'key_digests':set(key_digests.values()),
        'root':slot_root,'state':slot_state,'run':slot_run,'logs':slot_logs,
    }

def signup_profile(spec,mode,links):
    ports=spec['ports'];slot_state=spec['state'];slot_run=spec['run']
    outgoing={'edge':[56434,ports['workspace'],12001],'workspace':[56434,ports['edge_internal'],12001,8081,8082]}[mode]
    files={'edge':['edge.json','g_to_n','root','index','bridge','g_to_w','w_to_g'],
           'workspace':['workspace.json','workspace_key','bridge','g_to_w','w_to_g']}[mode]
    allowed=[slot_run/mode,slot_run/'protection']+[slot_state/x for x in files]
    literals=[r/'bin'/('core-edge' if mode=='edge' else 'core-service')]
    if mode=='workspace':
        allowed.append(source)
        literals.append(P(links['GOOGLE_APPLICATION_CREDENTIALS']).resolve())
    writes=[slot_run/mode,slot_run/'protection']
    def sub(paths):return ' '.join('(subpath '+json.dumps(str(p))+')' for p in paths)
    def lit(paths):return ' '.join('(literal '+json.dumps(str(p))+')' for p in paths)
    read_allow=' '.join(x for x in [sub(allowed),lit(literals)] if x)
    sb=['(version 1)','(allow default)','(deny network-outbound)','(deny network-bind)',
        '(deny file-read-data (require-all '+sub([P.home()])+' (require-not (require-any '+read_allow+'))))',
        '(deny file-write* (require-not (require-any (literal "/dev/null") '+sub(writes)+')))',
        '(deny process-fork)' if mode!='workspace' else '(deny process-exec (require-not (require-any (literal "/usr/local/bin/node") (literal '+json.dumps(str(r/'bin/core-service'))+'))))']
    incoming={'edge':[ports['edge_public'],ports['edge_internal']],'workspace':[ports['workspace']]}[mode]
    for n in incoming:sb.append(f'(allow network-bind (local tcp "localhost:{n}"))')
    for n in outgoing:sb.append(f'(allow network-outbound (remote tcp "localhost:{n}"))')
    sb.append('(allow network-outbound (literal "/private/var/run/mDNSResponder") (remote tcp "*:443"))')
    return '\n'.join(sb)

def signup_child(spec,mode,links,signer):
    slot=spec['slot'];ports=spec['ports'];slot_state=spec['state'];slot_run=spec['run']
    cwd=slot_run/mode;tmp=cwd/'tmp'
    if tmp.exists():check_private_dir(tmp,cwd)
    else:tmp.mkdir(mode=0o700)
    env={'HOME':str(cwd),'TMPDIR':str(tmp),'PATH':'/usr/local/bin:/usr/bin:/bin','TZ':'Asia/Shanghai','LANG':'en_US.UTF-8','RUST_LOG':'warn','NO_PROXY':'127.0.0.1,localhost,::1','no_proxy':'127.0.0.1,localhost,::1','TOKIO_WORKER_THREADS':'2','CORE_CANARY_SLOT':slot}
    env.update(egress(mode))
    if mode=='workspace':
        for k,v in links.items():
            if k not in ('NEX_JEV_ALLOWED_CORE_IDS','TYPESAFE_JEV_BASE_URL') or k not in env:
                env[k]=v
    db_name=spec['database']
    role=f"s{slot}_{'edge' if mode=='edge' else 'second'}"
    key='EDGE' if mode=='edge' else 'SERVICE'
    name='core-'+key.lower()
    pw=spec['edge_pw'] if mode=='edge' else spec['workspace_pw']
    env['CORE_'+key+'_CONFIG']=str(slot_state/(mode+'.json'))
    env['CORE_'+key+'_TEST_DATABASE_URL']=f"postgres://{db_name}_{role}:{pw}@127.0.0.1:56434/{db_name}"
    if mode=='edge':
        env.update(
            CORE_EDGE_ADDR=f"127.0.0.1:{ports['edge_public']}",
            CORE_EDGE_INTERNAL_ADDR=f"127.0.0.1:{ports['edge_internal']}",
            NEX_ATTACHMENT_STORAGE='oss',
            NEX_CORE_TRUST_PROXY='1',
            NEX_CORE_TRUST_PROXY_HEADER='x-real-ip',
            NEX_CORE_USER_SERVICE_SECRET=signer,
            CORE_CANARY_EMAIL_SHA256=spec['email_sha256'],
        )
    else:
        env.update(
            CORE_SERVICE_ADDR=f"127.0.0.1:{ports['workspace']}",
            CORE_PI_NODE='/usr/local/bin/node',
            CORE_PI_RUNNER=str(source/'server/core-rust/pi-runner/index.ts'),
            CORE_PDF_READER=str(source/'server/core-rust/pi-runner/pdf.mjs'),
        )
    with (spec['logs']/(mode+'.log')).open('ab') as log:
        return subprocess.Popen(['/usr/bin/sandbox-exec','-p',signup_profile(spec,mode,links),r/'bin'/name],env=env,cwd=cwd,stdin=subprocess.DEVNULL,stdout=log,stderr=log)

def signup_run(slot):
    spec=load_signup_slot(slot)
    ports=spec['ports']
    lock_path=spec['run']/'supervisor.lock'
    if lock_path.is_symlink():sys.exit(f'unsafe lock path: {lock_path}')
    lock_fd=os.open(str(lock_path),os.O_CREAT|os.O_RDWR|os.O_NOFOLLOW,0o600)
    try:
        try:fcntl.flock(lock_fd,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError:sys.exit(f'signup slot {slot} already locked by another supervisor')
        if not port(56434):sys.exit('canary PostgreSQL 127.0.0.1:56434 is not listening')
        if any(port(n) for n in ports.values()):sys.exit(f'signup slot {slot} ports already in use')
        links,signer=linked_config()
        children=[];done=False
        def finish(*_):
            nonlocal done
            done=True
        signal.signal(signal.SIGTERM,finish);signal.signal(signal.SIGINT,finish)
        try:
            for mode,num in [('workspace',ports['workspace']),('edge',ports['edge_public'])]:
                if done:return
                x=signup_child(spec,mode,links,signer);children.append((mode,x));until=time.monotonic()+20
                while not port(num):
                    if x.poll() is not None:sys.exit(f'slot {slot} {mode} exited: {x.returncode}')
                    if time.monotonic()>=until:sys.exit(f'slot {slot} {mode} did not bind')
                    time.sleep(.15)
                print('signup-listening',slot,mode,x.pid,flush=True)
            if not port(ports['edge_internal']):sys.exit(f'slot {slot} edge internal port did not bind')
            while not done:
                for mode,x in children:
                    if x.poll() is not None:sys.exit(f'slot {slot} {mode} exited: {x.returncode}')
                time.sleep(1)
        finally:
            for _,x in reversed(children):
                if x.poll() is None:x.terminate()
            for _,x in children:
                try:x.wait(timeout=20)
                except subprocess.TimeoutExpired:pass
    finally:
        os.close(lock_fd)

def quarantine_cross_slot_collisions(specs,failures):
    owners={'id':{},'key':{},'pw':{},'email':{}}
    bad={}
    for slot,spec in sorted(specs.items()):
        checks=[
            ('id',{spec['edge'],spec['primary'],spec['cut'],spec['workspace_core_id']}),
            ('key',spec['key_digests']),
            ('pw',{spec['edge_pw'],spec['workspace_pw']}),
            ('email',{spec['email_sha256']}),
        ]
        for kind,vals in checks:
            for v in vals:
                prev=owners[kind].get(v)
                if prev is not None and prev!=slot:
                    bad[prev]=f'cross-slot {kind} collision with {slot}'
                    bad[slot]=f'cross-slot {kind} collision with {prev}'
                else:
                    owners[kind][v]=slot
    for slot,msg in sorted(bad.items()):
        specs.pop(slot,None)
        failures.append((slot,msg))
        print(f'slot {slot} error: {msg}',file=sys.stderr,flush=True)

def signup_preflight_one(slot,routes,baseline,links):
    spec=load_signup_slot(slot,routes=routes,baseline=baseline)
    ports=spec['ports']
    for mode in ('edge','workspace'):
        binary=r/'bin'/('core-edge' if mode=='edge' else 'core-service')
        if not binary.is_file():sys.exit(f'missing binary: {binary}')
        subprocess.run(['/usr/bin/sandbox-exec','-p',signup_profile(spec,mode,links),'/usr/bin/true' if mode!='workspace' else '/usr/local/bin/node',*(['--version'] if mode=='workspace' else [])],check=True)
    active=loaded(signup_job(slot))
    busy=[n for n in (ports['edge_public'],ports['workspace'],ports['edge_internal']) if port(n)]
    if not active and busy:sys.exit(f'slot {slot} has unexpected listening ports while job unloaded: {busy}')
    return spec,active,busy

def signup_start_one(slot,routes,baseline,links):
    spec,active,busy=signup_preflight_one(slot,routes,baseline,links)
    ports=spec['ports'];sjob=signup_job(slot);slabel=signup_label(slot);splist=signup_plist(slot)
    if active:
        if all(port(n) for n in (ports['edge_public'],ports['workspace'],ports['edge_internal'])):
            print(f'slot {slot} already running ({slabel}), skipped',flush=True)
            return
        sys.exit(f'slot {slot} launchd job already loaded but ports incomplete: {busy}')
    pl=dict(
        Label=slabel,
        ProgramArguments=['/opt/homebrew/bin/python3','-I','-B',str(P(__file__).resolve()),'signup-run',slot],
        RunAtLoad=True,
        KeepAlive=False,
        WorkingDirectory=str(spec['root']),
        StandardErrorPath=str(spec['logs']/'supervisor.log'),
        StandardOutPath=str(spec['logs']/'supervisor.log'),
        ProcessType='Background',
        Nice=10,
        ExitTimeOut=25,
        Umask=63,
    )
    if splist.exists():
        check_private_file(splist,spec['run'])
        if plistlib.loads(splist.read_bytes())!=pl:sys.exit(f'slot {slot} plist mismatch: {splist}')
    else:
        with splist.open('xb') as f:plistlib.dump(pl,f)
    subprocess.run([launch,'bootstrap',domain,splist],check=True)
    end=time.monotonic()+22
    while time.monotonic()<end and not (port(ports['edge_public']) and port(ports['workspace']) and port(ports['edge_internal'])):
        if not loaded(sjob):break
        time.sleep(.25)
    if not (port(ports['edge_public']) and port(ports['workspace']) and port(ports['edge_internal'])):
        sys.exit(f'slot {slot} G/W did not become ready')
    print(f'slot {slot} G and W ready ({ports["edge_public"]}/{ports["workspace"]}/{ports["edge_internal"]})',flush=True)

def signup_stop_one(slot):
    valid_slot(slot)
    sjob=signup_job(slot);ports=signup_ports(slot)
    if not loaded(sjob):
        print(f'slot {slot} not loaded',flush=True)
        return
    subprocess.run([launch,'bootout',sjob],check=True)
    end=time.monotonic()+20
    while time.monotonic()<end and (loaded(sjob) or any(port(n) for n in (ports['edge_public'],ports['workspace'],ports['edge_internal']))):
        time.sleep(.25)
    if loaded(sjob) or any(port(n) for n in (ports['edge_public'],ports['workspace'],ports['edge_internal'])):
        sys.exit(f'slot {slot} did not stop cleanly')
    print(f'slot {slot} stopped',flush=True)

def signup_status_one(slot,routes,baseline):
    spec=load_signup_slot(slot,routes=routes,baseline=baseline)
    ports=spec['ports'];sjob=signup_job(slot)
    is_loaded=loaded(sjob)
    p_pub=port(ports['edge_public']);p_ws=port(ports['workspace']);p_int=port(ports['edge_internal'])
    state='running' if (is_loaded and p_pub and p_ws and p_int) else ('degraded' if (is_loaded or p_pub or p_ws or p_int) else 'stopped')
    print(f'slot {slot}: {state} (loaded={is_loaded}, g={p_pub}:{ports["edge_public"]}, w={p_ws}:{ports["workspace"]}, int={p_int}:{ports["edge_internal"]})',flush=True)

def run_signup_batch(action,target_slot=None):
    routes=load_signup_routes()
    slots=[target_slot] if target_slot is not None else sorted(routes.keys())
    if target_slot is not None:valid_slot(target_slot)
    if not slots:
        print(f'{action}: no signup slots configured in relay/signup-routes.json',flush=True)
        return
    if action in ('signup-preflight','signup-start','signup-sync'):
        if not port(56434):sys.exit('canary PostgreSQL 127.0.0.1:56434 is not listening')
    baseline=load_primary_baseline() if action!='signup-stop' else None
    links=linked_config()[0] if action in ('signup-preflight','signup-start','signup-sync') else None
    specs={};failures=[]
    for slot in slots:
        try:
            if action=='signup-stop':
                signup_stop_one(slot)
            elif action=='signup-status':
                signup_status_one(slot,routes,baseline)
            else:
                spec=load_signup_slot(slot,routes=routes,baseline=baseline)
                specs[slot]=spec
        except (SystemExit,Exception) as exc:
            failures.append((slot,str(exc)))
            print(f'slot {slot} error: {exc}',file=sys.stderr,flush=True)
    if action in ('signup-preflight','signup-start','signup-sync'):
        if len(specs)>1:
            quarantine_cross_slot_collisions(specs,failures)
        for slot in sorted(specs.keys()):
            try:
                if action=='signup-preflight':
                    _,active,_=signup_preflight_one(slot,routes,baseline,links)
                    print(f'slot {slot} preflight ok (loaded={active}, apns=disabled)',flush=True)
                else:
                    signup_start_one(slot,routes,baseline,links)
            except (SystemExit,Exception) as exc:
                failures.append((slot,str(exc)))
                print(f'slot {slot} error: {exc}',file=sys.stderr,flush=True)
    if failures:
        sys.exit(f'{action} completed with {len(failures)} failed slot(s): ' + ', '.join(f'{sl}:{msg}' for sl,msg in failures))

check_private_dir(s,r)
if not (s/'ready').is_file():sys.exit('canary not initialized')
if len(sys.argv)>3:sys.exit('unexpected arguments')
if cmd not in ('signup-stop','signup-status'):
    tree=check_private_file(s/'signup-tree',s).read_text('ascii').strip()
    if not re.fullmatch('[0-9a-f]{40}',tree):sys.exit('invalid signup source tree')
    release=check_private_dir(r/tree[:10],r)
    if (release/'TREE').read_text('ascii').strip()!=tree:sys.exit('signup source mismatch')
    source=release/'src'
    if not source.is_dir() or source.resolve()!=source:sys.exit('invalid signup source directory')
if cmd=='signup-run' and len(sys.argv)==3:
    signup_run(arg)
elif cmd in ('signup-preflight','signup-start','signup-stop','signup-status') and len(sys.argv) in (2,3):
    run_signup_batch(cmd,arg)
elif cmd=='signup-sync' and len(sys.argv)==2:
    run_signup_batch('signup-sync',None)
else:
    sys.exit('use signup-run <slot>/signup-preflight [slot]/signup-start [slot]/signup-stop [slot]/signup-status [slot]/signup-sync')
