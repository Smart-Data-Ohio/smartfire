import { Effect } from "effect";
import type { PublicPage } from "../gen/PublicPage.ts";
import type { PublicPageName } from "../gen/PublicPageName.ts";
import { wire } from "./call.ts";
import { ApiClient } from "./client.ts";

const decodePage = wire<PublicPage>();

/** `GET /public_pages/:page`: About, Privacy or Terms, for anyone, signed in or not. */
export const readPublicPage = Effect.fn("readPublicPage")(function* (page: PublicPageName) {
  const client = yield* ApiClient;

  return yield* client.execute({ method: "GET", path: `/public_pages/${page}` }, decodePage);
});
