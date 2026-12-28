import { colorOf, LOOKS } from "./category-look.ts";
import { ARRIVE, MOVE } from "./motion.ts";

export interface Drop { angle: number; reach: number; size: number; categoryId: string; }

const categories = Array.from(LOOKS.keys());
const svg = "http://www.w3.org/2000/svg";
const shape = "M-1 0a1 1 0 1 0 2 0a1 1 0 1 0-2 0";

export function drops(count = 26): Drop[] {
  return Array.from({ length: count }, (_, i) => ({
    angle: i * 360 / count + (i * 47) % 11,
    reach: 207 + (i * 43) % 76,
    size: 4 + (i * 13) % 8,
    categoryId: categories[(i * 3) % categories.length],
  }));
}

export class Celebration {
  private readonly host: SVGElement;
  private readonly check: SVGPathElement;
  private readonly moves: Animation[] = [];
  private readonly chart: Element | null;
  private readonly still: Element | null;
  private played = false;

  constructor(host: SVGElement, check: SVGPathElement) {
    this.host = host;
    this.check = check;
    this.chart = host.closest(".chart-box");
    this.still = this.chart?.querySelector(".still-drops") ?? null;
    host.setAttribute("aria-hidden", "true");
    host.setAttribute("pointer-events", "none");
    check.setAttribute("pathLength", "1");
  }

  play(options: { animate: boolean; dark: boolean }): void {
    const dial = this.check.closest(".dial");
    const animate = options.animate && !dial?.classList.contains("is-still");
    if (!animate) this.chart?.classList.remove("polish");
    if (this.played) return;
    this.played = true;
    this.chart?.classList.add("wet");
    if (!animate) {
      if (this.still) this.beads(this.still, options.dark, false);
      return;
    }
    this.chart?.classList.add("polish");

    const water = dial?.querySelector(".water");
    const band = water?.querySelector(".water__band") ?? water;
    if (band?.animate) {
      this.moves.push(band.animate([
        { transform: "rotate(0deg) scale(1)", opacity: 1 },
        { transform: "rotate(180deg) scale(1.12)", opacity: 1, offset: .5 },
        { transform: "rotate(330deg) scale(.91)", opacity: 1, offset: .92 },
        { transform: "rotate(360deg) scale(.84)", opacity: 0 },
      ], { duration: 900, easing: "ease-in" }));
    }

    if (typeof this.check.animate === "function") {
      this.moves.push(this.check.animate(
        [{ strokeDashoffset: 1.1 }, { strokeDashoffset: 0 }],
        { duration: 450, easing: MOVE, delay: water ? 900 : 0, fill: "backwards" },
      ));
    }

    for (const delay of [0, 180]) {
      const ring = document.createElementNS(svg, "circle");
      ring.setAttribute("class", "celebrate-ring");
      ring.setAttribute("r", "130");
      this.host.append(ring);
      if (ring.animate) this.moves.push(ring.animate([
        { transform: "scale(1)", opacity: .6 },
        { transform: "scale(2.2)", opacity: 0 },
      ], { duration: 720, delay, easing: ARRIVE, fill: "backwards" }));
    }
    this.beads(this.host, options.dark, true);
  }

  private beads(layer: Element, dark: boolean, animate: boolean): void {
    for (const { angle, reach, size, categoryId } of drops()) {
      const drop = document.createElementNS(svg, "path");
      const radians = angle * Math.PI / 180;
      const x = Math.sin(radians) * reach;
      const y = -Math.cos(radians) * reach;
      drop.setAttribute("d", shape);
      drop.setAttribute("fill", colorOf(categoryId, dark));
      drop.setAttribute("transform", `translate(${x} ${y}) scale(${size})`);
      layer.append(drop);
      if (!animate || !drop.animate) continue;
      const pose = (distance: number, scale: number) =>
        `translate(${x * distance}px, ${y * distance}px) scale(${size * scale})`;
      this.moves.push(drop.animate([
        { transform: pose(.65, .4), opacity: 0 },
        { transform: pose(1, 1.12), opacity: 1, offset: .74 },
        { transform: pose(1, 1), opacity: 1 },
      ], { duration: 900, delay: 1070 + x * .6, easing: ARRIVE, fill: "backwards" }));
    }
  }

  clear(): void {
    if (!this.played) return;
    for (const move of this.moves) move.cancel();
    this.moves.length = 0;
    this.chart?.classList.remove("wet", "polish");
    this.still?.replaceChildren();
    this.host.replaceChildren();
    this.played = false;
  }
}
