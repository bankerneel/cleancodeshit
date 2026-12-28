// The round button leans a little toward the pointer, like a real key under a
// finger. Two CSS variables carry the angles; the style sheet does the rest.

const MOST = 9;

/** Degrees to turn, for a pointer at x and y from the middle, each -1 to 1. */
export function leanAt(x: number, y: number): { x: number; y: number } {
  const inside = (part: number) => Math.max(-1, Math.min(1, Number.isFinite(part) ? part : 0));
  return { x: -inside(y) * MOST, y: inside(x) * MOST };
}

export function leanToPointer(button: HTMLElement, still: () => boolean): void {
  let last = "";
  const set = (x: number, y: number) => {
    if (last === (last = `${x.toFixed(1)} ${y.toFixed(1)}`)) return;
    button.style.setProperty("--lean-x", `${x.toFixed(1)}deg`);
    button.style.setProperty("--lean-y", `${y.toFixed(1)}deg`);
  };
  const reset = () => set(0, 0);
  document.addEventListener("visibilitychange", reset);
  button.addEventListener("pointermove", event => {
    if (document.hidden || still() || event.pointerType === "touch") return set(0, 0);
    const box = button.getBoundingClientRect();
    const lean = leanAt((event.clientX - box.left) / box.width * 2 - 1, (event.clientY - box.top) / box.height * 2 - 1);
    set(lean.x, lean.y);
  });
  for (const name of ["pointerleave", "pointercancel", "blur"]) button.addEventListener(name, reset);
}
