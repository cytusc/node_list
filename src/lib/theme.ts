import { useSyncExternalStore } from "react";

export const THEME_STORAGE_KEY = "node-theme";

const listeners = new Set<() => void>();

function initialDark() {
  try {
    return localStorage.getItem(THEME_STORAGE_KEY) === "dark";
  } catch {
    return false;
  }
}

let dark = initialDark();

function apply() {
  document.documentElement.classList.toggle("dark", dark);
  try {
    localStorage.setItem(THEME_STORAGE_KEY, dark ? "dark" : "light");
  } catch {
    /* storage may be unavailable */
  }
  listeners.forEach((listener) => listener());
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

if (typeof document !== "undefined") apply();

export function useTheme() {
  const value = useSyncExternalStore(
    subscribe,
    () => dark,
    () => false,
  );
  return {
    dark: value,
    toggle: () => {
      dark = !dark;
      apply();
    },
  };
}