import type { ItemInfo, Risk } from "./events.ts";

const duration = 1600;
const travel = 1430;
const colors: Record<Risk, string> = { safe: "#f3f5f8", caution: "#ffc83d", danger: "#e5383b" };

export function playVortex(canvas: HTMLCanvasElement, items: readonly ItemInfo[], signal: AbortSignal): Promise<void> {
  if (signal.aborted || !items.length) return Promise.resolve();
  const context = canvas.getContext("2d");
  if (!context) return Promise.resolve();
  const ctx = context;
  canvas.hidden = false;
  const width = canvas.clientWidth;
  const height = canvas.clientHeight;
  const dpr = Math.min(2, window.devicePixelRatio);
  canvas.width = Math.round(width * dpr);
  canvas.height = Math.round(height * dpr);
  const cx = width * .5;
  const cy = height * .52;
  const armRadius = Math.min(width * .39, height * .71);
  const arms = Array.from({ length: 3 }, (_, arm) =>
    Array.from({ length: 48 }, (_, step) => {
      const r = (step + 1) / 48;
      const theta = arm * Math.PI * 2 / 3 + r * 6;
      return { x: Math.cos(theta) * r * armRadius, y: Math.sin(theta) * r * armRadius };
    }));
  const max = Math.min(68, items.length);
  const parts = Array.from({ length: max }, (_, index) => ({
    color: colors[items[Math.floor(index * items.length / max)].risk],
    distance: Math.min(width * .44, height * .76) * (.46 + (index % 13) * .044),
    theta: index * 2.39996,
    delay: 160 * index / max,
    width: 12 + index % 21,
  }));

  return new Promise(resolve => {
    let first: number | undefined;
    let last: number | undefined;
    let frame = requestAnimationFrame(draw);
    signal.addEventListener("abort", finish, { once: true });

    function finish() {
      cancelAnimationFrame(frame);
      signal.removeEventListener("abort", finish);
      canvas.hidden = true;
      resolve();
    }

    function draw(now: number) {
      first ??= now;
      const elapsed = now - first;
      if (elapsed >= duration) {
        finish();
        return;
      }
      const dt = Math.min(50, now - (last ?? now)) / 1000;
      last = now;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, width, height);
      const fade = Math.min(1, elapsed / 180, (duration - elapsed) / 250);
      const armAngle = elapsed * .003;
      const cos = Math.cos(armAngle);
      const sin = Math.sin(armAngle);
      ctx.strokeStyle = "#ffc83d";
      ctx.globalAlpha = fade * .38;
      for (const arm of arms) {
        ctx.beginPath();
        ctx.moveTo(cx, cy);
        for (const { x, y } of arm) {
          ctx.lineTo(cx + x * cos - y * sin, cy + (x * sin + y * cos) * .62);
        }
        ctx.stroke();
      }

      // The site's flush uses delayed chips and accelerating elliptical orbits.
      for (const part of parts) {
        const k = Math.max(0, (elapsed - part.delay) / travel);
        if (k >= 1) continue;
        const distance = part.distance * (1 - k * k);
        part.theta += dt * (1.65 + 405 / (distance + 56));
        const scale = dpr * (1 - .9 * k * k);
        const angle = part.theta * .7 * k;
        const a = Math.cos(angle) * scale;
        const b = Math.sin(angle) * scale;
        const x = cx + Math.cos(part.theta) * distance;
        const y = cy + Math.sin(part.theta) * distance * .62;
        ctx.setTransform(a, b, -b, a, x * dpr, y * dpr);
        ctx.globalAlpha = k > .82 ? (1 - k) / .18 : 1;
        ctx.fillStyle = part.color;
        ctx.fillRect(-part.width / 2, -4, part.width, 8);
      }
      ctx.globalAlpha = 1;
      frame = requestAnimationFrame(draw);
    }
  });
}
