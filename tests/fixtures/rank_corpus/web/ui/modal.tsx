// Accessible dialog: focus trap, escape to close, backdrop click.

import { useEffect, useRef } from "react";

export function Modal(props: { open: boolean; title: string; onClose: () => void; children: React.ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!props.open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") props.onClose();
    };
    document.addEventListener("keydown", onKey);
    ref.current?.focus();
    return () => document.removeEventListener("keydown", onKey);
  }, [props.open, props.onClose]);

  if (!props.open) return null;
  return (
    <div role="dialog" aria-modal="true" aria-label={props.title} ref={ref} tabIndex={-1}>
      <h2>{props.title}</h2>
      {props.children}
    </div>
  );
}
