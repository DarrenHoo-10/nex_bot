// Run with Node 24 --experimental-transform-types. Pass the detached
// a71917ef0 archive root (server, shared, package.json) as argv[2].
// Only synthetic rows in a fresh temporary SQLite database are used.
import { mkdtempSync, writeFileSync } from 'node:fs';
import { resolve, join } from 'node:path';
import { pathToFileURL } from 'node:url';
const dir = resolve(process.argv[2]);
const legacy = path => import(pathToFileURL(join(dir, 'server/personal-os', path + '.ts')));
const { CoreStore, hash } = await legacy('store');
const { lexicalHits, embeddingHash, storeVector } = await legacy('retrieval-index');
const { Retrieval } = await legacy('retrieval');
const store = new CoreStore(mkdtempSync(join(dir, 'synthetic-')), Buffer.alloc(32), null);
const search = new Retrieval(store);
const vectors = [[1,0],[0.8,0.6],[0,1],[-1,0],[0.6,0.8],[-0.8,0.6],[1,0],[0,-1]];
const scores = [0.1,0.3,0.7,0.99,0.2,0.45,0.9,0.15];
search.config.embedding = () => ({model:'fixture'});
search.queryVector = async () => Float32Array.of(1,0);
search.scoreRerank = async () => ({scores});
const corpus = [];
for (let n=0; n<112; n++) {
  const a=String.fromCodePoint(0x5100+n), b=String.fromCodePoint(0x6500+n);
  const term=a+b, v=1340+n, rare=String.fromCodePoint(0x20000+n);
  const queries = {
    pair:term, single:a, long:term+'发布计划', mixed:term+' APi'+v,
    traditional:'週報'+b, path:'src/m'+v+'/foo-bar.rs', identifier:'sys_'+v,
    numeric:String(v), punctuation:'☆'.repeat(n+1), unicode:rare+'工作',
    repeated:term+' '+term, missing:'unindexed'+v,
    multiPair:term+' 发布', duplicateTitle:'归档'+a, supplementary:rare, separated:a+' '+b+' 版'
  };
  const docs = [[term,'用户偏好 '+v],['计划',term+'发布计划'],[term+'发布',term+' '+term],
    ['週報'+b,'週報整理 '+a],[queries.path,'版本 '+v],['api'+v,queries.identifier],
    [queries.duplicateTitle,rare+'工作'],[queries.duplicateTitle,term]];
  store.transaction(()=>{
    for (const [i,[title,content]] of docs.entries()) {
      const id=String(i);
      if (!n) {
        store.run("INSERT INTO memory_documents(id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at) VALUES(?,?,?,'workspace',?,?,?,'{}','active',?,?)",id,store.workspace,store.owner,title,id,hash(content),i,i);
        store.run("INSERT INTO memory_content VALUES(?,?)",id,content);
      } else {
        store.run("UPDATE memory_documents SET title=?,content_hash=? WHERE id=?",title,hash(content),id);
        store.run("UPDATE memory_content SET content=? WHERE document_id=?",content,id);
        store.run("DELETE FROM memory_search WHERE document_id=?",id);
      }
      store.run("INSERT INTO memory_search VALUES(?,?,?)",id,title,content);
      storeVector(store,{kind:'document',refId:id,hash:i===6?hash('stale'):embeddingHash('document',{title,content})},'fixture',Float32Array.from(vectors[i]),i);
    }
  });
  const cases = [];
  for (const [type,q] of Object.entries(queries)) {
    const ids = hits => hits.map(hit=>hit.refId).join('');
    const row=[type,q,ids(lexicalHits(store,'b',q,['document']))];
    for (const rerank of [false,true]) {
      search.config.rerank = () => rerank?{}:null;
      const out=await search.retrieve('b',q,{kinds:['document']});
      if (!out.vector || out.reranked!==rerank) throw Error(JSON.stringify(out.degraded));
      row.push(ids(out.candidates));
    }
    cases.push(row);
  }
  corpus.push({docs,cases});
}
store.close();
writeFileSync(new URL('./corpus.json',import.meta.url), JSON.stringify({vectors,scores,corpus})+'\n');
