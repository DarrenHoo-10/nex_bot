import type { PlushId } from "./personal-appearance.ts";

// Percentages relative to the square portrait, with the fur centered at its native aspect ratio.
export const plushArt: Record<PlushId, { name: string; x: number; y: number; width: number; tilt: number; tint: string }> = {
  blue: { name: "NexBot", x: 41.4, y: 54.2, width: 42, tilt: -9.4, tint: "#4579ff" },
  green: { name: "NexAgent", x: 45.53, y: 50.27, width: 42.1, tilt: 8.6, tint: "#23c590" },
  apricot: { name: "杏糖", x: 53, y: 55, width: 41, tilt: -5.7, tint: "#ffa40e" },
  iris: { name: "紫苏", x: 46, y: 56, width: 41, tilt: 4.9, tint: "#9655eb" },
  petal: { name: "桃桃", x: 52, y: 62, width: 38, tilt: 6.6, tint: "#ff7186" },
  slate: { name: "墨团", x: 54, y: 56, width: 41, tilt: -2, tint: "#52698c" },
};

export function plushEyes(id: PlushId) {
  return id === "green" ? "green-eyes" : "blue-eyes";
}
