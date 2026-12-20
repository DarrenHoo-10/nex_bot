type Point = { x: number; y: number };
type Size = { width: number; height: number };
type Rect = Point & Size;
interface View { mode: "orb" | "bar" | "list" | "chat"; preview?: boolean; barWidth?: number; wide?: boolean; tucked?: boolean }
export function floatLayout(area: Rect, anchor: Point, chat: Size, view: View): { bounds: Rect; body: Rect; preview?: Rect; right: boolean; edge: boolean };
export function anchorForBody(area: Rect, body: Rect, snap: boolean): Point;
export function resizeFloat(area: Rect, start: Rect, edge: "nw" | "ne" | "sw" | "se", dx: number, dy: number): Rect;
