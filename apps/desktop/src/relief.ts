import { arcPath, polar } from "./space-map.ts";
import type { SliceSegment } from "./space-map.ts";

export const TILT = 32;
const radians = (degrees: number) => degrees * Math.PI / 180;

export function project(r: number, angle: number, h: number, k: number): string {
  if (k === 0) return polar(r, angle);
  const a = radians(angle);
  const t = radians(TILT * k);
  return `${(r * Math.sin(a)).toFixed(2)} ${(-r * Math.cos(a) * Math.cos(t) - h * k * Math.sin(t)).toFixed(2)}`;
}

function arc(r: number, a0: number, a1: number, h: number, k: number): string {
  const ry = (r * Math.cos(radians(TILT * k))).toFixed(2);
  return `A ${r} ${ry} 0 ${Math.abs(a1 - a0) > 180 ? 1 : 0} ${a1 >= a0 ? 1 : 0} ${project(r, a1, h, k)}`;
}

export function topPath(a0: number, a1: number, r0: number, r1: number, h: number, k: number): string {
  if (k === 0) return arcPath(a0, a1, r0, r1);
  a1 = Math.min(a1, a0 + 359.9);
  return `M ${project(r1, a0, h, k)} ${arc(r1, a0, a1, h, k)}`
    + ` L ${project(r0, a1, h, k)} ${arc(r0, a1, a0, h, k)} Z`;
}

export function wallPath(
  a0: number, a1: number, r0: number, r1: number, h: number, k: number, base = 0,
): string {
  if (h * k === 0 || a1 <= a0) return "";
  const top = base + h;
  a1 = Math.min(a1, a0 + 359.9);
  const parts: string[] = [];
  // Split at the ends of the visible half of each circular wall.
  for (let i = Math.floor((a0 - 90) / 180); 90 + i * 180 < a1; i++) {
    const start = Math.max(a0, 90 + i * 180);
    const end = Math.min(a1, 270 + i * 180);
    const r = i % 2 === 0 ? r1 : r0;
    if (r === 0 || start >= end) continue;
    parts.push(`M ${project(r, start, top, k)} ${arc(r, start, end, top, k)}`
      + ` L ${project(r, end, base, k)} ${arc(r, end, start, base, k)} Z`);
  }
  const endWall = (a: number) => `M ${project(r0, a, top, k)} L ${project(r1, a, top, k)}`
    + ` L ${project(r1, a, base, k)} L ${project(r0, a, base, k)} Z`;
  if (Math.sin(radians(a0)) < -1e-10) parts.push(endWall(a0));
  if (Math.sin(radians(a1)) > 1e-10) parts.push(endWall(a1));
  return parts.join(" ");
}

export function basePlate(k: number): { radius: string; side: string } {
  const t = radians(TILT * k);
  const radius = (300 * Math.cos(t)).toFixed(2);
  const bottom = (12 * k * Math.sin(t)).toFixed(2);
  return { radius, side: `M -300 0 A 300 ${radius} 0 0 0 300 0 V ${bottom} A 300 ${radius} 0 0 1 -300 ${bottom} Z` };
}

export function sliceHeight({ kind, tone }: SliceSegment): number {
  if (kind === "category") return 20;
  // Height shows whether a cache is picked, never its size. Size stays in the angle.
  const cache = tone === "hatch" || tone === "hatch-danger" ? 5 : tone === "selected" ? 40 : 14;
  return cache + (kind === "child" ? 5 : 0);
}

type Face = { a0: number; a1: number; r1: number; height: number };

function depth({ a0, a1 }: Face): number {
  const front = 180 + 360 * Math.ceil((a0 - 180) / 360);
  if (front <= a1) return 1;
  const distance = Math.min(a0 - (front - 360), front - a1);
  return -Math.cos(radians(180 - distance));
}

export function backToFront<T extends Face>(segments: readonly T[]): T[] {
  return segments.map(segment => ({ segment, depth: depth(segment) }))
    .sort((a, b) => a.depth - b.depth || a.segment.r1 - b.segment.r1 || a.segment.height - b.segment.height)
    .map(({ segment }) => segment);
}
