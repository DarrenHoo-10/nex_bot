// Zero-network-dependency environment loader and pure types for memory retrieval models.
// Kept separate from retrieval-config.ts so service.js never statically imports net-guard.ts or undici.

export interface EmbeddingSettings {
  baseUrl: string;
  model: string;
  dimensions?: number;
  apiKey?: string;
  /** When true, outbound embedding requests enforce HTTPS and DNS-pinned public IP checks. */
  restrictPrivateNetwork?: boolean;
}

export type RerankFormat = "cohere" | "tei";

export interface RerankSettings {
  format: RerankFormat;
  baseUrl: string;
  model: string;
  apiKey?: string;
  /** When true, outbound rerank requests enforce HTTPS and DNS-pinned public IP checks. */
  restrictPrivateNetwork?: boolean;
}

export interface RetrievalDefaults {
  embedding?: EmbeddingSettings;
  rerank?: RerankSettings;
}

export const MAX_EMBEDDING_DIMENSIONS = 8192;

/** Server defaults from the environment (`/etc/nexbot/core.env` in production); invalid or partial settings count as none. */
export function retrievalDefaultsFromEnvironment(env: NodeJS.ProcessEnv = process.env): RetrievalDefaults {
  const value = (name: string) => env[name]?.trim() || undefined;
  const url = (name: string) => {
    const raw = value(name);
    if (!raw) return;
    try {
      const parsed = new URL(raw);
      return ["http:", "https:"].includes(parsed.protocol) && !parsed.username && !parsed.password
        ? raw.replace(/\/+$/, "")
        : undefined;
    } catch {
      return undefined;
    }
  };
  const defaults: RetrievalDefaults = {};
  const embeddingUrl = url("NEX_EMBEDDINGS_BASE_URL"), embeddingModel = value("NEX_EMBEDDINGS_MODEL");
  if (embeddingUrl && embeddingModel) {
    const dimensions = Number(value("NEX_EMBEDDINGS_DIMENSIONS"));
    defaults.embedding = {
      baseUrl: embeddingUrl,
      model: embeddingModel,
      ...(Number.isSafeInteger(dimensions) && dimensions > 0 && dimensions <= MAX_EMBEDDING_DIMENSIONS ? { dimensions } : {}),
      ...(value("NEX_EMBEDDINGS_API_KEY") ? { apiKey: value("NEX_EMBEDDINGS_API_KEY") } : {}),
    };
  }
  const rerankUrl = url("NEX_RERANK_BASE_URL"), format = value("NEX_RERANK_FORMAT") ?? "cohere", rerankModel = value("NEX_RERANK_MODEL") ?? "";
  if (rerankUrl && (format === "cohere" || format === "tei") && (format === "tei" || rerankModel)) {
    defaults.rerank = {
      format,
      baseUrl: rerankUrl,
      model: rerankModel,
      ...(value("NEX_RERANK_API_KEY") ? { apiKey: value("NEX_RERANK_API_KEY") } : {}),
    };
  }
  return defaults;
}
