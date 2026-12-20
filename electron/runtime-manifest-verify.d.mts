export const RUNTIME_MANIFEST_FILENAME: "runtime-manifest.json";
export const RUNTIME_ANCHOR_FILENAME: "runtime-manifest.anchor.json";

export interface RuntimeManifestAnchor {
  version: 1;
  appVersion: string;
  platform: string;
  arch: string;
  rootDigest: string;
  signed: boolean;
}

export interface RuntimeManifestData {
  version: 1;
  appVersion: string;
  platform: string;
  arch: string;
  generatedAt?: string;
  files: Record<string, { sha256: string; size: number }>;
  rootDigest: string;
}

export function loadTrustedRuntimeAnchor(
  anchorPath?: string,
): { ok: true; anchor: RuntimeManifestAnchor } | { ok: false; error: string };

export function requiredRuntimeFilesForPlatform(platform?: NodeJS.Platform): string[];

export function verifyRuntimeDirectoryTrusted(
  runtimeDir: string,
  options?: {
    expectedPlatform?: string;
    expectedArch?: string;
    expectedRootDigest?: string;
    requiredFiles?: string[];
  },
): { ok: true; manifest: RuntimeManifestData } | { ok: false; error: string };

export function stageRuntimeAtomicallyTrusted(
  sourceDir: string,
  targetDir: string,
  options?: {
    installDir?: string;
    expectedPlatform?: string;
    expectedArch?: string;
    expectedRootDigest?: string;
    requiredFiles?: string[];
  },
): { targetDir: string; manifest: RuntimeManifestData; reused: boolean };
