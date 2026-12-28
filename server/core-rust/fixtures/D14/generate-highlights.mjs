// Regenerate with Node 24 from this checkout. No runtime dependency on Node.
import { readFileSync, writeFileSync } from 'node:fs';
import { highlightFileSource } from '../../../personal-os/file-syntax.ts';

const original = readFileSync(new URL('../../../personal-os/file-syntax.ts', import.meta.url), 'utf8');
const catalog = JSON.parse(readFileSync(new URL('../../../../apps/apple/Packages/NexClientKit/Sources/NexClientKit/Resources/file-formats.json', import.meta.url)));
const dictionary = name => Object.fromEntries(Array.from(
  original.split('const ' + name + ': Record<string, string> = {')[1].split('};')[0].matchAll(/(\w+): "([^"]+)"/g),
  ([, lang, words]) => [lang, words],
));
const keywords = dictionary('keywords'), types = dictionary('types');
const special = {
  markup: 'prose " 🐾 <html lang="zh"><!-- 🐭 --><i x:y = \'x\'><![CDATA[<x>]]></i></html>',
  markdown: '# 🐾 标题\n- [test](page)\n1. `code`\n> quote',
  log: '2026-12-26T18:21:13 INFO WARN CRITICAL',
  diff: 'diff -u a b\n--- a\n+++ b\n@@ -1 +1\n-add\n+remove',
  ignore: '# header\n!cache/**', tex: '\\item hello % note', csv: '"a""b","🦀",2', tsv:'col\t2\t3',
  http:'get / HTTP/1.1\r\nX-Data: 1', lua:'--[[line\n]] [[raw]] -- x', sql:"SeLeCt 'a''b' -- c\n/* z */",
  haskell:'{- note -} -- two', fsharp:'(* hello *) // world', powershell:'<# x #> FuNcTiOn',
  vb:"Dim x 'note", lisp:'(defn x) ; note', asm:'a ; stop', erlang:'% 3', mermaid:'%% note\nflowchart',
  batch:'@REM 🦀\r\n:: comment\nECHO', json:'{"name" : "🧪","number":-1.3e+2}', jsonc:'{"x": 1 /* comment */}',
  ini:'[display]\nname = true ; yes', toml:'[[foo]]\nx.y = true', yaml:'a-key: true # comment',
  css:'a { color: 1; /* width */ }', scss:'$test: 1; // hi', make:'dist/%.o: x\n\tcmd',
  nginx:'key = value # hi', go:'`multi\nline`', typescript:'const x = `x\\`y`', python:"'''test\nstring'''"
};
const cases = [];
for (const syntax of [...new Set(catalog.formats.map(f => f.syntax))].sort()) {
  const words = [keywords[syntax], types[syntax], keywords[{typescript:'javascript',cpp:'c',objc:'c'}[syntax]]].filter(Boolean).join(' ');
  const source = ['🐭 中 ' + words, special[syntax] ?? '', 'true false nil None undefined 0x3_f 0b10 1_2.5e-3 123UL',
    '"🐾 \\"quoted" \'one\' `a\\`b`', '// line', '# note', '/* block\n🐭 */', '"""a\nb"""', 'x.y = false', '/* unfinished'].join('\r\n');
  cases.push({syntax, source, spans:highlightFileSource(syntax,source)});
}
writeFileSync(new URL('highlights.json',import.meta.url), '[\n' + cases.map(c => JSON.stringify(c)).join(',\n') + '\n]\n');
console.log(cases.length, 'syntaxes,', cases.reduce((n,c)=>n+c.spans.length,0), 'spans');
