import type { ItemInfo, Risk } from "./events.ts";

const duration = 1600;
const travel = 1430;
const colors: Record<Risk, string> = { safe: "#f3f5f8", caution: "#ffc83d", danger: "#e5383b" };

export function playVortex(canvas: HTMLCanvasElement, items: readonly ItemInfo[], signal: AbortSignal): Promise<void> {
  if (signal.aborted || !items.length) return Promise.resolve();
  const context = canvas.getContext("2d", { alpha: false });
  if (!context) return Promise.resolve();
  const ctx = context;
  canvas.hidden = false;
  const width = canvas.clientWidth;
  const height = canvas.clientHeight;
  // Cap the raster workload, especially on high-DPI displays and software renderers.
  const pixels = Math.min(1, window.devicePixelRatio, 640 / width);
  canvas.width = Math.round(width * pixels);
  canvas.height = Math.round(height * pixels);
  const cx = width * .5;
  const cy = height * .52;
  const armRadius = Math.min(width * .39, height * .71);
  const arms = new Path2D();
  for (let arm = 0; arm < 3; arm++) {
    arms.moveTo(0, 0);
    for (let step = 1; step <= 48; step++) {
      const r = step / 48;
      const theta = arm * Math.PI * 2 / 3 + r * 6;
      arms.lineTo(Math.cos(theta) * r * armRadius, Math.sin(theta) * r * armRadius);
    }
  }
  const max = Math.min(68, items.length);
  const parts = Array.from({ length: max }, (_, index) => ({
    color: colors[items[Math.floor(index * items.length / max)].risk],
    distance: Math.min(width * .44, height * .76) * (.46 + (index % 13) * .044),
    theta: index * 2.39996,
    delay: 160 * index / max,
    halfWidth: (12 + index % 21) / 2,
  }));
  const pixelCenterX = cx * pixels;
  const pixelCenterY = cy * pixels;
  const surfaceWidth = canvas.width;
  const surfaceHeight = canvas.height;
  ctx.strokeStyle = "#ffc83d";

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
      ctx.resetTransform();
      ctx.fillStyle = "#1b1c21";
      ctx.fillRect(0, 0, surfaceWidth, surfaceHeight);
      const fade = Math.min(1, elapsed / 180, (duration - elapsed) / 250);
      const armAngle = elapsed * .003;
      const cos = Math.cos(armAngle) * pixels;
      const sin = Math.sin(armAngle) * pixels;
      ctx.setTransform(cos, sin * .62, -sin, cos * .62, pixelCenterX, pixelCenterY);
      ctx.globalAlpha = fade * .38;
      ctx.stroke(arms);

      // The site's flush uses delayed chips and accelerating elliptical orbits.
      for (let index = 0; index < parts.length; index++) {
        const part = parts[index];
        const k = Math.max(0, (elapsed - part.delay) / travel);
        if (k >= 1) continue;
        const distance = part.distance * (1 - k * k);
        part.theta += dt * (1.65 + 405 / (distance + 56));
        const scale = pixels * (1 - .9 * k * k);
        const angle = part.theta * .7 * k;
        const a = Math.cos(angle) * scale;
        const b = Math.sin(angle) * scale;
        const x = pixelCenterX + Math.cos(part.theta) * distance * pixels;
        const y = pixelCenterY + Math.sin(part.theta) * distance * .62 * pixels;
        ctx.setTransform(a, b, -b, a, x, y);
        ctx.globalAlpha = k > .82 ? (1 - k) / .18 : 1;
        ctx.fillStyle = part.color;
        ctx.fillRect(-part.halfWidth, -4, 2 * part.halfWidth, 8);
      }
      ctx.globalAlpha = 1;
      frame = requestAnimationFrame(draw);
    }
  });
}
