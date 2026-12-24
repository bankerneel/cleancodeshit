// Draws the administrator part of the Done screen's card. The words come from
// elevated-flow.ts. All text goes in as text, never as markup.
import type { ElevatedButton, ElevatedView } from "./elevated-flow.ts";

function node<K extends keyof HTMLElementTagNameMap>(
  tag: K, className: string, text = "",
): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);
  element.className = className;
  if (text) element.textContent = text;
  return element;
}

/** The lines, the list and the buttons of one state, in reading order. */
export function elevatedNodes(view: ElevatedView, onPress: (action: ElevatedButton) => void): HTMLElement[] {
  const nodes: HTMLElement[] = view.lines.map(line => node("p", "done-attention__reason", line));
  if (view.groups.length) {
    const list = node("div", "elevated-list");
    list.tabIndex = 0;
    list.setAttribute("role", "region");
    list.setAttribute("aria-label", "Entries to remove");
    for (const group of view.groups) {
      const head = node("p", "elevated-list__item");
      head.append(node("span", "", group.label), node("span", "num", group.sizeText));
      const rows = node("ul", "elevated-list__rows");
      for (const entry of group.entries) {
        const row = node("li", "elevated-list__row");
        row.append(node("span", "elevated-list__path", entry.path), node("span", "num", entry.sizeText));
        rows.append(row);
      }
      list.append(head, rows);
    }
    nodes.push(list);
  }
  if (view.left.length) {
    const left = node("ul", "elevated-left");
    for (const entry of view.left) {
      const row = node("li", "", entry.path);
      row.append(node("small", "", entry.reason));
      left.append(row);
    }
    if (view.leftMore) left.append(node("li", "", `${view.leftMore} more not listed.`));
    nodes.push(left);
  }
  if (view.buttons.length) {
    const actions = node("div", "elevated-actions");
    for (const { action, label, primary } of view.buttons) {
      const button = node("button", primary ? "flush elevated-primary" : "ghost panel-ghost", label);
      button.type = "button";
      button.dataset.elevated = action;
      button.addEventListener("click", () => onPress(action));
      actions.append(button);
    }
    nodes.push(actions);
  }
  return nodes;
}
