import { colorOf, LOOKS } from "./category-look.ts";
import { arrive, MOVE } from "./motion.ts";

export interface Drop { angle: number; reach: number; size: number; categoryId: string; }

const categories = Array.from(LOOKS.keys());
const svg = "http://www.w3.org/2000/svg";
const shape = "M0 -8C3.5 -2 5 0 5 3a5 5 0 0 1-10 0c0-3 1.5-5 5-11z";

export function drops(count = 26): Drop[] {
  return Array.from({ length: count }, (_, i) => ({
    angle: i * 360 / count + (i * 47) % 11,
    reach: 178 + (i * 37) % 74,
    size: 4 + (i * 13) % 5,
    categoryId: categories[(i * 3) % categories.length],
  }));
}

export class Celebration {
  private readonly host: SVGSVGElement;
  private readonly check: SVGPathElement;
  private swirl?: Animation;
  private drawing?: Animation;
  private played = false;

  constructor(host: SVGSVGElement, check: SVGPathElement) {
    this.host = host;
    this.check = check;
    host.setAttribute("aria-hidden", "true");
    host.setAttribute("pointer-events", "none");
    check.setAttribute("pathLength", "1");
  }

  play(options: { animate: boolean; dark: boolean }): void {
    if (this.played) return;
    this.played = true;
    const dial = this.check.closest(".dial");
    if (!options.animate || dial?.classList.contains("is-still")) return;

    const water = dial?.querySelector(".water");
    if (water?.animate) {
      this.swirl = water.animate([
        { transform: "rotate(0deg) scale(1)", opacity: 1 },
        { transform: "rotate(180deg) scale(1.12)", opacity: 1, offset: .5 },
        { transform: "rotate(330deg) scale(.91)", opacity: 1, offset: .92 },
        { transform: "rotate(360deg) scale(.84)", opacity: 0 },
      ], { duration: 900, easing: "ease-in" });
    }

    if (typeof this.check.animate === "function") {
      this.drawing = this.check.animate(
        [{ strokeDashoffset: 1.1 }, { strokeDashoffset: 0 }],
        { duration: 450, easing: MOVE, delay: this.swirl ? 900 : 0, fill: "backwards" },
      );
    }

    for (const delay of [0, 180]) {
      const ring = document.createElementNS(svg, "circle");
      ring.setAttribute("class", "celebrate-ring");
      ring.setAttribute("r", "130");
      this.host.append(ring);
      arrive(ring, [
        { transform: "scale(1)", opacity: 0.5 },
        { transform: "scale(2.3)", opacity: 0 },
      ], 720, delay);
    }

    for (const { angle, reach, size, categoryId } of drops()) {
      const drop = document.createElementNS(svg, "path");
      drop.setAttribute("d", shape);
      drop.setAttribute("fill", colorOf(categoryId, options.dark));
      // Keep the resting pose even when Web Animations is unavailable.
      drop.setAttribute("transform", `rotate(${angle}) translate(0 -${reach}) scale(${size / 6})`);
      drop.setAttribute("opacity", "0.55");
      this.host.append(drop);
      const pose = (radius: number) =>
        `rotate(${angle}deg) translateY(-${radius}px) scale(${size / 6})`;
      arrive(drop, [
        { transform: pose(110), opacity: 1 },
        { transform: pose(reach), opacity: 0.55 },
      ], 900);
    }
  }

  clear(): void {
    if (!this.played) return;
    this.swirl?.cancel();
    this.swirl = undefined;
    this.drawing?.cancel?.();
    this.drawing = undefined;
    this.host.replaceChildren();
    this.played = false;
  }
}
