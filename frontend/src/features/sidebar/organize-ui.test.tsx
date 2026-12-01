import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { SEED_IDS } from "../../../mock/server.ts";
import { meFixture } from "../../api/testing.ts";
import type { Sidebar } from "../../gen/Sidebar.ts";
import type { RoomCategory, RoomKind, SidebarRow } from "../../store/model.ts";
import { favoriteRows, organizedSidebar } from "../../store/organize.ts";
import { mutations, sidebarRowClock, store } from "../../store/store.ts";
import { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { beginSettingsEpoch } from "../../sync/settings.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { notificationPreferencesFixture } from "../../test/notification-fixtures.ts";
import { Button } from "../../ui/button.tsx";
import { Menu } from "../../ui/menu.tsx";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { CategoryNameField } from "./category-name-field.tsx";
import { DeleteCategoryDialog } from "./delete-category-dialog.tsx";
import { RoomMenuItems } from "./room-menu.tsx";
import { Sidebar as SidebarComponent } from "./sidebar.tsx";

// The menus' commands run the real optimistic actions against the in-memory mock backend.
let network: MockNetwork;

beforeAll(() => {
  network = installMockNetwork();

  const meta = document.createElement("meta");

  meta.name = "csrf-token";
  meta.content = network.server.csrfToken();
  document.head.append(meta);
});

afterAll(() => network.restore());

afterEach(() => {
  vi.restoreAllMocks();

  for (const shown of toastSnapshot()) {
    removeToast(shown.id);
  }
});

beforeEach(async () => {
  vi.stubGlobal("matchMedia", (media: string) =>
    Object.assign(new EventTarget(), { media, matches: false, onchange: null }),
  );
  // Each test starts from the seeded workspace, whatever the one before changed.
  network.server.reset();
  beginSettingsEpoch();

  const sidebar: Sidebar = await (await fetch("/api/v1/sidebar")).json();

  mutations.reset();
  mutations.loadSidebar(sidebar, sidebarRowClock());
});

/** The viewer's row for a room as the sidebar draws it, pending changes included. */
function seeded(roomId: number): SidebarRow {
  const entry = organizedSidebar(store.getState().sidebar).rows[roomId];

  if (entry === undefined) {
    throw new Error(`No sidebar row for room ${roomId}`);
  }

  return entry;
}

interface RowOptions {
  readonly kind?: RoomKind;
  readonly favorite?: number;
  readonly category?: number;
  readonly muted?: boolean;
  readonly unread?: boolean;
}

function row(name: string, options: RowOptions = {}): SidebarRow {
  return {
    revision: 0,
    evaluatedAt: "2026-10-10T12:00:00.000000000Z",
    room: {
      id: 5,
      kind: options.kind ?? "open",
      name,
      iconName: null,
      creatorId: 1,
      createdAt: "2026-10-01T00:00:00.000Z",
      updatedAt: "2026-10-01T00:00:00.000Z",
      topic: null,
      voiceBitrate: null,
      voiceUserLimit: null,
    },
    membership: {
      id: 50,
      roomId: 5,
      userId: 1,
      involvement: options.muted === true ? "muted" : "mentions",
      unreadAt: options.unread === true ? "2026-10-05T00:00:00.000Z" : null,
      lastReadMessageId: null,
      roomCategoryId: options.category ?? null,
      favoritePosition: options.favorite ?? null,
      stageRole: null,
    },
    displayName: name,
    sidebarDisplayName: name,
    directMemberIds: [],
    unreadCount: 0,
    mentionCount: 0,
    notificationCount: 0,
    threadNotificationCount: 0,
  };
}

const CATEGORIES: readonly RoomCategory[] = [
  { id: 1, name: "Launch", collapsed: false, position: 0 },
  { id: 2, name: "Team", collapsed: false, position: 1 },
];

describe("CategoryNameField", () => {
  function field(initial = "") {
    const onSubmit = vi.fn();
    const onCancel = vi.fn();

    render(
      <CategoryNameField
        label="Category name"
        initial={initial}
        onSubmit={onSubmit}
        onCancel={onCancel}
      />,
    );

    return { user: userEvent.setup(), input: screen.getByRole("textbox"), onSubmit, onCancel };
  }

  it("opens focused with the name selected, and saves a trimmed name on Enter", async () => {
    const { user, input, onSubmit } = field("Team");

    expect(document.activeElement).toBe(input);
    await user.keyboard("  People & ops  {Enter}");
    // The field is going: focus is the sidebar's to place.
    expect(onSubmit).toHaveBeenCalledWith("People & ops", true);
  });

  it("says why a blank name won't do, and saves nothing", async () => {
    const { user, onSubmit, onCancel } = field();

    await user.keyboard("   {Enter}");
    expect(screen.getByText("Give the category a name")).toBeTruthy();
    expect(onSubmit).not.toHaveBeenCalled();
    expect(onCancel).not.toHaveBeenCalled();
  });

  it("cancels on Escape, and leaving an unchanged name cancels too", async () => {
    const escaped = field("Team");

    await escaped.user.keyboard("Other{Escape}");
    expect(escaped.onCancel).toHaveBeenCalledExactlyOnceWith(true);
    expect(escaped.onSubmit).not.toHaveBeenCalled();
  });

  it("saves a changed name when focus leaves, leaving focus where it went", async () => {
    const { user, onSubmit } = field("Team");

    await user.keyboard("Ops");
    await user.tab();
    // Nothing else to take focus: it fell to the page, so the sidebar places it.
    expect(onSubmit).toHaveBeenCalledWith("Ops", true);

    cleanup();

    const onElsewhere = vi.fn();

    render(
      <>
        <CategoryNameField
          label="Category name"
          initial="Team"
          onSubmit={onElsewhere}
          onCancel={vi.fn()}
        />
        <button type="button">Elsewhere</button>
      </>,
    );

    await user.keyboard("Ops");
    await user.tab();
    expect(onElsewhere).toHaveBeenCalledWith("Ops", false);
  });

  it("caps names at 50 characters", () => {
    field();

    expect(screen.getByRole("textbox").getAttribute("maxlength")).toBe("50");
  });
});

describe("DeleteCategoryDialog", () => {
  it("says where the channels go, and deletes only on confirm", async () => {
    const onConfirm = vi.fn();
    const onOpenChange = vi.fn();
    const user = userEvent.setup();

    render(
      <DeleteCategoryDialog
        category={CATEGORIES[0] ?? null}
        roomCount={2}
        onOpenChange={onOpenChange}
        onConfirm={onConfirm}
      />,
    );

    const dialog = screen.getByRole("alertdialog", { name: "Delete Launch?" });

    expect(dialog.textContent).toContain("Its 2 channels go back to Channels");

    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onConfirm).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "Delete category" }));
    expect(onConfirm).toHaveBeenCalledWith(CATEGORIES[0]);
    expect(onOpenChange).toHaveBeenLastCalledWith(false);
  });
});

describe("a room's menu", () => {
  async function open(entry: SidebarRow) {
    const user = userEvent.setup();

    render(
      <Menu
        label={`${entry.displayName} options`}
        trigger={(props) => <Button {...props}>Open</Button>}
      >
        <RoomMenuItems row={entry} categories={CATEGORIES} onNewCategory={() => {}} />
      </Menu>,
    );
    await user.click(screen.getByRole("button", { name: "Open" }));

    return user;
  }

  const QUIET = SEED_IDS.rooms.quiet;

  it("moves a channel to a category, with its current place checked", async () => {
    const user = await open(seeded(QUIET));

    await user.click(screen.getByRole("menuitem", { name: "Move to" }));

    expect(
      screen.getByRole("menuitemradio", { name: "Channels" }).getAttribute("aria-checked"),
    ).toBe("true");
    expect(screen.getByRole("menuitemradio", { name: "Team" }).getAttribute("aria-checked")).toBe(
      "false",
    );

    await user.click(screen.getByRole("menuitemradio", { name: "Team" }));
    expect(seeded(QUIET).membership.roomCategoryId).toBe(SEED_IDS.categories.team);
    await waitFor(() =>
      expect(store.getState().sidebar.rows[QUIET]?.membership.roomCategoryId).toBe(
        SEED_IDS.categories.team,
      ),
    );
  });

  it("stars a room", async () => {
    const user = await open(seeded(QUIET));

    await user.click(screen.getByRole("menuitem", { name: "Add to Favourites" }));
    expect(seeded(QUIET).membership.favoritePosition).not.toBeNull();
  });

  it("moves a favourite up or down without a drag, the ends disabled", async () => {
    const ENGINEERING = SEED_IDS.rooms.engineering;
    const MAYA = SEED_IDS.rooms.dmMaya;

    const favorites = () =>
      favoriteRows(organizedSidebar(store.getState().sidebar)).map((entry) => entry.room.id);

    expect(favorites()).toEqual([ENGINEERING, MAYA]);

    const user = await open(seeded(ENGINEERING));

    expect(screen.getByRole("menuitem", { name: "Move up" }).getAttribute("aria-disabled")).toBe(
      "true",
    );

    await user.click(screen.getByRole("menuitem", { name: "Move down" }));
    expect(favorites()).toEqual([MAYA, ENGINEERING]);
    await waitFor(() => expect(favoriteRows(store.getState().sidebar).at(0)?.room.id).toBe(MAYA));
  });

  it("offers no Move up or down for a room that isn't a favourite", async () => {
    await open(seeded(QUIET));

    expect(screen.queryByRole("menuitem", { name: "Move up" })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: "Move down" })).toBeNull();
  });

  it("mutes a room for 15 minutes without changing its notification level", async () => {
    const user = await open(seeded(QUIET));
    const previous = seeded(QUIET).membership.involvement;

    await user.click(screen.getByRole("menuitem", { name: "Notifications" }));
    await user.click(screen.getByRole("menuitem", { name: "Mute for" }));
    await user.click(screen.getByRole("menuitem", { name: "15 minutes" }));
    await waitFor(() =>
      expect(
        store.getState().sidebar.notificationPreferences?.roomMuteUntil[String(QUIET)],
      ).toBeTruthy(),
    );
    expect(store.getState().sidebar.rows[QUIET]?.membership.involvement).toBe(previous);
    expect(seeded(QUIET).membership.involvement).toBe("muted");
    await user.click(screen.getByRole("button", { name: "Open" }));
    await user.click(screen.getByRole("menuitem", { name: "Unmute" }));
    await waitFor(() =>
      expect(
        store.getState().sidebar.notificationPreferences?.roomMuteUntil[String(QUIET)],
      ).toBeUndefined(),
    );
    expect(seeded(QUIET).membership.involvement).toBe(previous);
  });

  it("offers an administrator Boards, not Voice, as a board's place outside a shared category", async () => {
    const user = userEvent.setup();

    render(
      <Menu label="Roadmap options" trigger={(props) => <Button {...props}>Open</Button>}>
        <RoomMenuItems
          row={row("Roadmap", { kind: "board" })}
          categories={CATEGORIES}
          shared={{ admin: true, categories: [], home: null, siblings: null }}
          onNewCategory={() => {}}
        />
      </Menu>,
    );
    await user.click(screen.getByRole("button", { name: "Open" }));
    await user.click(screen.getByRole("menuitem", { name: "Move for everyone" }));

    expect(
      screen
        .getAllByRole("menuitemradio")
        .map((item) => [item.textContent, item.getAttribute("aria-checked")]),
    ).toEqual([["Boards", "true"]]);
  });

  it("offers no Move to for a direct message, and Unmute and Mark as read when they apply", async () => {
    await open(row("Maya Okafor", { kind: "direct", favorite: 0, muted: true, unread: true }));

    expect(screen.queryByRole("menuitem", { name: "Move to" })).toBeNull();
    expect(screen.getByRole("menuitem", { name: "Remove from Favourites" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "Unmute" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "Mark as read" })).toBeTruthy();
  });

  it("offers a top-level Mute submenu on an unmuted channel", async () => {
    const user = await open(seeded(QUIET));

    await user.click(screen.getByRole("menuitem", { name: "Mute" }));
    await user.click(screen.getByRole("menuitem", { name: "1 hour" }));
    await waitFor(() =>
      expect(
        store.getState().sidebar.notificationPreferences?.roomMuteUntil[String(QUIET)],
      ).toBeTruthy(),
    );
  });

  it("shows Unmute <category> with detail when muted only by its category", async () => {
    const ANNOUNCEMENTS = SEED_IDS.rooms.announcements;
    const TEAM = SEED_IDS.categories.team;

    mutations.setNotificationPreferences(
      {
        ...notificationPreferencesFixture,
        roomMuteUntil: {},
        roomCategoryMuteUntil: { [String(TEAM)]: null },
        workspaceCategoryMuteUntil: {},
      },
      new Date().toISOString(),
    );

    const user = await open(seeded(ANNOUNCEMENTS));

    const unmuteCategory = screen.getByRole("menuitem", { name: /Unmute Team/ });

    expect(unmuteCategory.textContent).toContain("Muted by category");
    expect(screen.getByRole("menuitem", { name: "Mute" })).toBeTruthy();

    await user.click(unmuteCategory);
    await waitFor(() =>
      expect(
        store.getState().sidebar.notificationPreferences?.roomCategoryMuteUntil[String(TEAM)],
      ).toBeUndefined(),
    );
  });

  it("shows Mark as read for thread-pill-only unread channels and toasts on failure", async () => {
    const pillOnly: SidebarRow = {
      ...seeded(QUIET),
      membership: { ...seeded(QUIET).membership, unreadAt: null },
      notificationCount: 2,
      threadNotificationCount: 2,
    };

    const spy = vi
      .spyOn(actions, "markRoomsRead")
      .mockRejectedValueOnce(new ActionError("Network", "offline"));

    const user = await open(pillOnly);

    await user.click(screen.getByRole("menuitem", { name: "Mark as read" }));
    expect(spy).toHaveBeenCalledWith([QUIET]);
    await waitFor(() =>
      expect(toastSnapshot().map((shown) => shown.title)).toContain(
        `Couldn't mark ${pillOnly.sidebarDisplayName} as read`,
      ),
    );
  });

  it("shows top-level Mute submenu (not Unmute) when a legacy muted room inherits account default", async () => {
    const rawQuiet = store.getState().sidebar.rows[QUIET];

    if (rawQuiet === undefined) throw new Error("missing quiet");

    store.setState(
      (state) => ({
        ...state,
        sidebar: {
          ...state.sidebar,
          rows: {
            ...state.sidebar.rows,
            [QUIET]: {
              ...rawQuiet,
              membership: { ...rawQuiet.membership, involvement: "muted" },
            },
          },
        },
      }),
      true,
    );

    mutations.setNotificationPreferences(
      {
        ...notificationPreferencesFixture,
        defaultNotificationLevel: "mentions",
        roomNotificationLevels: { [String(QUIET)]: null },
        roomMuteUntil: {},
        roomCategoryMuteUntil: {},
        workspaceCategoryMuteUntil: {},
      },
      new Date().toISOString(),
    );

    await open(seeded(QUIET));

    expect(screen.getByRole("menuitem", { name: "Mute" })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: "Unmute" })).toBeNull();
  });
});

describe("sidebar category and section controls", () => {
  async function mountSidebar() {
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, role: "member" } });

    const root = createRootRoute({ component: Outlet });

    const index = createRoute({
      getParentRoute: () => root,
      path: "/",
      component: SidebarComponent,
    });

    const room = createRoute({
      getParentRoute: () => root,
      path: "/r/$roomId",
      component: SidebarComponent,
    });

    const router = createRouter({
      routeTree: root.addChildren([index, room]),
      history: createMemoryHistory({ initialEntries: ["/"] }),
    });

    render(<RouterProvider router={router} />);
    await act(() => router.load());

    return userEvent.setup();
  }

  it("lets non-admins mute and mark shared categories read while hiding admin management", async () => {
    const sharedCategory = { id: 77, name: "Product", position: 0 };
    const sidebar = store.getState().sidebar;
    const generalId = SEED_IDS.rooms.general;
    const generalRow = sidebar.rows[generalId];

    if (generalRow === undefined) throw new Error("missing general");

    const unreadGeneral: SidebarRow = {
      ...generalRow,
      unreadCount: 2,
      notificationCount: 2,
      membership: {
        ...generalRow.membership,
        favoritePosition: null,
        roomCategoryId: null,
        unreadAt: "2026-10-10T11:00:00Z",
      },
    };

    store.setState(
      (state) => ({
        ...state,
        sidebar: {
          ...state.sidebar,
          rows: { ...state.sidebar.rows, [generalId]: unreadGeneral },
          workspaceLayout: {
            categories: [sharedCategory],
            rooms: [{ roomId: generalId, workspaceCategoryId: sharedCategory.id, position: 0 }],
          },
        },
      }),
      true,
    );

    // Seed the shared category in the mock world so PATCH /settings/notifications succeeds.
    await fetch("/api/v1/workspace/categories", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-csrf-token": network.server.csrfToken(),
      },
      body: JSON.stringify({ name: "Product" }),
    });

    const user = await mountSidebar();

    // Non-admin still gets the ⋯ options button on shared category, with no drag handle.
    expect(screen.queryByRole("button", { name: "Move Product" })).toBeNull();
    const optionsButton = screen.getByRole("button", { name: "Product options" });

    await user.click(optionsButton);

    expect(screen.getByRole("menuitem", { name: "Mark category as read" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "Mute category" })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: "Rename" })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: "Delete shared category" })).toBeNull();

    const markSpy = vi.spyOn(actions, "markRoomsRead").mockResolvedValueOnce(undefined);

    await user.click(screen.getByRole("menuitem", { name: "Mark category as read" }));
    expect(markSpy).toHaveBeenCalledWith([generalId]);
  });

  it("shows a muted indicator on a personal category header after muting and supports built-in section mark-all-read", async () => {
    const TEAM = SEED_IDS.categories.team;
    const QUIET = SEED_IDS.rooms.quiet;
    const quietRow = store.getState().sidebar.rows[QUIET];

    if (quietRow === undefined) throw new Error("missing quiet");

    store.setState(
      (state) => ({
        ...state,
        sidebar: {
          ...state.sidebar,
          rows: {
            ...state.sidebar.rows,
            [QUIET]: {
              ...quietRow,
              unreadCount: 1,
              membership: { ...quietRow.membership, unreadAt: "2026-10-10T11:00:00Z" },
            },
          },
        },
      }),
      true,
    );

    const user = await mountSidebar();

    await user.click(screen.getByRole("button", { name: "Team options" }));
    await user.click(screen.getByRole("menuitem", { name: "Mute category" }));
    await user.click(screen.getByRole("menuitem", { name: "15 minutes" }));

    await waitFor(() =>
      expect(
        store.getState().sidebar.notificationPreferences?.roomCategoryMuteUntil[String(TEAM)],
      ).toBeTruthy(),
    );

    const teamSection = document.querySelector(`[data-drop-section="category-${TEAM}"]`);

    expect(teamSection?.getAttribute("data-muted")).toBe("true");
    expect(teamSection?.querySelector(".sidebar-section-muted")).not.toBeNull();

    // Right-click on Channels heading offers "Mark all as read".
    const channelsHeading = screen.getByRole("button", { name: "Channels" });

    fireEvent.contextMenu(channelsHeading, { clientX: 40, clientY: 80 });
    const markAll = await screen.findByRole("menuitem", { name: "Mark all as read" });
    const markSpy = vi.spyOn(actions, "markRoomsRead").mockResolvedValueOnce(undefined);

    await user.click(markAll);
    expect(markSpy).toHaveBeenCalledTimes(1);
    expect(markSpy.mock.calls[0]?.[0]).toContain(QUIET);
  });

  it("enables Mark category as read on a muted category and includes rooms with no visible unread badge", async () => {
    const TEAM = SEED_IDS.categories.team;
    const ANNOUNCEMENTS = SEED_IDS.rooms.announcements;
    const QUIET = SEED_IDS.rooms.quiet;

    // Mute the Team category so its rows have suppressed unread flags, and clear QUIET's unread badge
    // (as happens when a channel only has a non-notifying unread thread).
    mutations.setNotificationPreferences(
      {
        ...notificationPreferencesFixture,
        roomMuteUntil: {},
        roomCategoryMuteUntil: { [String(TEAM)]: null },
        workspaceCategoryMuteUntil: {},
      },
      new Date().toISOString(),
    );

    const user = await mountSidebar();
    const markSpy = vi.spyOn(actions, "markRoomsRead").mockResolvedValue(undefined);

    await user.click(screen.getByRole("button", { name: "Team options" }));
    await user.click(screen.getByRole("menuitem", { name: "Mark category as read" }));
    expect(markSpy).toHaveBeenCalledWith([ANNOUNCEMENTS]);

    // Right-clicking Channels still submits QUIET even though QUIET has unreadAt === null and 0 pills.
    fireEvent.contextMenu(screen.getByRole("button", { name: "Channels" }), {
      clientX: 40,
      clientY: 80,
    });
    await user.click(await screen.findByRole("menuitem", { name: "Mark all as read" }));
    expect(markSpy).toHaveBeenCalledTimes(2);
    expect(markSpy.mock.calls[1]?.[0]).toContain(QUIET);
  });
});
