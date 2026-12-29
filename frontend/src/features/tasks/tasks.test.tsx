import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { taskFixture, userFixture } from "../../api/testing.ts";
import type { ActOnTask } from "../../gen/ActOnTask.ts";
import type { TaskItem } from "../../gen/TaskItem.ts";
import type { TaskSource } from "../../gen/TaskSource.ts";
import { mutations } from "../../store/store.ts";
import { TaskCard } from "./task-card.tsx";
import { chosenOptions, setTaskDraft } from "./task-drafts.ts";
import { chosenLabels, linkedText, unquotedSources } from "./task-format.ts";
import { parseTasksSearch, taskQueryOf } from "./tasks-search.ts";

const NOW = Date.parse("2026-10-06T16:30:00.000Z");

const LOST: TaskSource = { messageId: 31, available: false, preview: null };

const QUOTED: TaskSource = {
  messageId: 30,
  available: true,
  preview: {
    creatorId: 2,
    roomId: 3,
    roomName: "engineering",
    threadId: null,
    body: "The limiter is <b>ready</b>",
    createdAt: "2026-10-06T15:00:00.000Z",
  },
};

describe("the page's query", () => {
  it("keeps what it knows and drops the rest", () => {
    expect(parseTasksSearch({ tab: "archived", sort: "agent", direction: "desc" })).toEqual({
      tab: "archived",
      sort: "agent",
      direction: "desc",
    });
    expect(parseTasksSearch({ tab: "open", sort: "size", direction: 1 })).toEqual({});
  });

  it("starts in the viewer's order, and the archive with the latest", () => {
    expect(taskQueryOf({})).toEqual({ archived: false, sort: "manual", direction: "asc" });
    expect(taskQueryOf({ tab: "archived" })).toEqual({
      archived: true,
      sort: "latest",
      direction: "desc",
    });
    expect(taskQueryOf({ sort: "manual", direction: "desc" }).direction).toBe("asc");
    expect(taskQueryOf({ sort: "channel" }).direction).toBe("asc");
  });
});

describe("an item's text", () => {
  it("sets web addresses apart, less the punctuation after them", () => {
    expect(linkedText("See https://a.example/x?y=1). Then (http://b.example).")).toEqual([
      { text: "See ", href: null },
      { text: "https://a.example/x?y=1", href: "https://a.example/x?y=1" },
      { text: "). Then (", href: null },
      { text: "http://b.example", href: "http://b.example" },
      { text: ").", href: null },
    ]);
    const url = "https://en.wikipedia.org/wiki/Task_(computing)";

    expect(linkedText(`(${url}).`)).toEqual([
      { text: "(", href: null },
      { text: url, href: url },
      { text: ").", href: null },
    ]);
    expect(linkedText("javascript:alert(1)")).toEqual([
      { text: "javascript:alert(1)", href: null },
    ]);
  });

  it("follows its blocks with the sources they don't quote", () => {
    const item = taskFixture(1, {
      blocks: [{ type: "quote", messageId: 30 }],
      sources: [QUOTED, LOST],
    });

    expect(unquotedSources(item)).toEqual([LOST]);
  });

  it("names the options an answer chose that are still there", () => {
    const answer = { optionIds: ["high", "gone"], body: null, message: null };

    expect(chosenLabels(taskFixture(1, { answer }))).toEqual(["300 a minute"]);
  });

  it("drops a draft's choices an edit took away", () => {
    const draft = { version: 1, optionIds: ["low", "gone"], body: "" };

    expect(chosenOptions(taskFixture(1), draft)).toEqual(["low"]);
  });
});

describe("a task's card", () => {
  const onSeen = vi.fn<(taskId: number) => void>();
  const onAct = vi.fn<(item: TaskItem, request: ActOnTask) => Promise<void>>();

  beforeEach(() => {
    onAct.mockResolvedValue(undefined);
    mutations.mergeUsers([userFixture(9, "Ember"), userFixture(2, "Jonah")]);
  });

  afterEach(() => {
    vi.clearAllMocks();
    setTaskDraft(1, null);
    mutations.reset();
  });

  async function mount(change: Partial<TaskItem> = {}) {
    const root = createRootRoute({
      component: () => (
        <TaskCard
          item={taskFixture(1, change)}
          now={NOW}
          motion={undefined}
          reorder={null}
          onSeen={onSeen}
          onAct={onAct}
        />
      ),
    });

    const paths = ["/r/$roomId", "/r/$roomId/m/$messageId", "/r/$roomId/t/$threadId"];
    const routes = paths.map((path) => createRoute({ getParentRoute: () => root, path }));

    const router = createRouter({
      routeTree: root.addChildren(routes),
      history: createMemoryHistory({ initialEntries: ["/"] }),
    });

    render(<RouterProvider router={router} />);
    await act(() => router.load());

    return userEvent.setup();
  }

  const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });

  it("answers with one option, which lets go when it's chosen again", async () => {
    const user = await mount();
    const low = screen.getByRole<HTMLInputElement>("radio", { name: "100 a minute" });

    expect(button("Answer").disabled).toBe(true);
    await user.click(low);
    expect(button("Answer").disabled).toBe(false);
    await user.click(low);
    expect(low.checked).toBe(false);
    await user.click(low);
    await user.click(screen.getByRole("radio", { name: "300 a minute" }));
    await user.click(button("Answer"));

    expect(onAct).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: 1 }), {
      action: "answer",
      version: 1,
      optionIds: ["high"],
      body: "",
    });
  });

  it("answers with several options and a reply, sent with Ctrl+Enter", async () => {
    const user = await mount({ multiple: true, version: 4 });

    await user.click(screen.getByRole("checkbox", { name: "300 a minute" }));
    await user.click(screen.getByRole("checkbox", { name: "100 a minute" }));
    await user.type(screen.getByRole("textbox"), "Both.{Control>}{Enter}{/Control}");

    expect(onAct).toHaveBeenCalledExactlyOnceWith(expect.anything(), {
      action: "answer",
      version: 4,
      optionIds: ["low", "high"],
      body: "Both.",
    });
  });

  it("keeps the reply but drops choices when an edit reuses an option id", async () => {
    setTaskDraft(1, { version: 1, optionIds: ["low"], body: "Wait" });
    const user = await mount({ version: 2, options: [{ id: "low", label: "Ship it" }] });

    expect(screen.getByRole<HTMLInputElement>("radio").checked).toBe(false);
    await user.type(screen.getByRole("textbox"), "!");
    await user.click(button("Answer"));
    expect(onAct).toHaveBeenCalledExactlyOnceWith(expect.anything(), {
      action: "answer",
      version: 2,
      optionIds: [],
      body: "Wait!",
    });
  });

  it("only closes an item whose conversation is gone", async () => {
    const { destination } = taskFixture(1);
    const user = await mount({ destination: { ...destination, kind: "room", available: false } });

    expect(screen.getByText("Conversation unavailable")).toBeTruthy();
    expect(screen.getByRole<HTMLTextAreaElement>("textbox").disabled).toBe(true);
    await user.click(button("Dismiss"));
    expect(onAct).toHaveBeenCalledExactlyOnceWith(expect.anything(), {
      action: "dismiss",
      version: 1,
    });
  });

  it("shows quotes as text, and says nothing of a message out of reach", async () => {
    await mount({
      blocks: [
        { type: "quote", messageId: 30 },
        { type: "quote", messageId: 31 },
      ],
      sources: [QUOTED, LOST],
    });

    expect(screen.getByText("The limiter is <b>ready</b>")).toBeTruthy();
    expect(screen.getByRole("link", { name: "engineering" }).getAttribute("href")).toBe(
      "/r/3/m/30",
    );
    expect(screen.getAllByText("Message unavailable")).toHaveLength(1);
  });

  it("shows what a closed item came to, and restores it", async () => {
    const user = await mount({
      state: "closed",
      closureReason: "answered",
      answer: {
        optionIds: ["low"],
        body: "For now.",
        message: { id: 40, roomId: 3, threadId: 5 },
      },
    });

    expect(screen.getByText("Answered")).toBeTruthy();
    expect(screen.getByText("For now.")).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.getByRole("link", { name: "View answer" }).getAttribute("href")).toContain(
      "/r/3/t/5",
    );
    await user.click(button("Restore"));
    expect(onAct).toHaveBeenCalledExactlyOnceWith(expect.anything(), {
      action: "restore",
      version: 1,
    });
  });

  it("says an unread item was seen, once", async () => {
    await mount();
    await waitFor(() => expect(onSeen).toHaveBeenCalledExactlyOnceWith(1));
  });

  it("says nothing of an item already seen", async () => {
    await mount({ unread: false });
    expect(onSeen).not.toHaveBeenCalled();
  });
});
