type Point = { x: number; y: number };
type Size = { width: number; height: number };
type Rect = Point & Size;
interface View { mode: "orb" | "list" | "chat"; preview?: boolean; cardHeight?: number; wide?: boolean }
export function floatLayout(area: Rect, anchor: Point, chat: Size, view: View): { bounds: Rect; body: Rect; preview?: Rect; card?: Rect; right: boolean; edge: boolean };
export function anchorForBody(area: Rect, body: Rect, snap: boolean): Point;
export function resizeFloat(area: Rect, start: Rect, edge: "nw" | "ne" | "sw" | "se", dx: number, dy: number): Rect;
