import { createHash } from 'node:crypto';

export const digest = value => createHash('sha256').update(JSON.stringify(value)).digest('hex');
export const tableExists = (s, table) => !!s.get("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",table);
export const increment = (counter, name) => { counter[name] = (counter[name] ?? 0) + 1; };

export function quote(id) {
  if (!/^[a-z][a-z0-9_]*$/i.test(id)) throw Error('identifier');
  return '"' + id + '"';
}

// The incoming rows already have old column names. Ask the restored SQLite
// schema for its composite keys and parent relationships, including column order.
export function relation(s, table, rows = []) {
  const name = quote(table);
  const fields = s.all('PRAGMA table_info(' + name + ')');
  const columns = new Set(fields.map(f => f.name));
  const pk = fields.filter(f => f.pk).sort((a,b)=>a.pk-b.pk).map(f=>f.name);
  if (!pk.length) throw Error('missing key ' + table);
  const key = row => pk.map(k=>{
    if (row[k] == null) throw Error('null key ' + table);
    return row[k];
  });
  const where = pk.map(k=>quote(k)+'=?').join(' AND ');
  const expected = new Map();
  for (const row of rows) {
    const id = JSON.stringify(key(row));
    if (expected.has(id)) throw Error('ambiguous key ' + table);
    expected.set(id, row);
  }
  const find = row => expected.get(JSON.stringify(key(row)));
  const read = row => s.get('SELECT * FROM '+name+' WHERE '+where,...key(row));
  const parents = Map.groupBy(s.all('PRAGMA foreign_key_list('+name+')'), f=>f.id);
  function missingParent(row) {
    for (const refs of parents.values()) {
      const args = refs.map(r=>row[r.from]);
      if (args.some(x=>x==null)) continue;
      const clause = refs.map(r=>quote(r.to)+'=?').join(' AND ');
      if (!s.get('SELECT 1 FROM '+quote(refs[0].table)+' WHERE '+clause,...args)) return true;
    }
    return false;
  }
  function upsert(row) {
    const names = Object.keys(row);
    if (names.some(k=>!columns.has(k))) throw Error('unmapped field ' + table);
    const set = names.filter(k=>!pk.includes(k)).map(k=>quote(k)+'=excluded.'+quote(k));
    const update = set.length ? 'UPDATE SET '+set.join(',') : 'NOTHING';
    const sql = 'INSERT INTO '+name+'('+names.map(quote).join(',')+') VALUES('+names.map(()=>'?').join(',')+
      ') ON CONFLICT('+pk.map(quote).join(',')+') DO '+update;
    s.run(sql,...names.map(k=>row[k]));
  }
  const remove = row => s.run('DELETE FROM '+name+' WHERE '+where,...key(row));
  return { name, key, where, pk, find, read, remove, missingParent, upsert };
}

export function count(s, sql, ...args) {
  return s.get('SELECT count(*) n FROM ('+sql+')',...args).n;
}
