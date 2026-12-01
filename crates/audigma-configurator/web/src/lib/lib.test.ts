import { expect, test } from "bun:test";
import vectors from "../../../../audigma-settings/meta/condition-vectors.json";
import type { Condition, ConfigValue, LiveApplied, SaveResponse } from "../generated/types";
import { evalCondition } from "./condition";
import { diffLines, diffStats } from "./diff";
import { keyList, refetchUnlessStale, savedTitle, unsavedTitle } from "./live";
import { parseInline, parseMarkdown } from "./markdown";
import { headerNotice, type StopReason } from "./notice";
import { hashFor, pageFromHash, routeFromHash } from "./route";

test("condition evaluator passes the shared vectors", () => {
  expect(vectors.length).toBeGreaterThanOrEqual(10);
  for (const v of vectors as unknown as {
    name: string;
    condition: Condition;
    values: Record<string, ConfigValue>;
    expected: boolean;
  }[]) {
    const got = evalCondition(v.condition, (p) => v.values[p]);
    expect(got, v.name).toBe(v.expected);
  }
});

test("the Save dot says which keys are unsaved, or why it cannot", () => {
  const key = (k: string) => ({ key: k, tier: "live" as const, old: 0, new: 1 });
  const live = (keys: string[], issue: string | null) =>
    ({ unsaved_keys: keys.map(key), file_issue: issue }) as unknown as Parameters<
      typeof unsavedTitle
    >[0];
  expect(keyList(["a", "b", "c", "d", "e"])).toBe("a, b, c and 2 more");
  expect(unsavedTitle(live(["a", "b"], null))).toBe("Not saved: a, b");
  expect(unsavedTitle(live([], "No config file yet: saving creates it."))).toBe(
    "No config file yet: saving creates it.",
  );
});

test("markdown: paragraphs, bullets, code and emphasis", () => {
  const blocks = parseMarkdown("First *line*\nsecond `x`.\n\n- one\n- two\n  more\n\nLast");
  expect(blocks).toEqual([
    {
      kind: "p",
      inline: [
        { kind: "text", text: "First " },
        { kind: "em", text: "line" },
        { kind: "text", text: " second " },
        { kind: "code", text: "x" },
        { kind: "text", text: "." },
      ],
    },
    {
      kind: "ul",
      items: [
        [{ kind: "text", text: "one" }],
        [
          { kind: "text", text: "two" },
          { kind: "text", text: " more" },
        ],
      ],
    },
    { kind: "p", inline: [{ kind: "text", text: "Last" }] },
  ]);
});

test("markdown: unmatched markers stay literal", () => {
  expect(parseInline("a * b `c")).toEqual([{ kind: "text", text: "a * b `c" }]);
});

test("diff: identical, add, delete, replace", () => {
  expect(diffStats(diffLines("a\nb\n", "a\nb\n"))).toEqual({ added: 0, removed: 0 });
  expect(diffLines("a\nc\n", "a\nb\nc\n")).toEqual([
    { kind: "same", text: "a" },
    { kind: "add", text: "b" },
    { kind: "same", text: "c" },
  ]);
  expect(diffLines("a\nb\nc", "a\nc")).toEqual([
    { kind: "same", text: "a" },
    { kind: "del", text: "b" },
    { kind: "same", text: "c" },
  ]);
  expect(diffLines("x\ny\n", "x\nz\n")).toEqual([
    { kind: "same", text: "x" },
    { kind: "del", text: "y" },
    { kind: "add", text: "z" },
  ]);
  expect(diffLines("", "a\n")).toEqual([{ kind: "add", text: "a" }]);
});

test("diff: reordered blocks use the longest common subsequence", () => {
  const s = diffStats(diffLines("a\nb\nc\nd\n", "b\nc\nd\na\n"));
  expect(s).toEqual({ added: 1, removed: 1 });
});

test("route: hash names a page", () => {
  expect(pageFromHash("#/review")).toBe("review");
  expect(pageFromHash("#form")).toBe("form");
  expect(pageFromHash("")).toBeNull();
  expect(pageFromHash("#/nope")).toBeNull();
});

test("route: an argument follows the page", () => {
  expect(routeFromHash("#/eq")).toEqual({ page: "eq", arg: null });
  expect(routeFromHash("#/eq/")).toEqual({ page: "eq", arg: null });
  expect(routeFromHash("#/eq/flat-1")).toEqual({ page: "eq", arg: "flat-1" });
  expect(routeFromHash("#/eq/a%20b")).toEqual({ page: "eq", arg: "a b" });
  expect(routeFromHash("#/eq/%E0%A4%A")).toEqual({ page: "eq", arg: null });
  expect(routeFromHash("#/review/x")).toEqual({ page: "review", arg: "x" });
  expect(routeFromHash("#/nope/x")).toBeNull();
  expect(pageFromHash("#/eq/flat")).toBe("eq");
  expect(hashFor("eq", null)).toBe("#/eq");
  expect(hashFor("eq", "a b")).toBe("#/eq/a%20b");
});

test("the header shows one message: stopped beats a conflict beats a refusal beats held beats applied", () => {
  const applied = {
    state: "applied",
    report: { changes: [{ key: "gain.preamp_db" }], revision: 2, applied: "live", deferred: false },
  };
  const live = (over: Record<string, unknown>) =>
    ({
      conflict: null,
      held: [],
      auto: { enabled: true, last: applied },
      ...over,
    }) as unknown as Parameters<typeof headerNotice>[0]["live"];
  const kind = (stopped: StopReason | null, l: ReturnType<typeof live>, onApplyPage = false) =>
    headerNotice({ stopped, savedTitle: "Saved.", live: l, onApplyPage })?.kind ?? null;
  const held = [{ key: "output.buffer_ms" }];
  const skipped = { state: "skipped", error: { error: "bad." } };

  expect(kind(null, live({}))).toBe("applied");
  expect(kind(null, live({ held }))).toBe("held");
  expect(kind(null, live({ held, auto: { enabled: true, last: skipped } }))).toBe("skipped");
  expect(kind(null, live({ conflict: {}, held, auto: { enabled: true, last: skipped } }))).toBe(
    "conflict",
  );
  expect(kind("gone", live({ conflict: {}, held }))).toBe("stopped");
  expect(kind("gone", null)).toBe("stopped");
  // The Apply page lists held changes and the conflict itself.
  expect(kind(null, live({ held }), true)).toBeNull();
  expect(kind(null, live({ conflict: {} }), true)).toBeNull();
  // Not live, or auto-apply off: nothing to say.
  expect(kind(null, null)).toBeNull();
  expect(kind(null, live({ auto: { enabled: false, last: applied } }))).toBeNull();
});

test("the stopped notice says why; a save names itself", () => {
  const notice = (r: StopReason) =>
    headerNotice({ stopped: r, savedTitle: "Applied and saved.", live: null, onApplyPage: false });
  expect(notice("quit")).toEqual({ kind: "stopped", reason: "quit" });
  expect(notice("gone")).toEqual({ kind: "stopped", reason: "gone" });
  expect(notice("saved")).toEqual({ kind: "saved", title: "Applied and saved." });
});

test("a finished save is titled by what it did", () => {
  const applied = (unchanged: boolean) =>
    ({ saved: { unchanged, path: "p", backup: null } }) as unknown as LiveApplied;
  const file = (unchanged: boolean, created: boolean) =>
    ({ unchanged, created, path: "p", backup: null, next: [] }) as SaveResponse;
  expect(savedTitle(applied(false), null)).toBe("Applied and saved.");
  expect(savedTitle(applied(true), null)).toBe("Applied; the file was current.");
  expect(savedTitle(null, file(false, true))).toBe("Created the file.");
  expect(savedTitle(null, file(true, false))).toBe("Nothing to write.");
  expect(savedTitle(null, file(false, false))).toBe("Saved.");
});

const refetched = async (
  during: (edits: { current: number }) => void,
  sending = false,
): Promise<string | null> => {
  const edits = { current: 0 };
  const shown: string[] = [];
  await refetchUnlessStale(
    edits,
    () => sending,
    async () => {
      during(edits);
      return "fetched";
    },
    (v) => shown.push(v),
  );
  return shown[0] ?? null;
};

test("a refetch keeps a fresh answer", async () => {
  expect(await refetched(() => {})).toBe("fetched");
});

test("a refetch drops an answer an edit overtook", async () => {
  expect(await refetched((e) => (e.current += 1))).toBeNull();
});

test("a refetch is skipped while an edit is in flight", async () => {
  expect(await refetched(() => {}, true)).toBeNull();
});
