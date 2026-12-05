import { useCallback, useEffect, useState } from "react";

export type Page = "form" | "review" | "save" | "apply" | "guided" | "eq" | "convolution";
const PAGES: Page[] = ["form", "review", "save", "apply", "guided", "eq", "convolution"];

export interface Route {
  page: Page;
  /** What follows the page (`#/eq/<name>`), decoded; `null` when absent. */
  arg: string | null;
}

/** The route named by the hash (`#/review`, `#/eq/flat`), or `null` (no page chosen yet). No router library. */
export function routeFromHash(hash: string): Route | null {
  const rest = hash.replace(/^#\/?/, "");
  const cut = rest.indexOf("/");
  const name = cut < 0 ? rest : rest.slice(0, cut);
  const page = PAGES.find((p) => p === name);
  if (page === undefined) return null;
  const raw = cut < 0 ? "" : rest.slice(cut + 1);
  if (raw === "") return { page, arg: null };
  try {
    return { page, arg: decodeURIComponent(raw) };
  } catch {
    return { page, arg: null };
  }
}

/** The page named by the hash, or `null` (no page chosen yet). */
export function pageFromHash(hash: string): Page | null {
  return routeFromHash(hash)?.page ?? null;
}

/** The hash for a page and its optional argument. */
export function hashFor(page: Page, arg: string | null): string {
  return arg === null ? `#/${page}` : `#/${page}/${encodeURIComponent(arg)}`;
}

export function usePage(): [Page | null, (p: Page) => void] {
  const [page, setPage] = useState(() => pageFromHash(location.hash));
  useEffect(() => {
    const on = () => setPage(pageFromHash(location.hash));
    window.addEventListener("hashchange", on);
    return () => window.removeEventListener("hashchange", on);
  }, []);
  const goto = useCallback((p: Page) => {
    location.hash = `/${p}`;
  }, []);
  return [page, goto];
}

/**
 * The argument after `page` in the hash, and a setter that replaces the URL (no history entry, so
 * Back and Forward keep moving between pages). The setter does nothing once another page is shown.
 */
export function usePageArg(page: Page): [string | null, (arg: string | null) => void] {
  const read = () => {
    const r = routeFromHash(location.hash);
    return r?.page === page ? r.arg : null;
  };
  const [arg, setArg] = useState(read);
  // biome-ignore lint/correctness/useExhaustiveDependencies: `read` only closes over `page`
  useEffect(() => {
    const on = () => setArg(read());
    window.addEventListener("hashchange", on);
    return () => window.removeEventListener("hashchange", on);
  }, [page]);
  const replace = useCallback(
    (to: string | null) => {
      if (pageFromHash(location.hash) !== page) return;
      const hash = hashFor(page, to);
      if (location.hash !== hash) history.replaceState(history.state, "", hash);
      setArg(to);
    },
    [page],
  );
  return [arg, replace];
}
