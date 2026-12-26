import { invoke } from "@tauri-apps/api/core";

export type ThemeChoice = "system" | "light" | "dark";

export function isThemeChoice(value: unknown): value is ThemeChoice {
  return value === "system" || value === "light" || value === "dark";
}

export function themeFor(choice: ThemeChoice, systemIsLight: boolean): "light" | "dark" {
  if (choice !== "system") return choice;
  return systemIsLight ? "light" : "dark";
}

export async function readThemeChoice(): Promise<ThemeChoice> {
  try {
    const choice = await invoke<unknown>("theme_choice");
    return isThemeChoice(choice) ? choice : "system";
  } catch {
    return "system";
  }
}

export function saveThemeChoice(choice: ThemeChoice): Promise<void> {
  return invoke("set_theme_choice", { choice });
}
