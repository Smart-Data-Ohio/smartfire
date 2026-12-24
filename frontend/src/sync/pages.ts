/** Reading a cursor-paged list again without losing the reader's place in it. */
import { Effect } from "effect";

/** The first `count` pages `ask` answers, or all of them when the list has fewer. */
export const firstPages = Effect.fn("pages.first")(function* <
  A extends { readonly nextCursor: string | null },
  E,
  R,
>(count: number, ask: (before: string | null) => Effect.Effect<A, E, R>) {
  let page = yield* ask(null);
  const pages = [page];

  while (pages.length < count && page.nextCursor !== null) {
    page = yield* ask(page.nextCursor);
    pages.push(page);
  }

  return pages;
});
