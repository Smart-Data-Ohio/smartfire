import { Effect, Option } from "effect";
import type { Boot as BootData } from "../store/model.ts";
import { isTextSize, isTheme } from "./appearance.ts";
import { ApiClient } from "./client.ts";
import { boot } from "./endpoints.ts";
import { isInt, isJson, isString, literal, nullOr, parseWith, struct } from "./json.ts";

/** The boot JSON's shape; a text size this build doesn't know yet reads as `default`. */
const isBootData = struct(
  {
    user: struct({ id: isInt, name: isString, avatarUrl: isString }),
    customStyles: nullOr(isString),
    account: struct({
      name: nullOr(isString),
      logoUrl: nullOr(isString),
      logoStillUrl: nullOr(isString),
      bannerUrl: nullOr(isString),
      bannerStillUrl: nullOr(isString),
      uploadLimitBytes: isInt,
    }),
    theme: isTheme,
    textSize: isString,
    cableUrl: isString,
    serviceWorkerUrl: nullOr(isString),
    version: isString,
    revision: nullOr(isString),
    appearancePreferences: isJson,
  },
  { flash: nullOr(struct({ kind: literal(["notice", "alert"]), message: isString })) },
);

/** The JSON in `<script type="application/json" id="boot">`, when the Rust shell inlined it. */
function inlineBootText(): string | null {
  if (!("document" in globalThis)) {
    return null;
  }

  return document.getElementById("boot")?.textContent ?? null;
}

/**
 * The boot data the Rust shell inlined into this page, or null (the Vite dev server's page, or
 * one the shell rendered signed out, or text that isn't boot JSON). Screens outside the app's
 * shell read it directly, since the store's copy is loaded only once the shell starts.
 */
export function inlineBoot(): BootData | null {
  return Option.getOrNull(
    Option.map(
      parseWith(inlineBootText(), isBootData),
      (data): BootData => ({
        ...data,
        textSize: isTextSize(data.textSize) ? data.textSize : "default",
      }),
    ),
  );
}

/**
 * The boot data: parsed from the page the Rust shell rendered, else (the Vite dev server's page
 * has none) fetched from `GET /api/v1/boot`, whose CSRF token the client then adopts.
 */
export const readBoot = Effect.fn("readBoot")(function* () {
  const inline = inlineBoot();

  if (inline !== null) return inline;

  const client = yield* ApiClient;
  const { csrfToken, ...data } = yield* boot();

  yield* client.setCsrfToken(csrfToken);

  return data;
});
