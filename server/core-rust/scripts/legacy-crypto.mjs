// Run from server/core-rust with Node 24+. Only the legacy store methods
// and directory derivation are loaded. No service, vault file, env key or DB.
import { createCipheriv, createDecipheriv, createHmac, randomBytes } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import { runInNewContext } from 'node:vm';

const source = name => readFileSync(new URL('../../personal-os/' + name, import.meta.url), 'utf8');
const store = source('store.ts');
const encrypt = store.match(/^  encrypt\(secret: string\): string \{[^]*?^  }/m)?.[0];
const decrypt = store.match(/^  decrypt\(value: string\): string \{[^]*?^  }/m)?.[0];
const derive = source('workspaces.ts').match(/^ +const keyMaterial = createHmac\(.*$/m)?.[0];
if (!encrypt || !decrypt || !derive?.includes('nexbot-workspace-v1:')) {
  throw new Error('Review the legacy encryption helpers before using these fixtures');
}

const legacy = runInNewContext(stripTypeScriptTypes([
  'class Store {', encrypt, decrypt, '}',
  '(options, key) => {',
  '  if (key === null) return Object.assign(new Store(), options);',
  derive,
  '  return Object.assign(new Store(), { key: keyMaterial });',
  '}',
].join('\n')), { Buffer, createCipheriv, createDecipheriv, createHmac, randomBytes });

const options = { key: Buffer.alloc(32, 0x5a) };
const directory = '0123456789abcdef'.repeat(4);
if (process.argv[2] === '--generate') {
  // The original code selects a new IV each time. Only the inputs are fixed.
  const messages = ['', 'ascii', 'AAEC/w==', '中文🗝️\0\né e\u0301', '{"v":1,"item":"test","values":{"x":"值"}}'];
  const cases = [null, directory].map(key => {
    const vault = legacy(options, key);
    return {
      directory: key,
      messages: messages.map(text => ({ text, encrypted: vault.encrypt(text) })),
      // Out-of-contract negative case: a valid tag over non-text bytes.
      invalidUtf8: vault.encrypt(Buffer.from([0xff, 0x80])),
    };
  });
  const destination = new URL('../crates/core-domain/tests/fixtures/legacy-crypto.json', import.meta.url);
  writeFileSync(destination, JSON.stringify(cases, null, 2) + '\n');
} else if (process.argv[2] === '--roundtrip') {
  // The Rust integration test sends only synthetic messages via stdin.
  const cases = JSON.parse(readFileSync(0, 'utf8'));
  const replies = cases.map(({ directory, text, encrypted }) => {
    const vault = legacy(options, directory);
    if (vault.decrypt(encrypted) !== text) throw new Error('Rust ciphertext did not match');
    return vault.encrypt(text);
  });
  process.stdout.write(JSON.stringify(replies));
} else {
  throw new Error('Expected --generate or --roundtrip');
}
