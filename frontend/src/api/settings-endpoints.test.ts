import { describe, expect, it } from "@effect/vitest";
import { Effect, Exit } from "effect";
import { decodeGoogleConnect } from "./settings-endpoints.ts";

const decodes = (location: string) =>
  decodeGoogleConnect({ kind: "navigate", location }).pipe(Effect.exit, Effect.map(Exit.isSuccess));

describe("the Google connection hand-off", () => {
  it.effect("follows only Google's OAuth consent endpoint", () =>
    Effect.gen(function* () {
      expect(yield* decodes("https://accounts.google.com/o/oauth2/v2/auth?state=fixture")).toBe(
        true,
      );

      for (const location of [
        "https://accounts.google.com/signin?continue=https://elsewhere.test",
        "https://accounts.google.com/o/oauth2/v2/auth/extra",
        "https://user:secret@accounts.google.com/o/oauth2/v2/auth",
        "https://user@accounts.google.com/o/oauth2/v2/auth",
        "http://accounts.google.com/o/oauth2/v2/auth",
        "https://accounts.google.com.elsewhere.test/o/oauth2/v2/auth",
        "/o/oauth2/v2/auth",
        "not a url",
      ]) {
        expect(yield* decodes(location), location).toBe(false);
      }
    }),
  );
});
