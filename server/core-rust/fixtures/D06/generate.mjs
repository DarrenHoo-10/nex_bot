// Generate the D06 allowlist from the original declarations, including
// device.wake, without loading the rest of the legacy runtime.
import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import { runInNewContext } from 'node:vm';

const read = p => execFileSync('git', ['show', 'origin/dev:' + p + '.ts'], { encoding: 'utf8' });
const policy = read('server/personal-os/policy');
const declarations = [
  read('shared/personal-groups').match(/^export const groupActions = [^]*?as const;/m)?.[0],
  ...read('shared/personal-capabilities').match(/^export const universal\w+ = .*$/gm),
  ...policy.match(/^(?:export )?const (?:actions|basicActions|skillMutationActions) = .*$/gm),
  read('server/personal-os/skills').match(/^const catalog = [^]*?^\];/m)?.[0],
];
const code = stripTypeScriptTypes(declarations.join('\n').replaceAll('export ', ''));
const data = runInNewContext(code + '\n;({ actions, basicActions, universalActions, skills: catalog })');
writeFileSync(new URL('./catalog.json', import.meta.url), JSON.stringify(data, null, 2) + '\n');
