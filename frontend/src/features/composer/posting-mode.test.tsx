import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { meFixture, roomDetailFixture } from "../../api/testing.ts";
import type { PostingMode } from "../../gen/PostingMode.ts";
import type { UserRole } from "../../gen/UserRole.ts";
import { beginRoomRequest } from "../../store/join-state.ts";
import { mutations, store } from "../../store/store.ts";
import { Composer } from "./composer.tsx";

const ROOM = 12;

const initialState = store.getState();

beforeEach(() => {
  store.setState(initialState, true);

  // jsdom has neither: the motion helpers and the send button ask for them.
  vi.stubGlobal("matchMedia", (media: string) =>
    Object.assign(new EventTarget(), { media, matches: false, onchange: null }),
  );
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
});

afterEach(() => vi.unstubAllGlobals());

function open(postingMode: PostingMode, role: UserRole) {
  const detail = roomDetailFixture(ROOM);

  store.setState({ me: { ...meFixture, user: { ...meFixture.user, role } } });
  mutations.setRoomDetail({ ...detail, room: { ...detail.room, postingMode } }, beginRoomRequest());
  render(<Composer roomId={ROOM} />);
}

it.each([
  ["agent_only", "administrator", "Only agents can post in this channel."],
  ["agent_only", "member", "Only agents can post in this channel."],
  ["admin_only", "member", "Only administrators can post in this channel."],
] as const)("replaces the composer in a %s room for a %s", (mode, role, status) => {
  open(mode, role);

  expect(screen.getByRole("status").textContent).toBe(status);
  expect(screen.queryByRole("textbox")).toBeNull();
});

it.each([
  ["normal", "member"],
  ["human_only", "member"],
  ["admin_only", "administrator"],
] as const)("keeps the composer in a %s room for a %s", (mode, role) => {
  open(mode, role);

  expect(screen.getByRole("textbox")).toBeDefined();
});
