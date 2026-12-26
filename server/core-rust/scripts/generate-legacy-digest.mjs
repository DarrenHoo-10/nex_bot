// node scripts/generate-legacy-digest.mjs (Node 24.18.0, full ICU 78.3).
// The canonical compatibility corpus is restricted to ASCII keys at all
// depths. Non-ASCII counterexamples live in separate known-difference tests.
// Load only the two pure helpers. Importing store.ts would also load SQLite,
// adapters and their dependencies. The locale is the only parameter we add.
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import { runInNewContext } from 'node:vm';

const source = readFileSync(new URL('../../personal-os/store.ts', import.meta.url), 'utf8');
const hashSource = source.match(/^export const hash = .*$/m)?.[0];
const canonicalSource = source.match(/^export function canonical\([^]*?^}/m)?.[0];
if (!hashSource || !canonicalSource?.includes('a.localeCompare(b)')) {
  throw new Error('Review the legacy helpers before regenerating the vectors');
}
const code = stripTypeScriptTypes(
  [hashSource, canonicalSource].map(s => s.replace(/^export /, '')).join('\n')
).replace('a.localeCompare(b)', 'a.localeCompare(b, locale)');
function legacy(locale) {
  if (Intl.Collator.supportedLocalesOf([locale]).length !== 1) throw new Error('Full ICU required');
  return runInNewContext(code + '\n;({ canonical, hash })', { createHash, locale });
}
const en = legacy('en-US');
const zh = legacy('zh-CN');
const { hash } = en;

const cases = [];
function asciiKeysOnly(value) {
  if (value === null || typeof value !== 'object') return true;
  return Object.entries(value).every(([key, child]) =>
    Buffer.byteLength(key) === key.length && asciiKeysOnly(child));
}
function add(name, input, overrides = []) {
  let value = JSON.parse(input);
  // These values exist in JS objects constructed by Core, not on a JSON wire.
  for (const { path, kind } of overrides) {
    const replacement = { undefined, nan: NaN, infinity: Infinity, negativeInfinity: -Infinity }[kind];
    if (path.length === 0) value = replacement;
    else {
      const parent = path.slice(0, -1).reduce((obj, key) => obj[key], value);
      parent[path.at(-1)] = replacement;
    }
  }
  if (!asciiKeysOnly(value)) throw new Error('Non-ASCII canonical fixture key in ' + name);
  const output = text => text === undefined ? null : [text, hash(text)];
  cases.push({ name, input, overrides, en: output(en.canonical(value)),
    zh: output(zh.canonical(value)), stringify: output(JSON.stringify(value)),
    pretty: output(JSON.stringify(value, null, 2)) });
}

for (const number of [
  '0', '-0', '-0.0', '1.0', '1.2300', '1e-6', '1e-7', '1e20', '1e21', '1.2e+21',
  '9007199254740991', '9007199254740992', '9007199254740993', '-9007199254740993',
  '9223372036854775807', '-9223372036854775808', '18446744073709551615',
  '18446744073709551616', '1000000000000000128', '123456789012345678901234567890',
  '1.7976931348623157e308', '2.2250738585072014e-308', '5e-324', '1e-400',
  '333333333.33333329', '0.30000000000000004', '0.1000000000000000055511151231257827021181583404541015625',
]) add('number-' + number, number);

for (const [name, value] of Object.entries({
  null: null, false: false, true: true, empty: '', array: [], object: {},
  control: Array.from({ length: 32 }, (_, i) => String.fromCharCode(i)).join(''),
  punctuation: '"\\/\b\f\n\r\t\u007f\u0085\u2028\u2029\uFEFF</script>😀',
  keys: { '\n': 1, 'a"b': 2, '\\': 3, '/': 4, '\u0000': 5, 'face': '🙂', '': 7 },
  casing: { ABC: 1, abc: 2, abC: 3, Abc: 4, aBc: 5, a_B: 6, a_b: 7, _A: 8, _a: 9 },
  ascii: Object.fromEntries(Array.from({length: 128}, (_, i) => [String.fromCharCode(i), i])),
  languages: { title: 'ひ カ 汉 漢 Я ß ss ی 한 ä i İ ı', content: ['最', '国', '😀'] },
  todo: { id: 't1', clientId: 'r17', action: 'start', nested: { task_id: '7', taskId: '8' } },
  group: ['create', { groupId: 'g', clientId: 'request', members: ['张', '李'] }],
  topic: { content: 'hello', options: { sourceContext: { name: '股票', code: 'a' }, audience: 'private' } },
  tool: { version: 1, callId: 'x', botId: 'b', taskId: 't', capability: 'example',
    targetId: 'device', arguments: { z: -1, a: [true, null], meta: { beta: 'β', 'A_1': 2 } } },
  missing: { botId: 'b', query: 'q' },
  explicitNull: { botId: 'b', document: null, query: 'q' },
})) add(name, JSON.stringify(value));

add('indices', '{"z":0,"10":10,"02":2,"2":2,"1":1,"0":0,"+3":3,"-0":4,"1e2":5,"4294967295":6,"4294967294":7,"000":8,"":9}');
add('duplicate', '{"z":1,"a":2,"z":3,"__proto__":4,"constructor":5}');
add('ties-first', '{"a\\u0000":1,"a":2,"b\\u0001":3,"b":4}');
add('ties-reversed', '{"a":2,"a\\u0000":1,"b":4,"b\\u0001":3}');
add('ties-index', '{"2\\u0000":1,"2":2}');
add('undefined-root', 'null', [{ path: [], kind: 'undefined' }]);
add('undefined-property', '{"botId":"b","document":null,"query":"q"}', [{ path: ['document'], kind: 'undefined' }]);
add('undefined-slots', '[null,1,null,{"a":null,"b":1},null]', [
  { path: [0], kind: 'undefined' }, { path: [2], kind: 'undefined' },
  { path: [3,'a'], kind: 'undefined' }, { path: [4], kind: 'undefined' },
]);
add('nonfinite', '[null,null,null]', ['nan','infinity','negativeInfinity'].map((kind, i) => ({ path: [i], kind })));

// Seeded, order-sensitive cases. Use raw decimal input in addition to the
// shortest decimals produced by JSON.stringify on the JS side.
const seed = 0x5e1a27c3;
let state = seed;
function random() {
  state ^= state << 13;
  state ^= state >>> 17;
  state ^= state << 5;
  return state >>> 0;
}
const pick = values => values[random() % values.length];
const keys = ['0', '1', '01', '10', '2', '3.0', 'A', 'a', 'b', 'a_1', 'aB', 'a_b', '_',
  'a-b', 'A:', 'AA', 'x2', 'x10', 'version', 'groupId', 'id', 'members', 'time', 'content', 'model',
  'B', 'z', 'Z', '1a', '1A', '~', 'x/y', 'x.y', 'a@b', 'c', '+', '$', '\t', ' id'];
const strings = [...keys, '成员', '时间', '内容', '模型', 'ñ', 'ß', 'Æ', 'é', 'π', 'я', 'か', '🤖', '🚀'];
function leaf() {
  switch (random() % 4) {
    case 0: return pick(['true', 'false', 'null', '-0', '1.0', '1e-7', '1e21']);
    case 1: return JSON.stringify(pick(strings) + '\n"\\/' + pick(strings));
    case 2: return String(random()) + '.' + random() + 'e' + (random() % 590 - 300);
    default: return JSON.stringify((random() | 0) * 2 ** ((random() % 1900) - 960));
  }
}
function nested(depth) {
  if (depth === 0) return leaf();
  const entries = [nested(depth - 1), leaf()];
  if (random() % 2) entries.push(leaf());
  if (random() % 3 === 0) return '[' + entries.join(',') + ']';
  return '{' + entries.map(v => JSON.stringify(pick(keys)) + ':' + v).join(',') + '}';
}
for (let i = 0; i < 256; i++) add('nested-' + i, nested(2 + random() % 4));

// Exercise the actual preview eligibility check and the outer compact tuple.
// No legacy canonical is run on these inputs, which may have arbitrary keys.
const previewSource = readFileSync(new URL('../../personal-os/file-preview.ts', import.meta.url), 'utf8');
const previewLimit = previewSource.match(/^const oldPreviewChars = .*$/m)?.[0];
const previewBody = previewSource.match(/^  let formatted: string [^]*?^  const revision = hash\(JSON\.stringify\(.*$/m)?.[0];
if (!previewLimit || !previewBody?.includes('JSON.stringify(JSON.parse(content), null, 2)')) {
  throw new Error('Review the file-preview.ts revision code');
}
const preview = runInNewContext(stripTypeScriptTypes([
  previewLimit, '(content, file) => {', 'const bot = true, truncated = false, name = "test.json";',
  previewBody, 'return { origin: file.origin, content, formatted, revision };', '}',
].join('\n')), { hash });
const previews = [
  '{"x":[[],{},true,null],"a":"keep  spaces"}',
  '{"最":1,"国":2,"list":[{"b":"😀","a":2}]}',
  '{"2":2,"10":10,"01":[-0.2,1e+21]}',
  '{"a":1.0,"b":-0}', '{"10":"ten","2":"two"}', '{"d":1,"d":2}', '{}',
].map(content => preview(content, { origin: 'bot-file' }));

const { node, icu, cldr, unicode } = process.versions;
const raw = ' \n直接哈希🔑\0e\u0301 ';
const metadata = { node, icu, cldr, unicode, locales: ['en-US', 'zh-CN'], seed,
  count: cases.length, raw: [raw, hash(raw)], previews };
const fixture = new URL('../crates/core-domain/tests/fixtures/legacy-digest.jsonl', import.meta.url);
writeFileSync(fixture, [metadata, ...cases].map(row => JSON.stringify(row)
  .replaceAll('\u2028', '\\u2028').replaceAll('\u2029', '\\u2029')).join('\n') + '\n');
console.log({ node, icu, cldr, unicode, cases: cases.length, previews: previews.length });
