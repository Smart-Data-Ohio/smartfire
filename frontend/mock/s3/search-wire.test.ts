/**
 * Every search reply the mock sends matches the SPA's generated wire types (see `contract.ts`),
 * so the mock can't drift from the contract the client is built against.
 */
import { describe, expect, it } from "vitest";
import { expectWire, isRecentSearchList, isSearchResults } from "../contract.ts";
import type { Json } from "../json.ts";
import { expectStatus, get, harness } from "../s2/testing.ts";

const QUERIES = [
  "onboarding",
  "launch",
  "the",
  "from:@maya has:file",
  "has:image",
  "has:pin",
  "has:link docs",
  "is:thread invite",
  "in:#engineering rate limiter",
  "on:2026-10-05",
  "before:2026-09-26 after:2026-09-24",
  "has:bogus",
  "nothing matches this",
  "",
];

describe("search replies", () => {
  it("match SearchResults, every page of every query", async () => {
    const { server } = harness();

    for (const q of QUERIES) {
      let before: string | null = null;

      do {
        const query = new URLSearchParams(before === null ? { q } : { q, before });

        const page = expectWire(
          isSearchResults,
          await get<Json>(server, `/api/v1/search?${query}`),
          `search ${query}`,
        );

        before = page.nextCursor;
      } while (before !== null);
    }
  });

  it("match RecentSearchList when listed and recorded", async () => {
    const { server } = harness();

    const listed = expectWire(
      isRecentSearchList,
      await get<Json>(server, "/api/v1/search/recents"),
      "recent searches",
    );

    expect(listed.searches).toHaveLength(3);

    const recorded = expectWire(
      isRecentSearchList,
      await expectStatus<Json>(server, "POST", "/api/v1/search/recents", { query: "launch" }, 200),
      "the recorded search",
    );

    expect(recorded.searches[0]?.query).toBe("launch");
  });
});
