import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { createRef } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { MentionTextarea, mentionSegments } from "./mention-textarea.tsx";

afterEach(() => {
  cleanup();
});

describe("mentionSegments", () => {
  it("splits tracked mentions from surrounding text and ignores stale or overlapping ranges", () => {
    const segments = mentionSegments("Hi @Maya Okafor and @Maya", [
      { start: 3, text: "@Maya Okafor", token: "<@2>" },
      { start: 6, text: "@stale", token: "<@3>" },
      { start: 20, text: "@Wrong", token: "<@4>" },
    ]);

    expect(segments).toEqual([
      { kind: "text", start: 0, text: "Hi " },
      { kind: "mention", start: 3, text: "@Maya Okafor" },
      { kind: "text", start: 15, text: " and @Maya" },
    ]);
  });
});

describe("MentionTextarea", () => {
  it("renders mark spans only for tracked mentions and keeps plain typed @names unhighlighted", () => {
    const { container } = render(
      <MentionTextarea
        aria-label="Message"
        value="Hey @Maya Okafor, tell @Alex about @Twin"
        mentions={[
          { start: 4, text: "@Maya Okafor", token: "<@2>" },
          { start: 35, text: "@Twin", token: "<@9>" },
        ]}
        onChange={() => undefined}
      />,
    );

    const marks = [...container.querySelectorAll("mark.composer-mention-highlight")];

    expect(marks.map((mark) => mark.textContent)).toEqual(["@Maya Okafor", "@Twin"]);
    expect(container.querySelector(".mention-textarea-backdrop")?.getAttribute("aria-hidden")).toBe(
      "true",
    );
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveProperty(
      "value",
      "Hey @Maya Okafor, tell @Alex about @Twin",
    );
  });

  it("appends a zero-width space for a trailing newline and syncs scrollTop", () => {
    const ref = createRef<HTMLTextAreaElement>();

    const { container } = render(
      <MentionTextarea
        ref={ref}
        aria-label="Message"
        value={"Line one\n"}
        mentions={[]}
        onChange={() => undefined}
      />,
    );

    const backdrop = container.querySelector<HTMLDivElement>(".mention-textarea-backdrop");

    if (backdrop === null || ref.current === null) {
      throw new Error("missing backdrop or textarea");
    }

    expect(backdrop.textContent).toBe("Line one\n\u200b");
    ref.current.scrollTop = 48;
    fireEvent.scroll(ref.current);
    expect(backdrop.scrollTop).toBe(48);
  });
});
