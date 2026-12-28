const wall = document.querySelector<HTMLElement>(".wall")!;
const light = document.querySelector<HTMLElement>(".wall-light")!;
const preview = document.getElementById("preview-view")!;
const reduced = matchMedia("(prefers-reduced-motion: reduce)");
let frame: number | undefined;
let x = 0;
let y = 0;

function move(event: PointerEvent): void {
  if (event.pointerType === "touch") return;
  x = event.clientX;
  y = event.clientY;
  if (frame !== undefined) return;
  frame = requestAnimationFrame(() => {
    frame = undefined;
    const box = wall.getBoundingClientRect();
    light.style.transform = `translate(calc(${x - box.left}px - 50%), calc(${y - box.top}px - 50%))`;
  });
}

function sync(): void {
  const phase = document.body.dataset.phase;
  if ((phase === "idle" || phase === "result") && !preview.hidden && !document.hidden
      && !reduced.matches && !document.body.classList.contains("simple")) {
    preview.addEventListener("pointermove", move);
  } else {
    preview.removeEventListener("pointermove", move);
    if (frame !== undefined) cancelAnimationFrame(frame);
    frame = undefined;
    if (light.style.transform) light.style.transform = "";
  }
}

const observer = new MutationObserver(sync);
observer.observe(document.body, { attributeFilter: ["data-phase", "class"] });
observer.observe(preview, { attributeFilter: ["hidden"] });
document.addEventListener("visibilitychange", sync);
reduced.addEventListener("change", sync);
sync();
