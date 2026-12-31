import { expect, it, vi } from "vitest";
import { noteServerRevision, onServerRevision } from "./server-revision.ts";

it("tells listeners the build a response names, and nothing for a response that names none", () => {
  const seen = vi.fn<(revision: string) => void>();
  const stop = onServerRevision(seen);

  noteServerRevision("abc123");
  noteServerRevision(null);
  noteServerRevision(undefined);
  noteServerRevision("");
  noteServerRevision("abc123");

  expect(seen.mock.calls).toEqual([["abc123"], ["abc123"]]);

  stop();
  noteServerRevision("def456");

  expect(seen).toHaveBeenCalledTimes(2);
});

it("keeps telling the other listeners when one throws", () => {
  const seen = vi.fn<(revision: string) => void>();

  const stopBroken = onServerRevision(() => {
    throw new Error("listener failed");
  });

  const stop = onServerRevision(seen);

  noteServerRevision("abc123");

  expect(seen).toHaveBeenCalledExactlyOnceWith("abc123");

  stopBroken();
  stop();
});
