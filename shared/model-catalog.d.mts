export function openAiBase(endpoint: string): string;
export interface CatalogSettings { provider: string; endpoint: string; apiKey?: string }
export interface CatalogSettingsOptions { allowPrivate?: boolean }
export function catalogSettings(input: { provider?: unknown; endpoint?: unknown; apiKey?: unknown }, saved?: CatalogSettings, options?: CatalogSettingsOptions): CatalogSettings & { apiKey: string };
export function fetchModelCatalog(input: CatalogSettings, fetcher?: typeof fetch, options?: CatalogSettingsOptions): Promise<{ models: string[]; hasMore: boolean; names: Record<string, string> }>;
