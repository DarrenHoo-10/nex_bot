/**
 * Dedicated Mac-side mTLS gateway and route selector for a single migrated
 * formal account (`nxf1`).
 *
 * Isolation & security invariants:
 * - Default-OFF: refuses all requests (403) unless an authenticated,
 *   explicitly confirmed (`state === "active"`, `explicitSwitchConfirmed === true`)
 *   private routing manifest is verified from an independent 0700 owner-only
 *   directory using its 0600 single-link 32-byte `<workspaceKey>.route-key`.
 * - Never touches or overrides legacy single-account canary (`nxc1`, 18901),
 *   invite-only signup cohort (`nxc2`, 20006..24996), or unselected Node users
 *   (8799). Rejects startup if any email/phone hint or port collides.
 * - Preserves original domain TLSv1.3/mTLS, Host, CSRF/Origin, X-Real-IP, and
 *   internal-path boundaries.
 * - Never retries failed requests across backends (single-shot proxy, 502 on
 *   upstream failure) to eliminate dual execution.
 * - Email/phone are login-start routing hints ONLY, never authorization.
 *   Registration paths are always denied; old unprefixed Node tokens and
 *   `nxc1_`/`nxc2_` tokens are denied (old tokens stay on Node where durable
 *   freeze forces re-login / device re-auth).
 */

import https from 'node:https';
import http from 'node:http';
import {
  closeSync,
  constants,
  fstatSync,
  lstatSync,
  openSync,
  readdirSync,
  readFileSync,
  realpathSync,
} from 'node:fs';
import { createHash, createHmac, timingSafeEqual } from 'node:crypto';
import { isIP } from 'node:net';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

export const PUBLIC_HOST = 'bot.nexorai.com.cn';
export const PUBLIC_ORIGIN = 'https://' + PUBLIC_HOST;
export const ISSUER = 'https://user.nexorai.com.cn';
export const ROUTE_PREFIX = 'nxf1';
export const ROUTE_SIG_TAG = 'nex-route-v1';
export const MANIFEST_KIND = 'forward-single-account-route';
export const DEFAULT_GATE_PORT = 18907;
export const MIGRATED_EDGE_PORT_MIN = 25101;
export const MIGRATED_EDGE_PORT_MAX = 25999;
export const MAX_BODY_BYTES = 65536;
export const MAX_MANIFEST_BYTES = 65536;
export const MAX_SIG_BYTES = 4096;

const utf8 = new TextDecoder('utf-8', { fatal: true });
const sha256Hex = (data) => createHash('sha256').update(data).digest('hex');

const HEX64_RE = /^[0-9a-f]{64}$/;
const HEX32_RE = /^[0-9a-f]{32}$/;
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const NIL_UUID = '00000000-0000-0000-0000-000000000000';
const SAFE_DEC_RE = /^(?:0|[1-9][0-9]{0,15})$/;
const SLOT_RE = /^(?:000[1-9]|00[1-9][0-9]|0[1-9][0-9]{2})$/;
const NUM_RE = /-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/y;

const MARKER_F1_RE = /^nxf1_[a-zA-Z0-9_-]{43}$/;
const BEARER_USER_F1_RE = /^Bearer nxf1_[a-zA-Z0-9_-]{43}$/;
const BEARER_EXT_F1_RE = /^Bearer nbext_nxf1_[a-zA-Z0-9_-]{43}$/;
const SIGNAL_F1_RE = /^nbsig_nxf1_[a-zA-Z0-9_-]{43}$/;
const WS_PATHS = new Set([
  '/dcp/v1/connect',
  '/api/cli-agents/stream',
  '/api/computer/stream',
  '/api/dictation/stream',
]);
const DEVICE_BEARER_ONLY_PATHS = new Set([
  '/dcp/v1/connect',
  '/api/devices/hold-status',
]);
const FEISHU_F1_RE = /^\/feishu\/s\/nxf1_[a-zA-Z0-9_-]{22}$/;
const SITE_F1_RE = /^\/api\/cli-agents\/site\/nxf1_[a-zA-Z0-9_-]{43}\//;
const CLI_IMAGE_RE = /^\/api\/cli-agents\/images\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const TICKET_F1_RE = /^03[1-9][0-9]{12}\.[0-9a-f]{64}$/;
const HOOK_F1_RE = /^\/hooks\/github\/[0-9a-f]{8}-[0-9a-f]{4}-c[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const CLAIM_F1_RE = /^NXF1-?[A-Z2-9-]{12,14}$/i;
const PAIR_F1_RE = /^NXF1-?[A-Z2-9-]{8,9}$/i;

const REGISTER_PATHS = new Set([
  '/api/auth/email/continue',
  '/api/auth/register/code',
  '/api/auth/register',
]);
const BODY_PATHS = new Set([
  '/api/auth/start',
  '/api/auth/respond',
  '/api/auth/poll',
  '/api/session',
  '/api/devices/claim',
  '/api/ext/v1/pair',
]);
const ALLOWED_HEADERS = [
  'accept',
  'accept-language',
  'content-type',
  'content-length',
  'content-encoding',
  'range',
  'if-none-match',
  'if-modified-since',
  'last-event-id',
  'user-agent',
  'origin',
  'sec-fetch-site',
  'sec-fetch-mode',
  'sec-fetch-dest',
  'x-csrf-token',
  'x-request-id',
  'x-github-delivery',
  'x-github-event',
  'x-hub-signature-256',
  'x-github-hook-id',
];
const HOP_BY_HOP = [
  'transfer-encoding',
  'connection',
  'keep-alive',
  'upgrade',
  'proxy-authenticate',
  'proxy-authorization',
  'trailer',
  'te',
];

const EXPECTED_MANIFEST_KEYS = new Set([
  'version',
  'kind',
  'state',
  'explicitSwitchConfirmed',
  'issuer',
  'publicOrigin',
  'routePrefix',
  'workspaceKey',
  'generation',
  'shadowWid',
  'edgeWid',
  'appWid',
  'cutId',
  'cutEpoch',
  'coreSchemaVersion',
  'coreSeq',
  'runtimeSchemaVersion',
  'runtimeSeq',
  'edgePublicPort',
  'workspaceCoreId',
  'emailHintSha256',
  'phoneHintSha256',
  'requestProofSha256',
  'frozenProofSha256',
  'sourceSnapshotDigest',
  'shadowBatchId',
  'shadowCommitReceipt',
  'importSealDigest',
  'assetManifestSha256',
  'leaseProofDigest',
  'acceptanceDigest',
  'approvalTokenSha256',
  'generatedAtMs',
]);

function constantTimeHexEqual(a, b) {
  if (typeof a !== 'string' || typeof b !== 'string' || a.length !== b.length) return false;
  return timingSafeEqual(Buffer.from(a, 'ascii'), Buffer.from(b, 'ascii'));
}

export function parseStrictJson(text, { flatObjectOnly = false } = {}) {
  if (typeof text !== 'string') throw new SyntaxError('expected string');
  const len = text.length;
  let i = 0;
  function skipWs() {
    while (i < len) {
      const c = text.charCodeAt(i);
      if (c === 0x20 || c === 0x09 || c === 0x0a || c === 0x0d) i++;
      else break;
    }
  }
  function parseString() {
    if (text.charCodeAt(i) !== 0x22) throw new SyntaxError('expected string');
    i++;
    let out = '';
    while (i < len) {
      const c = text.charCodeAt(i);
      if (c === 0x22) {
        i++;
        return out;
      }
      if (c < 0x20) throw new SyntaxError('control character in string');
      if (c === 0x5c) {
        i++;
        if (i >= len) throw new SyntaxError('unterminated escape');
        const esc = text[i++];
        switch (esc) {
          case '"':
          case '\\':
          case '/':
            out += esc;
            break;
          case 'b':
            out += '\b';
            break;
          case 'f':
            out += '\f';
            break;
          case 'n':
            out += '\n';
            break;
          case 'r':
            out += '\r';
            break;
          case 't':
            out += '\t';
            break;
          case 'u': {
            const hex = text.slice(i, i + 4);
            if (!/^[0-9a-fA-F]{4}$/.test(hex)) throw new SyntaxError('invalid unicode escape');
            out += String.fromCharCode(parseInt(hex, 16));
            i += 4;
            break;
          }
          default:
            throw new SyntaxError('invalid escape');
        }
      } else {
        out += text[i++];
      }
    }
    throw new SyntaxError('unterminated string');
  }
  function parseNumber() {
    NUM_RE.lastIndex = i;
    const m = NUM_RE.exec(text);
    if (!m) throw new SyntaxError('invalid number');
    i = NUM_RE.lastIndex;
    return Number(m[0]);
  }
  function parseArray(depth) {
    if (depth > 8) throw new SyntaxError('max depth exceeded');
    i++;
    skipWs();
    const arr = [];
    if (i < len && text.charCodeAt(i) === 0x5d) {
      i++;
      return arr;
    }
    while (true) {
      arr.push(parseValue(depth + 1, false));
      skipWs();
      if (i < len && text.charCodeAt(i) === 0x5d) {
        i++;
        return arr;
      }
      if (i >= len || text.charCodeAt(i) !== 0x2c) throw new SyntaxError('expected comma or ]');
      i++;
      skipWs();
    }
  }
  function parseObject(depth, flat) {
    if (depth > 8) throw new SyntaxError('max depth exceeded');
    i++;
    skipWs();
    const obj = Object.create(null);
    if (i < len && text.charCodeAt(i) === 0x7d) {
      i++;
      return obj;
    }
    while (true) {
      if (i >= len || text.charCodeAt(i) !== 0x22) throw new SyntaxError('expected key');
      const key = parseString();
      if (Object.prototype.hasOwnProperty.call(obj, key)) throw new SyntaxError('duplicate key');
      skipWs();
      if (i >= len || text.charCodeAt(i) !== 0x3a) throw new SyntaxError('expected colon');
      i++;
      skipWs();
      if (flat && (text[i] === '{' || text[i] === '[')) {
        throw new SyntaxError('nested value forbidden');
      }
      obj[key] = parseValue(depth + 1, false);
      skipWs();
      if (i < len && text.charCodeAt(i) === 0x7d) {
        i++;
        return obj;
      }
      if (i >= len || text.charCodeAt(i) !== 0x2c) throw new SyntaxError('expected comma or }');
      i++;
      skipWs();
    }
  }
  function parseValue(depth, flat) {
    skipWs();
    if (i >= len) throw new SyntaxError('unexpected end');
    const ch = text[i];
    if (ch === '{') return parseObject(depth, flat);
    if (flat) throw new SyntaxError('expected flat object');
    if (ch === '[') return parseArray(depth);
    if (ch === '"') return parseString();
    if (ch === 't' && text.startsWith('true', i)) {
      i += 4;
      return true;
    }
    if (ch === 'f' && text.startsWith('false', i)) {
      i += 5;
      return false;
    }
    if (ch === 'n' && text.startsWith('null', i)) {
      i += 4;
      return null;
    }
    return parseNumber();
  }
  const value = parseValue(0, flatObjectOnly);
  skipWs();
  if (i !== len) throw new SyntaxError('trailing characters');
  return value;
}

function parseSafeIntToken(token, { positive = false } = {}) {
  if (!SAFE_DEC_RE.test(token)) throw Error('invalid integer token');
  const val = Number(token);
  const lo = positive ? 1 : 0;
  if (!Number.isSafeInteger(val) || val < lo) throw Error('integer token out of safe range');
  return val;
}

function checkSafeInt(val, { positive = false } = {}) {
  const lo = positive ? 1 : 0;
  if (typeof val !== 'number' || !Number.isSafeInteger(val) || val < lo) {
    throw Error('manifest integer out of safe range');
  }
  return val;
}

function checkNonNilUuid(val) {
  if (typeof val !== 'string' || !UUID_RE.test(val) || val === NIL_UUID) {
    throw Error('invalid non-nil lowercase UUID');
  }
  return val;
}

function checkHex64(val) {
  if (typeof val !== 'string' || !HEX64_RE.test(val)) {
    throw Error('invalid 64-hex digest');
  }
  return val;
}

function parseSignupEmailDigests(signupRoutesText) {
  const digests = new Set();
  if (signupRoutesText === null || signupRoutesText === undefined) return digests;
  const doc = parseStrictJson(signupRoutesText, { flatObjectOnly: false });
  if (
    !doc ||
    typeof doc !== 'object' ||
    Array.isArray(doc) ||
    doc.version !== 1 ||
    !Array.isArray(doc.routes) ||
    doc.routes.length > 999 ||
    Object.keys(doc).some((k) => k !== 'version' && k !== 'routes')
  ) {
    throw Error('invalid signup routes manifest');
  }
  for (const entry of doc.routes) {
    if (
      !entry ||
      typeof entry !== 'object' ||
      Array.isArray(entry) ||
      Object.keys(entry).length !== 2 ||
      typeof entry.slot !== 'string' ||
      !SLOT_RE.test(entry.slot) ||
      typeof entry.emailSha256 !== 'string' ||
      !HEX64_RE.test(entry.emailSha256)
    ) {
      throw Error('invalid signup route entry');
    }
    digests.add(entry.emailSha256);
  }
  return digests;
}

/**
 * Pure verification of `<workspaceKey>.route.sig` + `<workspaceKey>.route.json`
 * using the independent 32-byte `<workspaceKey>.route-key`, plus collision
 * checks against `nxc1` and `nxc2` signup routes.
 */
export function verifySignedRouteManifest({
  routeKey,
  manifestBytes,
  sigBytes,
  expectedWorkspaceKey,
  canaryEmailSha256 = null,
  canaryPhoneSha256 = null,
  signupRoutesText = null,
}) {
  checkHex64(expectedWorkspaceKey);
  if (!Buffer.isBuffer(routeKey) || routeKey.length !== 32) {
    throw Error('routeKey must be a 32-byte Buffer');
  }
  if (!Buffer.isBuffer(manifestBytes) || manifestBytes.length === 0 || manifestBytes.length > MAX_MANIFEST_BYTES) {
    throw Error('invalid manifestBytes length');
  }
  if (
    !Buffer.isBuffer(sigBytes) ||
    sigBytes.length === 0 ||
    sigBytes.length > MAX_SIG_BYTES ||
    sigBytes.includes(0x0d) ||
    sigBytes[sigBytes.length - 1] !== 0x0a
  ) {
    throw Error('invalid route signature framing');
  }
  for (const b of sigBytes) {
    if (b > 0x7f) throw Error('route signature must be ASCII');
  }
  const sigText = sigBytes.toString('ascii');
  const lines = sigText.slice(0, -1).split('\n');
  if (lines.length !== 2) throw Error('route signature must contain exactly two lines');
  const [line1, macHex] = lines;
  if (!line1 || line1.startsWith(' ') || line1.endsWith(' ') || line1.includes('  ') || !HEX64_RE.test(macHex)) {
    throw Error('malformed route signature');
  }
  const expectedMac = createHmac('sha256', routeKey).update(line1 + '\n', 'ascii').digest('hex');
  if (!constantTimeHexEqual(expectedMac, macHex)) {
    throw Error('route signature HMAC mismatch');
  }

  const parts = line1.split(' ');
  if (parts.length !== 16 || parts[0] !== ROUTE_SIG_TAG) throw Error('invalid route signature tag');
  const sigWk = checkHex64(parts[1]);
  if (sigWk !== expectedWorkspaceKey) throw Error('route signature workspaceKey mismatch');
  const sigGen = parts[2];
  if (!HEX32_RE.test(sigGen)) throw Error('invalid signature generation');
  const sigShadow = checkNonNilUuid(parts[3]);
  const sigEdge = checkNonNilUuid(parts[4]);
  const sigApp = checkNonNilUuid(parts[5]);
  const sigCut = checkNonNilUuid(parts[6]);
  const sigEpoch = parseSafeIntToken(parts[7], { positive: true });
  const sigCs = parseSafeIntToken(parts[8]);
  const sigCq = parseSafeIntToken(parts[9]);
  const sigRs = parseSafeIntToken(parts[10]);
  const sigRq = parseSafeIntToken(parts[11]);
  const sigPrefix = parts[12];
  const sigPort = parseSafeIntToken(parts[13], { positive: true });
  const sigState = parts[14];
  const sigManifestSha = checkHex64(parts[15]);

  const actualManifestSha = sha256Hex(manifestBytes);
  if (!constantTimeHexEqual(actualManifestSha, sigManifestSha)) {
    throw Error('route manifest SHA-256 mismatch');
  }

  const doc = parseStrictJson(utf8.decode(manifestBytes), { flatObjectOnly: false });
  if (!doc || typeof doc !== 'object' || Array.isArray(doc)) throw Error('invalid manifest object');
  const keys = Object.keys(doc);
  if (keys.length !== EXPECTED_MANIFEST_KEYS.size || keys.some((k) => !EXPECTED_MANIFEST_KEYS.has(k))) {
    throw Error('unexpected manifest keys');
  }
  if (
    doc.version !== 1 ||
    doc.kind !== MANIFEST_KIND ||
    doc.issuer !== ISSUER ||
    doc.publicOrigin !== PUBLIC_ORIGIN ||
    doc.routePrefix !== ROUTE_PREFIX
  ) {
    throw Error('invalid manifest header fields');
  }
  if (!['staged', 'active', 'revoked'].includes(doc.state)) throw Error('invalid manifest state');
  if (typeof doc.explicitSwitchConfirmed !== 'boolean') throw Error('invalid explicitSwitchConfirmed');
  if (doc.state === 'active') {
    if (!doc.explicitSwitchConfirmed) throw Error('active route requires explicitSwitchConfirmed');
    checkHex64(doc.approvalTokenSha256);
  } else if (doc.state === 'staged') {
    if (doc.explicitSwitchConfirmed || doc.approvalTokenSha256 !== null) {
      throw Error('staged route cannot carry explicit switch approval');
    }
  } else {
    if (doc.explicitSwitchConfirmed) throw Error('revoked route cannot assert explicit switch');
    if (doc.approvalTokenSha256 !== null) checkHex64(doc.approvalTokenSha256);
  }

  const ids = [
    checkNonNilUuid(doc.shadowWid),
    checkNonNilUuid(doc.edgeWid),
    checkNonNilUuid(doc.appWid),
    checkNonNilUuid(doc.cutId),
  ];
  if (new Set(ids).size !== 4) throw Error('manifest UUIDs must be pairwise distinct');

  const edgePort = checkSafeInt(doc.edgePublicPort, { positive: true });
  if (edgePort < MIGRATED_EDGE_PORT_MIN || edgePort > MIGRATED_EDGE_PORT_MAX) {
    throw Error('edgePublicPort outside dedicated migrated range');
  }
  if (
    typeof doc.workspaceCoreId !== 'string' ||
    doc.workspaceCoreId.length === 0 ||
    doc.workspaceCoreId.length > 128 ||
    doc.workspaceCoreId.trim() !== doc.workspaceCoreId ||
    doc.workspaceCoreId === 'personal' ||
    Array.from(doc.workspaceCoreId).some((ch) => {
      const code = ch.charCodeAt(0);
      return code <= 0x1f || code === 0x7f;
    })
  ) {
    throw Error('invalid workspaceCoreId');
  }

  const emailSha = checkHex64(doc.emailHintSha256);
  if (doc.phoneHintSha256 !== null) {
    checkHex64(doc.phoneHintSha256);
    if (doc.phoneHintSha256 === emailSha) throw Error('phone hint collides with email hint');
  }
  for (const f of [
    'workspaceKey',
    'requestProofSha256',
    'frozenProofSha256',
    'sourceSnapshotDigest',
    'shadowBatchId',
    'shadowCommitReceipt',
    'importSealDigest',
    'assetManifestSha256',
    'leaseProofDigest',
    'acceptanceDigest',
  ]) {
    checkHex64(doc[f]);
  }
  if (typeof doc.generation !== 'string' || !HEX32_RE.test(doc.generation)) {
    throw Error('invalid generation');
  }

  const cutEpoch = checkSafeInt(doc.cutEpoch, { positive: true });
  const coreSchema = checkSafeInt(doc.coreSchemaVersion);
  const coreSeq = checkSafeInt(doc.coreSeq);
  const rtSchema = checkSafeInt(doc.runtimeSchemaVersion);
  const rtSeq = checkSafeInt(doc.runtimeSeq);
  checkSafeInt(doc.generatedAtMs, { positive: true });

  if (
    doc.workspaceKey !== sigWk ||
    doc.generation !== sigGen ||
    doc.shadowWid !== sigShadow ||
    doc.edgeWid !== sigEdge ||
    doc.appWid !== sigApp ||
    doc.cutId !== sigCut ||
    cutEpoch !== sigEpoch ||
    coreSchema !== sigCs ||
    coreSeq !== sigCq ||
    rtSchema !== sigRs ||
    rtSeq !== sigRq ||
    doc.routePrefix !== sigPrefix ||
    edgePort !== sigPort ||
    doc.state !== sigState
  ) {
    throw Error('manifest fields mismatch signed route proof');
  }

  // Enforce non-collision with existing nxc1 canary and nxc2 signup routes.
  if (canaryEmailSha256 !== null) {
    checkHex64(canaryEmailSha256);
    if (emailSha === canaryEmailSha256) throw Error('migrated email collides with nxc1 canary');
  }
  if (canaryPhoneSha256 !== null) {
    checkHex64(canaryPhoneSha256);
    if (doc.phoneHintSha256 !== null && doc.phoneHintSha256 === canaryPhoneSha256) {
      throw Error('migrated phone collides with nxc1 canary');
    }
  }
  const signupDigests = parseSignupEmailDigests(signupRoutesText);
  if (signupDigests.has(emailSha)) {
    throw Error('migrated email collides with nxc2 signup slot');
  }

  const active = doc.state === 'active' && doc.explicitSwitchConfirmed === true;
  return Object.freeze({ active, manifest: Object.freeze({ ...doc }) });
}

function checkPrivateDir(dirPath) {
  if (typeof process.getuid !== 'function') throw Error('trusted private dir requires POSIX host');
  if (typeof dirPath !== 'string' || !path.isAbsolute(dirPath)) {
    throw Error('routeDir must be an absolute path');
  }
  let cur = dirPath;
  while (true) {
    const lst = lstatSync(cur);
    if (lst.isSymbolicLink()) throw Error('symlink forbidden in routeDir ancestry');
    const parent = path.dirname(cur);
    if (parent === cur) break;
    cur = parent;
  }
  const st = lstatSync(dirPath);
  if (!st.isDirectory() || st.uid !== process.getuid() || (st.mode & 0o7777) !== 0o700) {
    throw Error('routeDir must be owner-only 0700 directory');
  }
  if (realpathSync(dirPath) !== dirPath) throw Error('routeDir must be canonical');
}

function readPrivateFile(dirPath, filename, { maxBytes, exactBytes = null, allowReadOnly = false }) {
  if (
    typeof filename !== 'string' ||
    !filename ||
    filename.includes('/') ||
    filename.includes('\\') ||
    filename === '.' ||
    filename === '..'
  ) {
    throw Error('invalid private filename');
  }
  const full = path.join(dirPath, filename);
  const fd = openSync(full, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const info = fstatSync(fd);
    const mode = info.mode & 0o7777;
    const modeOk = allowReadOnly ? mode === 0o600 || mode === 0o400 : mode === 0o600;
    if (
      !info.isFile() ||
      info.uid !== process.getuid() ||
      !modeOk ||
      info.nlink !== 1 ||
      info.size > maxBytes
    ) {
      throw Error('unsafe private file metadata');
    }
    if (exactBytes !== null && info.size !== exactBytes) {
      throw Error('unexpected private key length');
    }
    const buf = readFileSync(fd);
    if (buf.length !== info.size || buf.length > maxBytes) {
      throw Error('private file size changed during read');
    }
    return buf;
  } finally {
    closeSync(fd);
  }
}

export function loadMigratedRouteFromDir({
  routeDir,
  workspaceKey,
  canaryEmailSha256 = null,
  canaryPhoneSha256 = null,
  signupRoutesText = null,
}) {
  checkHex64(workspaceKey);
  checkPrivateDir(routeDir);
  for (const name of readdirSync(routeDir)) {
    const full = path.join(routeDir, name);
    if (lstatSync(full).isSymbolicLink()) throw Error('symlink forbidden inside routeDir');
    if (name.endsWith('.route.json')) {
      const otherWk = name.slice(0, -'.route.json'.length);
      checkHex64(otherWk);
      if (otherWk !== workspaceKey) {
        const otherKey = readPrivateFile(routeDir, `${otherWk}.route-key`, {
          maxBytes: 32,
          exactBytes: 32,
        });
        const otherJson = readPrivateFile(routeDir, `${otherWk}.route.json`, {
          maxBytes: MAX_MANIFEST_BYTES,
        });
        const otherSig = readPrivateFile(routeDir, `${otherWk}.route.sig`, {
          maxBytes: MAX_SIG_BYTES,
        });
        const other = verifySignedRouteManifest({
          routeKey: otherKey,
          manifestBytes: otherJson,
          sigBytes: otherSig,
          expectedWorkspaceKey: otherWk,
        });
        if (other.manifest.state !== 'revoked') {
          throw Error('conflicting non-revoked migrated route present in routeDir');
        }
      }
    }
  }
  const routeKey = readPrivateFile(routeDir, `${workspaceKey}.route-key`, {
    maxBytes: 32,
    exactBytes: 32,
  });
  const manifestBytes = readPrivateFile(routeDir, `${workspaceKey}.route.json`, {
    maxBytes: MAX_MANIFEST_BYTES,
  });
  const sigBytes = readPrivateFile(routeDir, `${workspaceKey}.route.sig`, {
    maxBytes: MAX_SIG_BYTES,
  });
  return verifySignedRouteManifest({
    routeKey,
    manifestBytes,
    sigBytes,
    expectedWorkspaceKey: workspaceKey,
    canaryEmailSha256,
    canaryPhoneSha256,
    signupRoutesText,
  });
}

function normalizeCnPhone(value) {
  if (typeof value !== 'string') return null;
  const trimmed = value.trim();
  if (!/^\+?[0-9][0-9 ()-]{5,30}$/.test(trimmed)) return null;
  const raw = trimmed.replace(/[\s()-]/g, '');
  if (/^(?:\+|00)(?!86)/.test(raw)) return null;
  const m = raw.match(/^(?:\+86|0086|86)?(1[3-9][0-9]{9})$/);
  return m ? '+86' + m[1] : null;
}

/**
 * Create an HTTP + WebSocket request router for the single migrated formal
 * account (`nxf1`). Default-OFF when `loaded` is absent or inactive.
 */
export function createMigratedGateRouter(loaded, { targetHost = '127.0.0.1' } = {}) {
  const active =
    Boolean(loaded) &&
    loaded.active === true &&
    Boolean(loaded.manifest) &&
    loaded.manifest.state === 'active' &&
    loaded.manifest.explicitSwitchConfirmed === true;

  const manifest = active ? loaded.manifest : null;
  const allowedSetCookie = /^nex=(?:nxf1_[a-zA-Z0-9_-]{43})?;/;

  function matchesBodyRoute(reqPath, data) {
    if (!manifest || !data || Array.isArray(data) || typeof data !== 'object') return false;
    switch (reqPath) {
      case '/api/auth/start': {
        if (typeof data.account !== 'string') return false;
        if (
          data.method === undefined ||
          data.method === null ||
          data.method === '' ||
          data.method === 'password'
        ) {
          const norm = data.account.trim().toLowerCase();
          if (!norm || norm.length > 254) return false;
          return constantTimeHexEqual(sha256Hex(norm), manifest.emailHintSha256);
        }
        if (data.method === 'sms' && manifest.phoneHintSha256 !== null) {
          const phone = normalizeCnPhone(data.account);
          return phone !== null && constantTimeHexEqual(sha256Hex(phone), manifest.phoneHintSha256);
        }
        return false;
      }
      case '/api/auth/respond':
        return typeof data.bindingToken === 'string' && MARKER_F1_RE.test(data.bindingToken);
      case '/api/auth/poll':
        return (
          typeof data.transactionId === 'string' &&
          data.transactionId.trim().length > 0 &&
          data.transactionId.length <= 100 &&
          typeof data.bindingToken === 'string' &&
          MARKER_F1_RE.test(data.bindingToken)
        );
      case '/api/session':
        return typeof data.token === 'string' && MARKER_F1_RE.test(data.token);
      case '/api/devices/claim':
        return typeof data.code === 'string' && CLAIM_F1_RE.test(data.code.trim());
      case '/api/ext/v1/pair':
        return typeof data.code === 'string' && PAIR_F1_RE.test(data.code.trim());
      default:
        return false;
    }
  }

  return async function route(req, res, head) {
    const h = req.headers;
    const ws = head !== undefined;
    const url = req.url || '';
    const reqPath = url.split('?')[0];

    function deny(code = 403, extra) {
      if (res.destroyed) return;
      if (ws || res.headersSent) return res.destroy();
      res.writeHead(code, { 'cache-control': 'no-store', ...extra });
      res.end();
    }

    if (!manifest) return deny(403);

    const ip = h['x-real-ip'];
    if (
      !req.socket.authorized ||
      h.host !== PUBLIC_HOST ||
      h['x-forwarded-proto'] !== 'https' ||
      !isIP(ip) ||
      ip.startsWith('127.') ||
      ip === '::1' ||
      ip.toLowerCase().startsWith('::ffff:127.')
    ) {
      return deny(403);
    }
    if (
      !['GET', 'HEAD', 'POST', 'PUT', 'PATCH', 'DELETE'].includes(req.method) ||
      reqPath.includes('\\') ||
      reqPath.includes('//') ||
      /(?:%2e|%2f|%5c|(?:^|\/)\.{1,2}(?:$|\/))/i.test(reqPath)
    ) {
      return deny(403);
    }
    if (REGISTER_PATHS.has(reqPath)) return deny(403);
    if (/^\/api\/client\/(?:identity|login|downloads|update|installer)(?:\/|$)/i.test(reqPath)) {
      return deny(403);
    }
    if (/^\/api\/(?:internal|admin|local|bootstrap|initialize|desktop|control)(?:\/|$)/i.test(reqPath)) {
      return deny(403);
    }

    const readMethod = req.method === 'GET' || req.method === 'HEAD';
    const isBody = BODY_PATHS.has(reqPath);
    const isAuthCallback = reqPath === '/api/auth/callback';
    const isCallback =
      isAuthCallback || /^\/api\/connectors\/oauth\/(google|github)\/callback$/.test(reqPath);
    const isHook = HOOK_F1_RE.test(reqPath);
    const isSignal = reqPath === '/api/ext/v1/signal';
    const isScan = FEISHU_F1_RE.test(reqPath);
    const isSite = SITE_F1_RE.test(reqPath);
    const imageTickets = CLI_IMAGE_RE.test(reqPath)
      ? new URL(url, PUBLIC_ORIGIN).searchParams.getAll('ticket')
      : [];
    const isImageCap = imageTickets.length > 0;
    const isPing = reqPath === '/health';
    const allowOpaqueOrigin = isSite && !ws && readMethod && h.origin === 'null';
    if (h.origin !== undefined && h.origin !== PUBLIC_ORIGIN && !allowOpaqueOrigin) {
      return deny(403);
    }
    if (ws && (!WS_PATHS.has(reqPath) || req.method !== 'GET' || h.upgrade?.toLowerCase() !== 'websocket')) {
      return deny(403);
    }
    if (reqPath === '/dcp/v1/connect' && (!ws || url !== '/dcp/v1/connect')) {
      return deny(403);
    }
    if (reqPath === '/api/devices/hold-status' && (ws || req.method !== 'GET')) {
      return deny(403);
    }

    let raw;
    if (isBody) {
      if (ws || req.method !== 'POST' || h['content-encoding']) return deny(403);
      const declared = h['content-length'] !== undefined ? Number(h['content-length']) : NaN;
      if (Number.isFinite(declared) && declared > MAX_BODY_BYTES) return deny(413);
      const chunks = [];
      let total = 0;
      for await (const part of req) {
        if ((total += part.length) > MAX_BODY_BYTES) return deny(413);
        chunks.push(part);
      }
      raw = Buffer.concat(chunks);
      let parsed;
      try {
        parsed = parseStrictJson(utf8.decode(raw), { flatObjectOnly: true });
      } catch {
        return deny(400);
      }
      if (!matchesBodyRoute(reqPath, parsed)) return deny(403);
    } else if (isCallback) {
      const params = new URL(url, PUBLIC_ORIGIN).searchParams;
      const states = params.getAll('state');
      if (ws || req.method !== 'GET' || states.length !== 1 || (isAuthCallback && params.has('binding'))) {
        return deny(400);
      }
      if (!MARKER_F1_RE.test(states[0])) return deny(403);
    } else if (isHook) {
      if (ws || req.method !== 'POST' || !/^sha256=[a-f0-9]{64}$/i.test(h['x-hub-signature-256'] || '')) {
        return deny(401);
      }
    } else if (isSignal) {
      if (ws || req.method !== 'GET' || typeof h['x-nexbot-signal-key'] !== 'string' || !SIGNAL_F1_RE.test(h['x-nexbot-signal-key'])) {
        return deny(403);
      }
    } else if (isScan || isSite) {
      if (ws) return deny(403);
      if (!readMethod) return deny(405, { allow: 'GET, HEAD' });
    } else if (reqPath.startsWith('/api/cli-agents/site/')) {
      return deny(403);
    } else if (isImageCap) {
      if (ws) return deny(403);
      if (!readMethod) return deny(405, { allow: 'GET, HEAD' });
      if (imageTickets.length !== 1 || !TICKET_F1_RE.test(imageTickets[0])) return deny(403);
    } else if (isPing) {
      if (ws || req.method !== 'GET') return deny(403);
    } else if (!reqPath.startsWith('/api/') && reqPath !== '/dcp/v1/connect') {
      return deny(403);
    }

    const headers = { host: PUBLIC_HOST, 'x-real-ip': ip, 'x-forwarded-proto': 'https' };
    for (const k of ALLOWED_HEADERS) {
      if (h[k] !== undefined) headers[k] = h[k];
    }
    if (isSignal) headers['x-nexbot-signal-key'] = h['x-nexbot-signal-key'];

    if (!(isBody || isCallback || isHook || isSignal || isPing || isScan || isSite || isImageCap)) {
      const isDeviceBearerOnly = DEVICE_BEARER_ONLY_PATHS.has(reqPath);
      const isExtApi = reqPath.startsWith('/api/ext/v1/');
      if (h.authorization !== undefined) {
        if (typeof h.authorization !== 'string') return deny(403);
        const validBearer = isExtApi
          ? BEARER_EXT_F1_RE.test(h.authorization)
          : BEARER_USER_F1_RE.test(h.authorization);
        if (!validBearer) return deny(403);
        headers.authorization = h.authorization;
      } else if (!isDeviceBearerOnly && !isExtApi && h.cookie) {
        const cookies = h.cookie
          .split(';')
          .map((s) => s.trim())
          .filter((s) => s.startsWith('nex='));
        if (cookies.length !== 1 || !MARKER_F1_RE.test(cookies[0].slice(4))) {
          return deny(403);
        }
        headers.cookie = cookies[0];
      } else {
        return deny(403);
      }
    }

    if (raw) headers['content-length'] = String(raw.length);
    if (ws) {
      headers.connection = 'Upgrade';
      headers.upgrade = 'websocket';
      for (const k of ['sec-websocket-key', 'sec-websocket-version', 'sec-websocket-protocol']) {
        if (h[k]) headers[k] = h[k];
      }
    }

    // Single-shot forward to the migrated account's isolated Rust G loopback
    // port. Never retry across backends on error.
    const out = http.request({
      host: targetHost,
      port: manifest.edgePublicPort,
      path: url,
      method: req.method,
      headers,
      agent: false,
    });
    out.on('error', () => deny(502));
    res.on('error', () => out.destroy());
    res.on('close', () => out.destroy());
    req.on('aborted', () => out.destroy());
    out.on('upgrade', (up, sock, rest) => {
      if (!ws || up.statusCode !== 101) {
        sock.destroy();
        return res.destroy();
      }
      let response =
        'HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n';
      for (const key of ['sec-websocket-accept', 'sec-websocket-protocol']) {
        if (up.headers[key]) response += `${key}: ${up.headers[key]}\r\n`;
      }
      res.write(response + '\r\n');
      if (rest.length) res.write(rest);
      if (head.length) sock.write(head);
      sock.on('error', () => res.destroy());
      sock.on('close', () => res.destroy());
      res.on('close', () => sock.destroy());
      sock.pipe(res).pipe(sock);
    });
    out.on('response', (up) => {
      if (ws) {
        up.resume();
        return deny(403);
      }
      const reply = {
        ...up.headers,
        'x-nexbot-core': 'rust-forward',
        'cache-control': 'private, no-store',
      };
      for (const k of HOP_BY_HOP) delete reply[k];
      if (reply['set-cookie']?.some((c) => !allowedSetCookie.test(c))) {
        up.destroy();
        return deny(502);
      }
      res.writeHead(up.statusCode, reply);
      up.on('error', () => res.destroy());
      up.pipe(res);
    });
    if (raw || ws) out.end(raw);
    else req.pipe(out);
  };
}

function readOptionalPrivateText(dirPath, filename, maxBytes) {
  try {
    return utf8
      .decode(readPrivateFile(dirPath, filename, { maxBytes, allowReadOnly: true }))
      .trim();
  } catch (err) {
    if (err && err.code === 'ENOENT') return null;
    throw err;
  }
}

function startServer() {
  const routeDir = process.env.NEX_FORWARD_ROUTE_DIR;
  const envCoreWk = process.env.CORE_FORWARD_WORKSPACE_KEY || null;
  const envNexWk = process.env.NEX_FORWARD_WORKSPACE_KEY || null;
  if (envCoreWk && envNexWk && envCoreWk !== envNexWk) {
    throw Error('conflicting CORE_FORWARD_WORKSPACE_KEY and NEX_FORWARD_WORKSPACE_KEY');
  }
  if (process.env.CORE_CANARY_SLOT || process.env.CORE_CANARY_WORKSPACE_KEY) {
    throw Error('migrated forward gate must not share canary env vars');
  }
  const workspaceKey = envCoreWk || envNexWk;
  const tlsDir = process.env.NEX_FORWARD_TLS_DIR;
  const canaryRelayDir = process.env.NEX_CANARY_RELAY_DIR || null;
  const listenPort = Number(process.env.NEX_FORWARD_GATE_PORT || DEFAULT_GATE_PORT);
  if (!Number.isInteger(listenPort) || (listenPort !== DEFAULT_GATE_PORT && listenPort !== 18908)) {
    throw Error('invalid migrated gate listen port');
  }
  if (!tlsDir) throw Error('missing NEX_FORWARD_TLS_DIR');
  checkPrivateDir(tlsDir);

  let canaryEmailSha256 = null;
  let canaryPhoneSha256 = null;
  let signupRoutesText = null;
  if (canaryRelayDir) {
    checkPrivateDir(canaryRelayDir);
    canaryEmailSha256 = readOptionalPrivateText(canaryRelayDir, 'account.sha256', 128);
    canaryPhoneSha256 = readOptionalPrivateText(canaryRelayDir, 'phone.sha256', 128);
    signupRoutesText = readOptionalPrivateText(canaryRelayDir, 'signup-routes.json', 256 * 1024);
  }

  const loaded =
    routeDir && workspaceKey
      ? loadMigratedRouteFromDir({
          routeDir,
          workspaceKey,
          canaryEmailSha256,
          canaryPhoneSha256,
          signupRoutesText,
        })
      : null;

  const tls = {
    key: readPrivateFile(tlsDir, 'mac.key', { maxBytes: 32 * 1024, allowReadOnly: true }),
    cert: readPrivateFile(tlsDir, 'mac.crt', { maxBytes: 32 * 1024, allowReadOnly: true }),
    ca: readPrivateFile(tlsDir, 'seoul.crt', { maxBytes: 32 * 1024, allowReadOnly: true }),
    requestCert: true,
    rejectUnauthorized: true,
    minVersion: 'TLSv1.3',
  };
  const route = createMigratedGateRouter(loaded);
  const dispatch = (...args) => route(...args).catch(() => args[1].destroy());
  const server = https.createServer(tls, dispatch);
  server.on('upgrade', dispatch);
  server.maxConnections = 256;
  server.listen(listenPort, '127.0.0.1');
}

const isEntry =
  process.argv[1] &&
  pathToFileURL(realpathSync(process.argv[1])).href ===
    pathToFileURL(realpathSync(fileURLToPath(import.meta.url))).href;
if (isEntry) {
  startServer();
}
