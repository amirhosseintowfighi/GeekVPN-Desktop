import { useSyncExternalStore } from "react";

/** «مخفی کردن IP»: before a screenshot or a shared screen. Kept on this computer only. */
const KEY = "geekvpn.hideIp";
const listeners = new Set<() => void>();

function read(): boolean {
  try {
    return localStorage.getItem(KEY) === "1";
  } catch {
    return false;
  }
}

function subscribe(f: () => void): () => void {
  listeners.add(f);
  // Another window (the tray panel) changed it.
  window.addEventListener("storage", f);
  return () => {
    listeners.delete(f);
    window.removeEventListener("storage", f);
  };
}

function setHidden(on: boolean): void {
  try {
    if (on) localStorage.setItem(KEY, "1");
    else localStorage.removeItem(KEY);
  } catch {
    return;
  }
  listeners.forEach((f) => f());
}

export function useHideIp(): [boolean, (on: boolean) => void] {
  return [useSyncExternalStore(subscribe, read), setHidden];
}

/** Nothing of the address is left, only which kind it was. */
export function maskIp(ip: string): string {
  return ip.includes(":") ? "••••:••••:••••" : "•••.•••.•••.•••";
}
