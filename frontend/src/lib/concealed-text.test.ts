import { describe, expect, it } from "vitest";
import { concealedNotes, textParts } from "./concealed-text.ts";

describe("concealed text", () => {
  it("replaces each invisible character with its code point", () => {
    expect(textParts("ok\u200Bgo\u202E\u{E0041}")).toEqual([
      { text: "ok", kind: "plain" },
      { text: "U+200B", kind: "invisible" },
      { text: "go", kind: "plain" },
      { text: "U+202E", kind: "invisible" },
      { text: "U+E0041", kind: "invisible" },
    ]);
    expect(concealedNotes("a\u200Bb")).toEqual(["Contains 1 invisible character, marked below."]);
    expect(concealedNotes("\u200B\u2060")).toEqual([
      "Contains 2 invisible characters, marked below.",
    ]);
  });

  it("marks HTML comments, closed or not, and what is invisible inside them", () => {
    expect(textParts("Nice.<!-- a\u200Bb -->Bye<!-- rest")).toEqual([
      { text: "Nice.", kind: "plain" },
      { text: "<!-- a", kind: "comment" },
      { text: "U+200B", kind: "invisible" },
      { text: "b -->", kind: "comment" },
      { text: "Bye", kind: "plain" },
      { text: "<!-- rest", kind: "comment" },
    ]);
    expect(concealedNotes("Nice.<!-- x -->")).toHaveLength(1);
  });

  it("notes a link definition", () => {
    expect(concealedNotes("Nice.\n\n[//]: # (note)")).toEqual([
      "Contains a link definition, which won't show once it's posted.",
    ]);
  });

  it("leaves ordinary text and emoji alone", () => {
    const text = "Café — naïve\r\n\t❤️ 👩‍💻 👍🏽 [docs](https://example.com) 日本語 1️⃣";

    expect(textParts(text)).toEqual([{ text, kind: "plain" }]);
    expect(concealedNotes(text)).toEqual([]);
  });
});
