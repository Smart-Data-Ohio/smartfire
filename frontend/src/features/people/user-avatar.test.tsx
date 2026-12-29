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
  agent: { agentId: 40, kind: "personal", status: "idle", suspended: false },
};

const BOT: User = { ...userFixture(41, "Relay"), ...PICTURE, role: "bot" };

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
  it("is a circle for a person, with no badge", async () => {
    const row = await rowOf({ creatorId: 2 });

    expect(round(row)).toBe(true);
    expect(row.querySelector(".agent-badge")).toBeNull();
  });

  it("is a square for an agent or bot with a photo of its own, badged with what it is", async () => {
    const agent = await rowOf({ creatorId: 40 });

    expect(round(agent)).toBe(false);
    expect(agent.querySelector(".agent-badge")?.getAttribute("title")).toBe("Personal assistant");

    const bot = await rowOf({ creatorId: 41 });

    expect(round(bot)).toBe(false);
    expect(bot.querySelector(".agent-badge")?.textContent).toBe("Bot");
  });

  it("is a square for a webhook", async () => {
    const webhook = { name: "CI", username: null, avatarUrl: null };

    expect(round(await rowOf({ creatorId: 900, webhook }))).toBe(false);
  });

  it("is a rounded square elsewhere, as in the sidebar", () => {
    const { container } = render(<UserAvatar userId={2} />);

    expect(container.querySelector(".avatar")?.matches("[data-round]")).toBe(false);
  });
});
