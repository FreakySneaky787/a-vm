// SPDX-License-Identifier: Apache-2.0
// Toasts: short notices about things that happened elsewhere (a VM crashed,
// avmd could not be started). The tone is written as a word, never shown by
// color alone. Radix Toast announces them to screen readers.
import { createContext, useCallback, useContext, useState, type ReactNode } from "react";
import * as Toast from "@radix-ui/react-toast";
import { texts } from "./texts";
import "./toasts.css";

export type Tone = "info" | "success" | "failure";

export interface ToastMessage {
  title: string;
  description?: string;
  tone: Tone;
}

type Show = (t: ToastMessage) => void;

const ToastContext = createContext<Show | null>(null);

export function ToastProvider({ children }: { children: ReactNode }) {
  const [items, setItems] = useState<(ToastMessage & { key: number })[]>([]);
  const show = useCallback<Show>((t) => {
    setItems((list) => [...list, { ...t, key: Date.now() + Math.random() }]);
  }, []);
  const drop = (key: number) => setItems((list) => list.filter((t) => t.key !== key));

  return (
    <ToastContext.Provider value={show}>
      <Toast.Provider duration={8000}>
        {children}
        {items.map((t) => (
          <Toast.Root
            key={t.key}
            className={`toast tone-${t.tone}`}
            type={t.tone === "failure" ? "foreground" : "background"}
            onOpenChange={(open) => {
              if (!open) drop(t.key);
            }}
          >
            <Toast.Title className="toast-title">
              <span className={`toast-tone status-${t.tone}`}>{texts.tone[t.tone]}</span>{" "}
              {t.title}
            </Toast.Title>
            {t.description ? (
              <Toast.Description className="toast-description mono">{t.description}</Toast.Description>
            ) : null}
            <Toast.Close className="toast-close" aria-label={texts.dismiss}>
              {texts.dismiss}
            </Toast.Close>
          </Toast.Root>
        ))}
        <Toast.Viewport className="toast-viewport" />
      </Toast.Provider>
    </ToastContext.Provider>
  );
}

export function useToast(): Show {
  const show = useContext(ToastContext);
  if (!show) throw new Error("useToast outside ToastProvider");
  return show;
}
