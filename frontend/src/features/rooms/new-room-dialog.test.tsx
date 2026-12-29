import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { meFixture } from "../../api/testing.ts";
import type { RoomForm } from "../../gen/RoomForm.ts";
import type { User } from "../../gen/User.ts";
import { initialState } from "../../store/state.ts";
import { store } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import NewRoomDialog from "./new-room-dialog.tsx";
import { newRoomPreset } from "./new-room-store.ts";

function makeUser(id: number, name: string): User {
  return {
    id,
    name,
    role: "member",
    status: "active",
    bio: null,
    avatarUrl: `/users/${id}/avatar`,
    hasAvatar: false,
    customStatus: null,
    avatarIcon: null,
    agent: null,
    botAvatar: null,
    createdAt: "2026-03-01T00:00:00Z",
    updatedAt: "2026-03-01T00:00:00Z",
    accountName: name,
    pronouns: null,
    bannerUrl: null,
    bannerStillUrl: null,
  };
}

const VIEWER = makeUser(1, "Riel");

const MAYA = makeUser(2, "Maya Okafor");

const NEWCOMER = makeUser(3, "Zara Patel");

function openForm(users: readonly User[]): RoomForm {
  return {
    type: "open",
    roomId: null,
    name: "New room",
    iconName: null,
    displayName: "New room",
    userIds: [VIEWER.id],
    memberIds: [],
    candidateIds: users.map((user) => user.id),
    displayMemberIds: [],
    users: [...users],
    allowedTypes: ["open", "closed", "direct", "voice", "stage"],
    conversionTypes: [],
    canSubmit: true,
    canDelete: false,
    canLeave: false,
    groupCapable: false,
    defaultInvolvement: "mentions",
    stageRoles: [],
    topic: null,
    voiceBitrate: null,
    voiceUserLimit: null,
    postingMode: "normal",
  };
}

async function mountDialog(initialOpen = true) {
  store.setState({
    ...initialState,
    users: {
      [VIEWER.id]: VIEWER,
      [MAYA.id]: MAYA,
    },
    me: {
      ...meFixture,
      user: VIEWER,
    },
  });

  function Harness() {
    const [open, setOpen] = useState(initialOpen);

    return (
      <>
        <button type="button" onClick={() => setOpen(true)}>
          Open dialog
        </button>
        <button type="button" onClick={() => setOpen(false)}>
          Close dialog
        </button>
        <NewRoomDialog open={open} onOpenChange={setOpen} />
        <Outlet />
      </>
    );
  }

  const root = createRootRoute({ component: Harness });
  const index = createRoute({ getParentRoute: () => root, path: "/", component: () => null });

  const room = createRoute({
    getParentRoute: () => root,
    path: "/r/$roomId",
    component: () => null,
  });

  const router = createRouter({
    routeTree: root.addChildren([index, room]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  return router;
}

afterEach(() => {
  vi.restoreAllMocks();
  store.setState(initialState, true);
  newRoomPreset.setState({ kind: "open" });
});

describe("NewRoomDialog open-channel member picker", () => {
  it("consumes a second Enter in the empty member search input without submitting the dialog", async () => {
    vi.spyOn(actions.rooms, "newForm").mockResolvedValue(openForm([VIEWER, MAYA]));
    const create = vi.spyOn(actions.rooms, "create");
    const user = userEvent.setup();

    await mountDialog();

    const search = await screen.findByRole("combobox", { name: "Add people" });

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create channel" })).toHaveProperty(
        "disabled",
        false,
      ),
    );

    await user.type(search, "Maya");
    await user.keyboard("{Enter}");

    expect(await screen.findByRole("button", { name: "Remove Maya Okafor" })).toBeTruthy();
    expect(search).toHaveProperty("value", "");
    expect(document.activeElement).toBe(search);

    // Pressing Enter again while the search box is empty must be consumed (preventDefault)
    // so browsers do not implicitly submit the enclosing form.
    // Listen on `window` in bubble phase so React's delegated root keydown handler runs first.
    let secondEnterPrevented: boolean | null = null;

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Enter") {
        secondEnterPrevented = event.defaultPrevented;
      }
    };

    window.addEventListener("keydown", onKeyDown);

    try {
      await user.keyboard("{Enter}");
    } finally {
      window.removeEventListener("keydown", onKeyDown);
    }

    expect(secondEnterPrevented).toBe(true);
    expect(create).not.toHaveBeenCalled();
    expect(screen.getByRole("dialog", { name: "Create a channel" })).toBeTruthy();
  });

  it("focuses the search input when clicking the label or container without removing a selected chip", async () => {
    vi.spyOn(actions.rooms, "newForm").mockResolvedValue(openForm([VIEWER, MAYA]));
    const user = userEvent.setup();

    await mountDialog();

    const search = await screen.findByRole("combobox", { name: "Add people" });

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create channel" })).toHaveProperty(
        "disabled",
        false,
      ),
    );

    await user.type(search, "Maya");
    await user.keyboard("{Enter}");

    const removeButton = await screen.findByRole("button", { name: "Remove Maya Okafor" });
    const field = search.closest(".room-open-picker-field");

    expect(field).not.toBeNull();

    // Blur the input first, then click the container padding.
    await user.click(screen.getByLabelText("Name"));
    expect(document.activeElement).not.toBe(search);

    if (field !== null) {
      await user.click(field);
    }

    expect(screen.queryByRole("button", { name: "Remove Maya Okafor" })).toBe(removeButton);
    expect(document.activeElement).toBe(search);

    // Also verify clicking the explicit <label htmlFor={id}> focuses the input without removing the chip.
    const label = field?.querySelector("label");

    expect(label).not.toBeNull();
    await user.click(screen.getByLabelText("Name"));
    expect(document.activeElement).not.toBe(search);

    if (label !== null && label !== undefined) {
      await user.click(label);
    }

    expect(screen.queryByRole("button", { name: "Remove Maya Okafor" })).toBe(removeButton);
    expect(document.activeElement).toBe(search);
  });

  it("refreshes open-room candidates when the dialog is closed and reopened", async () => {
    const newForm = vi
      .spyOn(actions.rooms, "newForm")
      .mockResolvedValueOnce(openForm([VIEWER, MAYA]))
      .mockImplementationOnce(async () => {
        store.setState((state) => ({
          ...state,
          users: { ...state.users, [NEWCOMER.id]: NEWCOMER },
        }));

        return openForm([VIEWER, MAYA, NEWCOMER]);
      });

    const user = userEvent.setup();

    await mountDialog();

    const firstSearch = await screen.findByRole("combobox", { name: "Add people" });

    await waitFor(() => expect(newForm).toHaveBeenCalledTimes(1));

    await user.type(firstSearch, "Zara");
    expect(screen.getByText(/Nobody else matches/)).toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Create a channel" })).toBeNull(),
    );

    await user.click(screen.getByRole("button", { name: "Open dialog" }));

    await waitFor(() => expect(newForm).toHaveBeenCalledTimes(2));

    const secondSearch = await screen.findByRole("combobox", { name: "Add people" });

    await user.type(secondSearch, "Zara");

    expect(await screen.findByRole("option", { name: /Zara Patel/ })).toBeTruthy();
  });
});
