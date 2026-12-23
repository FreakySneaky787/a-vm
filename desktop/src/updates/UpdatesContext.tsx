// SPDX-License-Identifier: Apache-2.0
// The notice of a new A-VM (ADR-0037). The window asks GitHub on its own
// only after the user said yes. The answer lives in the webview's local
// storage, like the theme: it belongs to this window, not to avmd, so no
// agent can change it.
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";

export interface UpdateCheck {
  current: string;
  /** The newest release, if it is newer than this window. */
  newest: string | null;
}

/** `null`: the user has not been asked yet. */
export type UpdateChoice = "on" | "off" | null;

export interface Updates {
  choice: UpdateChoice;
  setChoice: (choice: "on" | "off") => void;
  checking: boolean;
  result: UpdateCheck | null;
  /** Why the last check failed. Only the settings show it. */
  error: string | null;
  checkNow: () => void;
  /** The version whose notice the user has hidden. */
  hidden: string | null;
  hide: (version: string) => void;
}

const CHOICE_KEY = "avm.updates";
const HIDDEN_KEY = "avm.updates.hidden";
const EVERY_MS = 24 * 60 * 60 * 1000;

function loadChoice(): UpdateChoice {
  const stored = localStorage.getItem(CHOICE_KEY);
  return stored === "on" || stored === "off" ? stored : null;
}

const UpdatesContext = createContext<Updates>({
  choice: "off",
  setChoice: () => {},
  checking: false,
  result: null,
  error: null,
  checkNow: () => {},
  hidden: null,
  hide: () => {},
});

export const useUpdates = () => useContext(UpdatesContext);

export function UpdatesProvider({ children }: { children: ReactNode }) {
  const [choice, setChoiceState] = useState<UpdateChoice>(loadChoice);
  const [hidden, setHidden] = useState(() => localStorage.getItem(HIDDEN_KEY));
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<UpdateCheck | null>(null);
  const [error, setError] = useState<string | null>(null);
  const running = useRef(false);

  const checkNow = useCallback(() => {
    if (running.current) return;
    running.current = true;
    setChecking(true);
    invoke<UpdateCheck>("check_for_update")
      .then((r) => {
        setResult(r);
        setError(null);
      })
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)))
      .finally(() => {
        running.current = false;
        setChecking(false);
      });
  }, []);

  useEffect(() => {
    if (choice !== "on") return;
    checkNow();
    const timer = setInterval(checkNow, EVERY_MS);
    return () => clearInterval(timer);
  }, [choice, checkNow]);

  // Another A-VM window changed the answer: it holds for this one, too.
  useEffect(() => {
    const changed = () => {
      setChoiceState(loadChoice());
      setHidden(localStorage.getItem(HIDDEN_KEY));
    };
    window.addEventListener("storage", changed);
    return () => window.removeEventListener("storage", changed);
  }, []);

  const setChoice = useCallback((next: "on" | "off") => {
    localStorage.setItem(CHOICE_KEY, next);
    setChoiceState(next);
  }, []);

  const hide = useCallback((version: string) => {
    localStorage.setItem(HIDDEN_KEY, version);
    setHidden(version);
  }, []);

  const value = useMemo(
    () => ({ choice, setChoice, checking, result, error, checkNow, hidden, hide }),
    [choice, setChoice, checking, result, error, checkNow, hidden, hide],
  );
  return <UpdatesContext.Provider value={value}>{children}</UpdatesContext.Provider>;
}
