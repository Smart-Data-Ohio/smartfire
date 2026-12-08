import { describe, expect, it } from "vitest";
import {
  convertEmoticonOnInput,
  convertTrailingEmoticon,
  EMOTICONS,
  shiftSuppressedEmoticons,
  undoEmoticonConversion,
  undoEmoticonFromDeletedInput,
} from "./emoticons.ts";
import { hydrateMentions, mentionMarkdown } from "./mentions.ts";

describe("emoticon table", () => {
  it.each(EMOTICONS)(
    "converts $raw to $emoji on trailing space and on submit",
    ({ raw, emoji }) => {
      const live = convertEmoticonOnInput(
        `hi ${raw}`,
        { text: `hi ${raw} `, mentions: [] },
        `hi ${raw} `.length,
      );

      expect(live?.draft.text).toBe(`hi ${emoji} `);
      expect(live?.caret).toBe(`hi ${emoji} `.length);

      const submitted = convertTrailingEmoticon({ text: `hi ${raw}`, mentions: [] });

      expect(submitted.text).toBe(`hi ${emoji}`);
    },
  );
});

describe("live emoticon conversion", () => {
  it("converts on space or newline and supports immediate Backspace undo", () => {
    const onSpace = convertEmoticonOnInput(
      "thanks :-)",
      { text: "thanks :-) ", mentions: [] },
      "thanks :-) ".length,
    );

    expect(onSpace?.draft.text).toBe("thanks 🙂 ");
    expect(onSpace?.caret).toBe("thanks 🙂 ".length);

    const undone = undoEmoticonConversion(
      onSpace?.draft ?? { text: "", mentions: [] },
      onSpace?.caret ?? 0,
      onSpace?.caret ?? 0,
      onSpace?.undo ?? null,
    );

    expect(undone?.draft.text).toBe("thanks :-) ");
    expect(undone?.caret).toBe("thanks :-) ".length);

    // Submitting after Backspace-undo keeps the raw emoticon verbatim.
    expect(
      convertTrailingEmoticon(
        undone?.draft ?? { text: "", mentions: [] },
        undone === null ? [] : [undone.suppressed],
      ).text,
    ).toBe("thanks :-) ");

    const onNewline = convertEmoticonOnInput(
      "line one :D",
      { text: "line one :D\n", mentions: [] },
      "line one :D\n".length,
    );

    expect(onNewline?.draft.text).toBe("line one 😄\n");
  });

  it("converts emoticons followed by trailing punctuation before a typed space and undoes cleanly", () => {
    const live = convertEmoticonOnInput(
      "thanks :)!",
      { text: "thanks :)! ", mentions: [] },
      "thanks :)! ".length,
    );

    expect(live?.draft.text).toBe("thanks 🙂! ");
    expect(live?.caret).toBe("thanks 🙂! ".length);

    const undone = undoEmoticonConversion(
      live?.draft ?? { text: "", mentions: [] },
      live?.caret ?? 0,
      live?.caret ?? 0,
      live?.undo ?? null,
    );

    expect(undone?.draft.text).toBe("thanks :)! ");
    expect(undone?.suppressed).toEqual({ start: 7, raw: ":)" });
  });

  it("shifts tracked mention offsets on conversion and restores them on Backspace undo", () => {
    const initial = hydrateMentions(":-) <@14>", () => "Maya Okafor");
    // User types a space after `:-)` before the mention.
    const previous = ":-)@Maya Okafor";

    const typed = {
      text: ":-) @Maya Okafor",
      mentions: [{ start: 4, text: "@Maya Okafor", token: "<@14>" }],
    };

    const converted = convertEmoticonOnInput(previous, typed, 4);

    expect(converted?.draft.text).toBe("🙂 @Maya Okafor");
    expect(converted?.draft.mentions).toEqual([{ start: 3, text: "@Maya Okafor", token: "<@14>" }]);
    expect(mentionMarkdown(converted?.draft ?? initial)).toBe("🙂 <@14>");

    const undone = undoEmoticonConversion(
      converted?.draft ?? initial,
      converted?.caret ?? 0,
      converted?.caret ?? 0,
      converted?.undo ?? null,
    );

    expect(undone?.draft.text).toBe(":-) @Maya Okafor");
    expect(undone?.draft.mentions).toEqual([{ start: 4, text: "@Maya Okafor", token: "<@14>" }]);
    expect(mentionMarkdown(undone?.draft ?? initial)).toBe(":-) <@14>");
  });

  it("does not convert on multi-character paste", () => {
    expect(
      convertEmoticonOnInput("", { text: "hello :) ", mentions: [] }, "hello :) ".length),
    ).toBeNull();
  });

  it("shifts suppressed spans across later edits and drops edited ones", () => {
    const shifted = shiftSuppressedEmoticons("hi :) ", "well hi :) ", [{ start: 3, raw: ":)" }]);

    expect(shifted).toEqual([{ start: 8, raw: ":)" }]);
    expect(shiftSuppressedEmoticons("hi :) ", "hi :D ", [{ start: 3, raw: ":)" }])).toEqual([]);
  });
});

describe("safety guards", () => {
  it.each([
    "12:30",
    "http://example.com",
    "https://example.com/:)",
    "https://example.com/:/",
    "mailto:test@example.com",
    "foo:/bar",
    "C:\\path",
    "a:b",
    "`:)`",
    "``:)``",
    "```\n:)\n```",
    "~~~\n:D\n~~~",
    "[link](/path/:/)",
    "[link](https://example.com/:))",
    "(step 8)",
    "(option B)",
    "(8)",
    "(B)",
    ":))",
    "\\:)",
    ":o:",
    "0xD",
    "    :)",
    "Intro:\n\n    :)",
    "\t:D",
    "Title\n===\n    example :)",
    "Title\n---\n    example :)",
    "Intro\n2. Run tests\n\n    echo :)",
    "Steps\n01. Build\n    ~~~sh\n    echo :)",
    "1. Build\n    ~~~sh\n    echo :)\n    ~~~",
    "1. Build\n    ~~~sh\n    echo :)",
    "1. Build\n  and test\n    ~~~sh\n    echo :)",
    "1. Build\n2. Next\n    ~~~sh\n    echo :)",
    "~~~\n> ~~~\n:)\n~~~",
    "~~~\n> ~~~\n:)",
    "> ~~~\n> :D\n> ~~~",
    "> ```\n> :)\n> ```",
    "[icon]: <icons/Happy :) face.svg>",
    "[ref]: /path/:D",
    "[`logo`]: <icons/Happy :) face.svg>",
    "- [icon]: <icons/Happy :) face.svg>",
    "1. Build\n   [icon]: <icons/Happy :) face.svg>",
    "www.example.test/(:D)",
    "www.example.test/:)",
    "www.bücher.de/(:D)",
    "7) confirm\n8)",
    "7) first\n   more detail\n8)",
    "7) first\nmore detail\n8)",
    "7) Build\n\n   Run the tests\nand check logs\n8)",
    " 7) first\n8)",
    "A) first\nB)",
    "A) first\n   more detail\nB)",
    "A) first\nmore detail\nB)",
    " A) first\nB)",
  ])("never converts inside or adjacent to %s on submit", (input) => {
    expect(convertTrailingEmoticon({ text: input, mentions: [] }).text).toBe(input);
  });

  it.each([
    "```\n:)",
    "~~~\n:D",
    "`inline :)",
    "`line one\n:)",
    "    :)",
    "Intro:\n\n    :)",
    "\t:D",
    "Title\n===\n    example :)",
    "Title\n---\n    example :)",
    "Intro\n2. Run tests\n\n    echo :)",
    "Steps\n01. Build\n    ~~~sh\n    echo :)",
    "1. Build\n    ~~~sh\n    echo :)",
    "1. Build\n  and test\n    ~~~sh\n    echo :)",
    "~~~\n> ~~~\n:)",
    "> ~~~\n> :D",
    "> ```\n> :)",
    "- ```\n  :)",
    "https://example.com/:)",
    "www.example.test/(:D)",
    "www.bücher.de/(:D)",
    "[link](/foo/:)",
    "[icon]: <icons/Happy :)",
    "[`logo`]: <icons/Happy :)",
    "- [icon]: <icons/Happy :)",
    "1. Build\n   [icon]: <icons/Happy :)",
    "foo:/",
    "12:3",
    "C:\\",
    "(option B)",
    "(step 8)",
    "7) confirm\n8)",
    "7) first\n   more detail\n8)",
    "7) first\nmore detail\n8)",
    "7) Build\n\n   Run the tests\nand check logs\n8)",
    " 7) first\n8)",
    "A) first\nB)",
    "A) first\n   more detail\nB)",
    "A) first\nmore detail\nB)",
    " A) first\nB)",
    "8)",
    "B)",
  ])("never converts live inside %s when typing space", (before) => {
    const after = `${before} `;

    expect(convertEmoticonOnInput(before, { text: after, mentions: [] }, after.length)).toBeNull();
  });

  it("never converts inside a tracked mention span", () => {
    const draft = {
      text: "@Alex :D ",
      mentions: [{ start: 0, text: "@Alex :D", token: "<@7>" }],
    };

    expect(convertEmoticonOnInput("@Alex :D", draft, draft.text.length)).toBeNull();
    expect(
      convertTrailingEmoticon({
        text: "@Alex :D",
        mentions: [{ start: 0, text: "@Alex :D", token: "<@7>" }],
      }).text,
    ).toBe("@Alex :D");
  });

  it("converts trailing emoticon before closing punctuation or parenthetical", () => {
    expect(convertTrailingEmoticon({ text: "thanks :)!", mentions: [] }).text).toBe("thanks 🙂!");
    expect(convertTrailingEmoticon({ text: "(thanks :))", mentions: [] }).text).toBe("(thanks 🙂)");
    expect(convertTrailingEmoticon({ text: "cool 8)", mentions: [] }).text).toBe("cool 😎");
    expect(convertTrailingEmoticon({ text: "nice B)", mentions: [] }).text).toBe("nice 😎");
  });

  it("reverts live conversion when soft-keyboard deleteContentBackward deletes the trailing space", () => {
    const live = convertEmoticonOnInput(
      "thanks :)!",
      { text: "thanks :)! ", mentions: [] },
      "thanks :)! ".length,
    );

    expect(live).not.toBeNull();

    if (live === null) return;

    const afterDelete = { text: live.draft.text.slice(0, -1), mentions: live.draft.mentions };

    const undone = undoEmoticonFromDeletedInput(
      live.draft.text,
      afterDelete,
      afterDelete.text.length,
      live.undo,
    );

    expect(undone).not.toBeNull();
    expect(undone?.draft.text).toBe("thanks :)! ");
    expect(undone?.caret).toBe("thanks :)! ".length);
    expect(undone?.suppressed).toEqual({ start: 7, raw: ":)" });
  });

  it("converts emoticons after a closed blockquoted fence or inside a 4-space paragraph continuation", () => {
    expect(
      convertTrailingEmoticon({ text: "> ~~~\n> :D\n> ~~~\n\noutside :)", mentions: [] }).text,
    ).toBe("> ~~~\n> :D\n> ~~~\n\noutside 🙂");
    expect(convertTrailingEmoticon({ text: "hi\n    :)", mentions: [] }).text).toBe("hi\n    🙂");
    expect(
      convertTrailingEmoticon({
        text: "1. Build\n    ~~~sh\n    echo :)\n    ~~~\n\n    done :)",
        mentions: [],
      }).text,
    ).toBe("1. Build\n    ~~~sh\n    echo :)\n    ~~~\n\n    done 🙂");
    expect(convertTrailingEmoticon({ text: "Thanks!\n8)", mentions: [] }).text).toBe("Thanks!\n😎");
    expect(
      convertTrailingEmoticon({ text: "7) first\n\nunrelated paragraph\n8)", mentions: [] }).text,
    ).toBe("7) first\n\nunrelated paragraph\n😎");
    expect(
      convertTrailingEmoticon({ text: "Intro\n1. Run tests\n\n    done :)", mentions: [] }).text,
    ).toBe("Intro\n1. Run tests\n\n    done 🙂");
  });
});
