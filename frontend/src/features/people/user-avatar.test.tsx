import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { messageFixture, userFixture } from "../../api/testing.ts";
import type { MessageDTO, User } from "../../store/model.ts";
import { initialState } from "../../store/state.ts";
import { store } from "../../store/store.ts";
import { MessageRow } from "../room/message-row.tsx";
import { UserAvatar } from "./user-avatar.tsx";

const PICTURE = { hasAvatar: true, avatarUrl: "/blobs/face.png" };

const PERSON: User = { ...userFixture(2, "Maya"), ...PICTURE };

const AGENT: User = {
  ...userFixture(40, "Ember"),
  ...PICTURE,
  role: "bot",
  agent: { agentId: 40, kind: "personal", status: "idle", suspended: false, ownerName: null },
};

const BOT: User = { ...userFixture(41, "Relay"), ...PICTURE, role: "bot" };

const WEBHOOK = { name: "CI", username: null, avatarUrl: null };

/** A message's row, inside a router: an agent's name links to its profile. */
async function rowOf(change: Partial<MessageDTO>): Promise<HTMLElement> {
  const router = createRouter({
    routeTree: createRootRoute({
      component: () => (
        <MessageRow
          message={messageFixture(1, 4, change)}
          groupStart
          mentionsMe={false}
          focused={false}
          live={false}
        />
      ),
    }),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  const { container } = render(<RouterProvider router={router} />);

  await act(() => router.load());

  return container;
}

/** Whether the message's author is drawn as a circle. */
function round(row: HTMLElement): boolean | undefined {
  return row.querySelector(".message-gutter .avatar")?.matches("[data-round]");
}

beforeEach(() => {
  // jsdom has no matchMedia; an agent's avatar asks it for the theme.
  window.matchMedia = (query: string) =>
    Object.assign(new EventTarget(), {
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
    });
  store.setState({ users: { 2: PERSON, 40: AGENT, 41: BOT } });
});

afterEach(() => {
  store.setState(initialState, true);
});

describe("a message's author", () => {
  it.each([
    ["a circle for a person", { creatorId: 2 }, true],
    ["a square for an agent with a photo of its own", { creatorId: 40 }, false],
    ["a square for a bot with a photo of its own", { creatorId: 41 }, false],
    ["a square for a webhook", { creatorId: 900, webhook: WEBHOOK }, false],
  ])("is %s", async (_, change, circle) => {
    expect(round(await rowOf(change))).toBe(circle);
  });
});

describe("an author in a list", () => {
  it("is a square until their account is known: a webhook's bot is never listed", () => {
    const drawn = (userId: number) =>
      render(<UserAvatar userId={userId} roundPeople />)
        .container.querySelector(".avatar")
        ?.matches("[data-round]");

    expect(drawn(900)).toBe(false);
    expect(drawn(2)).toBe(true);
  });
});
