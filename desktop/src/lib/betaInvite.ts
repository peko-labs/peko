import { useSyncExternalStore } from "react";

/**
 * A beta is by invitation: the way to type a code shows only to someone
 * who opened an invite link (`peko://beta`, offered by `<website>/beta`).
 * The link carries no code. That it was opened is remembered until a code
 * was used, so a person can finish setting up first.
 */
const KEY = "peko-beta-invited";

interface State {
  /** An invite link was opened on this computer, and no code used since. */
  invited: boolean;
  /** The code dialog is open. */
  open: boolean;
}

function remembered(): boolean {
  try {
    return localStorage.getItem(KEY) === "1";
  } catch {
    return false;
  }
}

let state: State = { invited: remembered(), open: false };
const listeners = new Set<() => void>();

function set(next: State) {
  state = next;
  try {
    if (next.invited) localStorage.setItem(KEY, "1");
    else localStorage.removeItem(KEY);
  } catch {
    // No storage: it holds until the app closes.
  }
  listeners.forEach((l) => l());
}

/** An invite link was opened. */
export function openBetaInvite(): void {
  set({ invited: true, open: true });
}

export function closeBetaInvite(): void {
  set({ ...state, open: false });
}

/** The code was used: nothing is left to offer. The dialog still says so. */
export function betaInviteUsed(): void {
  set({ ...state, invited: false });
}

export function useBetaInvite(): State {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => state,
  );
}
