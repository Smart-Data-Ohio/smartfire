import { expect, it } from "vitest";
import { mentionsViewer } from "./message-mentions.ts";

it("highlights group chips for every reader except the author", () => {
  const message = {
    creatorId: 1,
    bodyHtml: '<p><span class="mention mention--group" data-group-mention="here">@here</span></p>',
  };

  expect(mentionsViewer(message, 7)).toBe(true);
  expect(mentionsViewer(message, 1)).toBe(false);
  expect(mentionsViewer(message, null)).toBe(false);
});

it("keeps literal words and escaped chip examples unhighlighted", () => {
  for (const bodyHtml of [
    "<p>@here</p>",
    '<code>&lt;span data-group-mention="here"&gt;@here&lt;/span&gt;</code>',
  ]) {
    expect(mentionsViewer({ creatorId: 1, bodyHtml }, 7)).toBe(false);
  }
});

it("keeps personal mention highlighting", () => {
  expect(
    mentionsViewer(
      { creatorId: 1, bodyHtml: '<span class="mention" data-user-id="7">Maya</span>' },
      7,
    ),
  ).toBe(true);
});
