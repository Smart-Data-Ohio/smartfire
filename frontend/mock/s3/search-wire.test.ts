/**
 * Every search reply the mock sends answers 200 and pages to its end, typed as the SPA's
 * generated wire types.
 */
import { describe, expect, it } from "vitest";
import type { RecentSearchList } from "../../src/gen/RecentSearchList.ts";
import type { SearchResults } from "../../src/gen/SearchResults.ts";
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
  it("answer every page of every query", async () => {
    const { server } = harness();

    for (const q of QUERIES) {
      let before: string | null = null;

      do {
        const query = new URLSearchParams(before === null ? { q } : { q, before });
        const page = await get<SearchResults>(server, `/api/v1/search?${query}`);

        before = page.nextCursor;
      } while (before !== null);
    }
  });

  it("list recent searches, and record one", async () => {
    const { server } = harness();
    const listed = await get<RecentSearchList>(server, "/api/v1/search/recents");

    expect(listed.searches).toHaveLength(3);

    const recorded = await expectStatus<RecentSearchList>(
      server,
      "POST",
      "/api/v1/search/recents",
      { query: "launch" },
      200,
    );

    expect(recorded.searches[0]?.query).toBe("launch");
  });
});
