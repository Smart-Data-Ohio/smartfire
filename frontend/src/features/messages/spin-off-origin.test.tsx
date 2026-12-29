import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { messageFixture } from "../../api/testing.ts";
import type { SpinOffItem } from "../../gen/SpinOffItem.ts";
import { initialState } from "../../store/state.ts";
import { mutations, store, useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { SpinOffOriginStrip } from "./spin-off-origin.tsx";

const CHILD = messageFixture(40, 3, {
  spunOffFrom: {
    id: 9,
    sourceMessageId: 12,
    sourceRoomId: 5,
    sourceThreadId: 6,
    title: "general",
    spinOffTitle: "Launch plan",
    canRename: true,
  },
});

const RENAMED: SpinOffItem = {
  id: 9,
  parentMessageId: 12,
  childRoomId: 3,
  childMessageId: CHILD.id,
  childThreadId: null,
  title: "Launch plan",
  creator: { id: 7, name: "Ada", avatarUrl: "/avatar.png", role: "member", bot: false },
  createdAt: CHILD.createdAt,
  replyCount: 0,
  lastReplyAt: null,
};

function Strip() {
  const message = useStore((state) => state.messages[CHILD.id]);

  return message === undefined ? null : <SpinOffOriginStrip message={message} />;
}

async function show(onKeyDown: () => void = vi.fn()) {
  const router = createRouter({
    history: createMemoryHistory(),
    routeTree: createRootRoute({
      component: () => (
        // oxlint-disable-next-line jsx-a11y/no-static-element-interactions
        <div onKeyDown={onKeyDown}>
          <Strip />
        </div>
      ),
    }),
  });

  render(<RouterProvider router={router} />);
  await userEvent.click(await screen.findByRole("button", { name: "Rename spin-off" }));

  return screen.getByRole("textbox", { name: "Spin-off title" });
}

describe("SpinOffOriginStrip", () => {
  beforeEach(() => {
    store.setState({ ...initialState, messages: { [CHILD.id]: CHILD } }, true);
  });

  afterEach(() => vi.restoreAllMocks());

  it("starts editing in the title, and Escape leaves it as it was", async () => {
    const rename = vi.spyOn(actions.spinOffs, "rename");
    const outside = vi.fn();
    const input = await show(outside);

    expect(document.activeElement).toBe(input);
    outside.mockClear();
    await userEvent.type(input, "!{Escape}");

    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.getByText("Launch plan")).toBeTruthy();
    expect(rename).not.toHaveBeenCalled();
    // The "!" reached the row; Escape would have closed what's around it.
    expect(outside).toHaveBeenCalledOnce();
  });

  it("shows the new title once it's saved", async () => {
    const rename = vi
      .spyOn(actions.spinOffs, "rename")
      .mockImplementation(async (messageId, title) => {
        mutations.setSpinOffTitle(messageId, title);

        return { ...RENAMED, title };
      });

    const input = await show();

    await userEvent.clear(input);
    await userEvent.type(input, "Release follow-up{Enter}");
    expect(rename).toHaveBeenCalledExactlyOnceWith(CHILD.id, "Release follow-up");
    expect(await screen.findByText("Release follow-up")).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
  });
});
