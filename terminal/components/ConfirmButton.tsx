"use client";

import { useEffect, useRef, useState } from "react";

// How long the "confirming" state stays armed before silently reverting —
// long enough for a deliberate second click, short enough that walking away
// from the tab never leaves a live-capital action one stray click from firing.
const CONFIRM_WINDOW_MS = 4_000;

type Props = {
  label: React.ReactNode;
  confirmLabel: React.ReactNode;
  onConfirm: () => Promise<void> | void;
  className?: string;
  disabled?: boolean;
};

/**
 * A destructive/irreversible action (kill switch, mode switch, force-close)
 * rendered as a plain button, armed by a first click and only fired on a
 * second click within `CONFIRM_WINDOW_MS` — no native `confirm()` dialog
 * (out of place next to this app's custom dark UI), no extra modal
 * component. Used by every write action in the Live Ops panel.
 */
export function ConfirmButton({ label, confirmLabel, onConfirm, className, disabled }: Props) {
  const [state, setState] = useState<"idle" | "confirming" | "busy">("idle");
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current) clearTimeout(timerRef.current);
    };
  }, []);

  function handleClick() {
    if (disabled || state === "busy") return;
    if (state === "idle") {
      setState("confirming");
      timerRef.current = setTimeout(() => setState((s) => (s === "confirming" ? "idle" : s)), CONFIRM_WINDOW_MS);
      return;
    }
    // state === "confirming": second click within the window — fire it.
    if (timerRef.current) clearTimeout(timerRef.current);
    setState("busy");
    Promise.resolve(onConfirm()).finally(() => setState("idle"));
  }

  return (
    <button
      type="button"
      className={`confirm-btn ${state === "confirming" ? "confirm-btn-armed" : ""} ${className ?? ""}`}
      onClick={handleClick}
      disabled={disabled || state === "busy"}
    >
      {state === "busy" ? "Working…" : state === "confirming" ? confirmLabel : label}
    </button>
  );
}
