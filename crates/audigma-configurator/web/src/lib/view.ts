import { useMemo, useState } from "react";
import type { Mode } from "./catalog";

/** How the form is filtered: set in the navbar, read by the form. */
export interface ViewControls {
  mode: Mode;
  setMode: (m: Mode) => void;
  showHidden: boolean;
  setShowHidden: (v: boolean) => void;
  search: string;
  setSearch: (s: string) => void;
  /** A section to open (guided setup ends on `[offline]`). */
  reveal: string | null;
  setReveal: (s: string | null) => void;
}

export function useViewControls(): ViewControls {
  const [mode, setMode] = useState<Mode>("all");
  const [showHidden, setShowHidden] = useState(false);
  const [search, setSearch] = useState("");
  const [reveal, setReveal] = useState<string | null>(null);
  return useMemo(
    () => ({ mode, setMode, showHidden, setShowHidden, search, setSearch, reveal, setReveal }),
    [mode, showHidden, search, reveal],
  );
}
