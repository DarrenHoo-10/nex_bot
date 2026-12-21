import type { LibraryCover } from "../../shared/memory-library";
import type { PlushId } from "../../shared/personal-appearance";

// Existing cover IDs remain stable, including books created on an older Core.
export const libraryCovers = {
  nex:    { companion: "blue",    binding: "#355bc7", ribbon: "#ff8252" },
  tech:   { companion: "iris",    binding: "#7544b9", ribbon: "#efa634" },
  work:   { companion: "green",   binding: "#167755", ribbon: "#ff9260" },
  invest: { companion: "green",   binding: "#175e56", ribbon: "#d99a2a" },
  read:   { companion: "petal",   binding: "#b8435a", ribbon: "#d6365d" },
  travel: { companion: "apricot", binding: "#b76422", ribbon: "#289b88" },
  me:     { companion: "apricot", binding: "#bc622b", ribbon: "#ed6751" },
  notes:  { companion: "slate",   binding: "#354967", ribbon: "#6098fc" },
} satisfies Record<LibraryCover, { companion: PlushId; binding: string; ribbon: string }>;
