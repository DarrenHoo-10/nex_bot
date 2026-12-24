import type { CoreStore } from "./store.ts";

// The offline estimate is conservative (about 1.5-2x too high for Chinese). Provider receipts
// calibrate it per model; once enough receipts exist and the ratio stays above the trust floor,
// capacity checks use the calibrated count too.
export const CALIBRATION = { alpha: 0.2, min: 0.3, max: 1.5, minEstimate: 2000, minSamples: 20, minTrustedRatio: 0.4 } as const;
export interface ModelScope { provider: string; endpoint: string; model: string }
export interface CalibrationState { ratio: number; samples: number; trusted: boolean }

const clamp = (value: number) => Math.min(CALIBRATION.max, Math.max(CALIBRATION.min, value));
/** Whether a model's calibration ratio has enough receipts and is not suspiciously low. */
export function isCalibrationTrusted(ratio: number, samples: number): boolean {
  return Number.isFinite(ratio) && ratio >= CALIBRATION.minTrustedRatio && Number.isFinite(samples) && samples >= CALIBRATION.minSamples;
}
/** EMA of real/estimate, seeded by the first sample and always kept within the clamp. */
export function nextRatio(previous: number | undefined, real: number, estimate: number): number {
  const sample = real / estimate;
  return clamp(previous === undefined ? sample : previous * (1 - CALIBRATION.alpha) + sample * CALIBRATION.alpha);
}

export class ModelCalibration {
  // Workers load this file through Node's strip-only TypeScript, which rejects parameter properties.
  private readonly store: Pick<CoreStore, "get" | "run">;
  constructor(store: Pick<CoreStore, "get" | "run">) { this.store = store; }
  /** Ratio, sample count and whether capacity checks may trust it. */
  state(scope: ModelScope): CalibrationState {
    const row = this.store.get("SELECT ratio,samples FROM model_calibration WHERE provider=? AND endpoint=? AND model=?", scope.provider, scope.endpoint, scope.model);
    if (!row) return { ratio: 1, samples: 0, trusted: false };
    const ratio = Number(row.ratio), samples = Number(row.samples);
    return { ratio, samples, trusted: isCalibrationTrusted(ratio, samples) };
  }
  /** 1 (no correction) until a receipt has been recorded. */
  ratio(scope: ModelScope): number {
    return this.state(scope).ratio;
  }
  /** Records one known-usage receipt; small requests and unusable counts are ignored. Returns the new ratio. */
  record(scope: ModelScope, real: number, estimate: number): number | undefined {
    if (!Number.isFinite(real) || real <= 0 || !Number.isFinite(estimate) || estimate < CALIBRATION.minEstimate) return undefined;
    const row = this.store.get("SELECT ratio FROM model_calibration WHERE provider=? AND endpoint=? AND model=?", scope.provider, scope.endpoint, scope.model);
    const ratio = nextRatio(row ? Number(row.ratio) : undefined, real, estimate);
    this.store.run("INSERT INTO model_calibration(provider,endpoint,model,ratio,samples,updated_at) VALUES(?,?,?,?,1,?) ON CONFLICT(provider,endpoint,model) DO UPDATE SET ratio=excluded.ratio,samples=samples+1,updated_at=excluded.updated_at", scope.provider, scope.endpoint, scope.model, ratio, Date.now());
    return ratio;
  }
}
