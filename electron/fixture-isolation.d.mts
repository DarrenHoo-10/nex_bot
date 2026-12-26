export declare const FIXTURE_MARKER: string;

export declare function resolveRealOrAncestor(targetPath: string): string;
export declare function isPrivateOrigin(value: string): boolean;
export declare function assertFixtureChildPathSafe(
  baseDir: string,
  childPath: string,
  options?: { allowEqual?: boolean; platform?: NodeJS.Platform },
): void;
export declare function assertFixtureTreeSafe(rootDir: string, maxEntries?: number): void;
export declare function resolveFixtureUserData(input: {
  profile?: string;
  tmpDir: string;
  appDataDir: string;
  pid?: number;
  platform?: NodeJS.Platform;
}): { effectiveUserData: string; fixtureHadMarker: boolean };
