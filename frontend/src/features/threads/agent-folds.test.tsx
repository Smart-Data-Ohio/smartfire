import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { meFixture, messageFixture, userFixture } from "../../api/testing.ts";
import type { Poll } from "../../gen/Poll.ts";
import type { MessageDTO, Timeline, User } from "../../store/model.ts";
import { emptyTimeline, initialState } from "../../store/state.ts";
import { store } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { ThreadTimeline } from "./thread-timeline.tsx";

const ROOM = 4;

const THREAD = 88;

const VIEWER = meFixture.user.id;

const MAYA = 2;

const EMBER = 40;

const SCOUT = 41;

const RELAY = 42;

function agent(id: number, name: string): User {
  return {
    ...userFixture(id, name),
    role: "bot",
    agent: { agentId: id, kind: "workspace", status: "idle", suspended: false, ownerName: null },
  };
}

const USERS: readonly User[] = [
  meFixture.user,
  userFixture(MAYA, "Maya"),
  agent(EMBER, "Ember"),
  agent(SCOUT, "Scout"),
  { ...userFixture(RELAY, "Relay"), role: "bot" },
];

function reply(id: number, creatorId: number, change: Partial<MessageDTO> = {}): MessageDTO {
  return messageFixture(id, ROOM, { creatorId, threadId: THREAD, ...change });
}

const POLL: Poll = {
  id: 1,
  messageId: 4,
  asOf: "2026-10-06T00:00:00.000Z",
  multiple: false,
  anonymous: false,
  closesAt: null,
  closedAt: null,
  closed: false,
  totalVotes: 0,
  options: [],
};

/** Replies 1, 2, 3… by each of `authors` in turn. */
function repliesBy(...authors: readonly number[]): MessageDTO[] {
  return authors.map((author, index) => reply(index + 1, author));
}

function hold(messages: readonly MessageDTO[], timeline: Partial<Timeline> = {}): void {
  store.setState({
    messages: Object.fromEntries(messages.map((message) => [message.id, message])),
    threadTimelines: {
      [THREAD]: {
        ...emptyTimeline,
        status: "ready",
        ids: messages.map((message) => message.id),
        ...timeline,
      },
    },
  });
}

async function open(
  messages: readonly MessageDTO[],
  {
    focus = null,
    replyCount = messages.length,
    timeline = {},
  }: {
    readonly focus?: number | null;
    readonly replyCount?: number;
    readonly timeline?: Partial<Timeline>;
  } = {},
): Promise<void> {
  hold(messages, timeline);

  const router = createRouter({
    routeTree: createRootRoute({
      component: () => (
        <ThreadTimeline
          threadId={THREAD}
          parent={null}
          replyCount={replyCount}
          ready
          focusMessageId={focus}
        />
      ),
    }),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());
  await waitFor(() => expect(rows().length).toBeGreaterThan(0));
}

/** The thread's rows in order: a reply by its number, a fold by its button, a day as "day". */
function rows(): string[] {
  const log = screen.getByRole("log", { name: "Replies" });

  return [
    ...log.querySelectorAll<HTMLElement>(
      "[data-message-id], .agent-fold button, .message-ignored, .day-divider",
    ),
  ].map((row) => {
    if (row.dataset.messageId !== undefined) return row.dataset.messageId;

    return row.matches(".agent-fold button")
      ? (row.querySelector(".tabular")?.textContent ?? "")
      : row.matches(".day-divider")
        ? "day"
        : "ignored";
  });
}

const show = (count: number) => `Show ${count} earlier agent replies`;

const hide = (count: number) => `Hide ${count} earlier agent replies`;

/** A fold's button; its accessible name goes on to say who wrote the replies. */
function toggle(name: string): HTMLElement {
  return screen.getByRole("button", { name: new RegExp(`^${name} from `) });
}

/** Gives the thread's list a height, and its content another. */
function layOut({ view, content }: { readonly view: number; readonly content: number }): void {
  const isLog = (element: Element) => element.getAttribute("role") === "log";

  vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: Element) {
    return isLog(this) ? view : 0;
  });
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: Element) {
    return isLog(this) ? content : 0;
  });
}

beforeEach(() => {
  // jsdom has no layout: a tall list of short rows, so virtua draws every one.
  Element.prototype.scrollTo = () => undefined;
  vi.stubGlobal(
    "ResizeObserver",
    class implements ResizeObserver {
      private readonly callback: ResizeObserverCallback;
      private readonly targets = new Set<Element>();

      constructor(callback: ResizeObserverCallback) {
        this.callback = callback;
      }

      observe(target: Element) {
        const height = target.getAttribute("role") === "log" ? 4000 : 40;

        this.targets.add(target);
        queueMicrotask(() => {
          if (!this.targets.has(target)) return;

          act(() =>
            this.callback(
              [
                {
                  target,
                  contentRect: new DOMRect(0, 0, 380, height),
                  borderBoxSize: [],
                  contentBoxSize: [],
                  devicePixelContentBoxSize: [],
                },
              ],
              this,
            ),
          );
        });
      }

      unobserve(target: Element) {
        this.targets.delete(target);
      }

      disconnect() {
        this.targets.clear();
      }
    },
  );
  vi.spyOn(HTMLElement.prototype, "offsetParent", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.parentElement;
  });
  window.matchMedia = (query: string) =>
    Object.assign(new EventTarget(), {
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
    });
  store.setState({
    me: meFixture,
    users: Object.fromEntries(USERS.map((user) => [user.id, user])),
  });
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  store.setState(initialState, true);
});

describe("agent replies in a thread", () => {
  it("stay in view up to three in a row", async () => {
    await open(repliesBy(MAYA, EMBER, SCOUT, EMBER));

    expect(rows()).toEqual(["day", "1", "2", "3", "4"]);
  });

  it.each([
    ["one agent", [EMBER, EMBER, EMBER, EMBER]],
    ["several agents and a bot", [EMBER, SCOUT, RELAY, EMBER]],
  ])("fold down to the latest from four in a row, by %s", async (_, authors) => {
    await open(repliesBy(MAYA, ...authors, MAYA));

    expect(rows()).toEqual(["day", "1", show(3), "5", "6"]);
    expect(toggle(show(3)).getAttribute("aria-expanded")).toBe("false");
  });

  it("show a face for each agent behind the line, three at most", async () => {
    store.setState((state) => ({ users: { ...state.users, 43: agent(43, "Quill") } }));
    await open(repliesBy(EMBER, SCOUT, EMBER, RELAY, 43, EMBER));

    expect(toggle(show(5)).querySelectorAll(".agent-avatar")).toHaveLength(3);
  });

  it("name the agents behind the line, once each", async () => {
    await open(repliesBy(EMBER, SCOUT, EMBER, RELAY, SCOUT));

    expect(
      screen.getByRole("button", { name: `${show(4)} from Ember, Scout and Relay` }),
    ).toBeTruthy();
  });

  it("name the latest reply's author, though the same agent wrote the ones behind it", async () => {
    await open(repliesBy(EMBER, EMBER, EMBER, EMBER));

    expect(screen.getByRole("article").querySelector(".message-author")?.textContent).toBe("Ember");
  });

  it.each([
    ["a person's reply", reply(4, MAYA)],
    ["someone not loaded yet", reply(4, 900)],
    [
      "a mention of the viewer",
      reply(4, EMBER, { bodyHtml: `<a data-user-id="${VIEWER}">@Ada</a>` }),
    ],
    ["a reply still streaming", reply(4, EMBER, { streaming: true })],
    ["a system note", reply(4, EMBER, { systemNote: true })],
    ["a poll", reply(4, EMBER, { poll: POLL })],
  ])("are split by %s, which stays in view", async (_, between) => {
    const [first, second, third] = repliesBy(EMBER, SCOUT, EMBER);
    const after = [5, 6, 7].map((id) => reply(id, SCOUT));

    await open([first, second, third, between, ...after].filter((each) => each !== undefined));
    expect(rows()).toEqual(["day", "1", "2", "3", "4", "5", "6", "7"]);

    act(() => hold([...[1, 2, 3, 8].map((id) => reply(id, EMBER)), between, ...after]));
    expect(rows()).toEqual(["day", show(3), "8", "4", "5", "6", "7"]);
  });

  it("are split by an ignored reply, which keeps its own line", async () => {
    await open([
      ...repliesBy(EMBER, EMBER, EMBER),
      reply(4, SCOUT, { ignored: true }),
      ...[5, 6, 7].map((id) => reply(id, EMBER)),
    ]);

    expect(rows()).toEqual(["day", "1", "2", "3", "ignored", "5", "6", "7"]);
  });

  it("are split by a new day, whose divider stays", async () => {
    const nextDay = { createdAt: "2026-10-07T12:00:00.000Z" };

    await open([
      ...repliesBy(EMBER, EMBER, EMBER),
      ...[4, 5, 6].map((id) => reply(id, EMBER, nextDay)),
    ]);
    expect(rows()).toEqual(["day", "1", "2", "3", "day", "4", "5", "6"]);

    act(() =>
      hold([
        ...repliesBy(EMBER, EMBER, EMBER, EMBER),
        ...[5, 6, 7, 8].map((id) => reply(id, EMBER, nextDay)),
      ]),
    );
    expect(rows()).toEqual(["day", show(3), "4", "day", show(3), "8"]);
  });

  it("open in order from the line, and fold again", async () => {
    const user = userEvent.setup();

    await open(repliesBy(MAYA, EMBER, SCOUT, EMBER, SCOUT));

    await user.click(toggle(show(3)));
    expect(rows()).toEqual(["day", "1", hide(3), "2", "3", "4", "5"]);
    expect(toggle(hide(3)).getAttribute("aria-expanded")).toBe("true");

    toggle(hide(3)).focus();
    await user.keyboard("{Enter}");
    expect(rows()).toEqual(["day", "1", show(3), "5"]);
  });

  it("open around a permalinked reply, until the reader folds them", async () => {
    const user = userEvent.setup();

    await open(repliesBy(EMBER, EMBER, EMBER, EMBER, MAYA, EMBER, EMBER, EMBER, EMBER), {
      focus: 2,
    });

    expect(rows()).toEqual(["day", hide(3), "1", "2", "3", "4", "5", show(3), "9"]);
    expect(document.querySelector('[data-message-id="2"]')?.getAttribute("data-focused")).toBe(
      "true",
    );

    await user.click(toggle(hide(3)));
    expect(rows()).toEqual(["day", show(3), "4", "5", show(3), "9"]);
  });

  it("fold the latest away when another arrives", async () => {
    await open(repliesBy(EMBER, EMBER, EMBER));
    expect(rows()).toEqual(["day", "1", "2", "3"]);

    act(() => hold(repliesBy(EMBER, EMBER, EMBER, SCOUT)));
    expect(rows()).toEqual(["day", show(3), "4"]);

    act(() => hold(repliesBy(EMBER, EMBER, EMBER, SCOUT, EMBER)));
    expect(rows()).toEqual(["day", show(4), "5"]);
  });

  it("stay open once opened, as the run grows at either end", async () => {
    const user = userEvent.setup();
    const run = [11, 12, 13, 14].map((id) => reply(id, EMBER));

    await open(run);
    await user.click(toggle(show(3)));

    act(() => hold([reply(9, SCOUT), reply(10, SCOUT), ...run, reply(15, EMBER)]));
    expect(rows()).toEqual(["day", hide(6), "9", "10", "11", "12", "13", "14", "15"]);

    await waitFor(() => toggle(hide(6)));
    await user.click(toggle(hide(6)));
    expect(rows()).toEqual(["day", show(6), "15"]);
  });

  it("ask once for the replies before a window they fold shorter than the view", async () => {
    layOut({ view: 600, content: 600 });
    const loadOlder = vi.spyOn(actions.threads, "loadOlder").mockResolvedValue(undefined);
    const run = repliesBy(EMBER, EMBER, EMBER, EMBER);

    await open(run, { timeline: { before: 1 } });
    await waitFor(() => expect(loadOlder).toHaveBeenCalledWith(THREAD));

    // A failed page: its spinner comes and goes, and the window still starts at the same reply.
    act(() => hold(run, { before: 1, loadingOlder: true }));
    act(() => hold(run, { before: 1 }));
    expect(loadOlder).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["taller than the view", { view: 600, content: 900 }],
    ["in a pane that isn't laid out", { view: 0, content: 0 }],
  ])("ask for nothing before a window %s", async (_, layout) => {
    layOut(layout);
    const loadOlder = vi.spyOn(actions.threads, "loadOlder").mockResolvedValue(undefined);

    await open(repliesBy(EMBER, EMBER, EMBER, EMBER), { timeline: { before: 1 } });
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));

    expect(loadOlder).not.toHaveBeenCalled();
  });

  it("ask for two pages by themselves, then leave the rest to a button", async () => {
    layOut({ view: 600, content: 600 });
    const loadOlder = vi.spyOn(actions.threads, "loadOlder").mockResolvedValue(undefined);
    const user = userEvent.setup();
    const from = (first: number) => [first, 31, 32, 33].map((id) => reply(id, EMBER));

    await open(from(30), { timeline: { before: 30 } });
    await waitFor(() => expect(loadOlder).toHaveBeenCalledTimes(1));

    act(() => hold(from(20), { before: 20 }));
    await waitFor(() => expect(loadOlder).toHaveBeenCalledTimes(2));

    act(() => hold(from(10), { before: 10 }));
    await act(() => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(loadOlder).toHaveBeenCalledTimes(2);

    await user.click(screen.getByRole("button", { name: "Show earlier replies" }));
    expect(loadOlder).toHaveBeenCalledTimes(3);
  });

  it("leave a trailing agent run unfolded while newer replies remain unloaded, and drop the earlier count", async () => {
    layOut({ view: 600, content: 600 });
    const loadOlder = vi.spyOn(actions.threads, "loadOlder").mockResolvedValue(undefined);
    vi.spyOn(actions.threads, "loadNewer").mockResolvedValue(undefined);
    const run = repliesBy(EMBER, EMBER, EMBER, EMBER, MAYA, SCOUT, SCOUT, SCOUT, SCOUT);

    await open(run, {
      replyCount: 50,
      timeline: { before: 1, after: 9 },
    });

    // The earlier run folds, while the trailing run at the unloaded newer edge stays open.
    expect(rows()).toEqual(["day", show(3), "4", "5", "6", "7", "8", "9"]);
    await waitFor(() => expect(loadOlder).toHaveBeenCalledTimes(1));

    act(() => hold(run, { before: 2, after: 9 }));
    await waitFor(() => expect(loadOlder).toHaveBeenCalledTimes(2));

    act(() => hold(run, { before: 3, after: 9 }));
    expect(screen.getByRole("button", { name: "Show earlier replies" })).toBeTruthy();
  });

  it("keep a read reply visible if a human reply between two short runs is deleted", async () => {
    await open(repliesBy(EMBER, EMBER, MAYA, SCOUT, SCOUT), { focus: 4 });
    expect(rows()).toEqual(["day", "1", "2", "3", "4", "5"]);

    act(() => hold([reply(1, EMBER), reply(2, EMBER), reply(4, SCOUT), reply(5, SCOUT)]));
    expect(rows()).toEqual(["day", "1", "2", "4", "5"]);
  });
});
