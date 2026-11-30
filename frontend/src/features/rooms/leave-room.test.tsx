import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
  useParams,
} from "@tanstack/react-router";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { type ReactNode, useState } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { SEED_IDS } from "../../../mock/server.ts";
import type { Me } from "../../gen/Me.ts";
import type { RoomForm } from "../../gen/RoomForm.ts";
import type { RoomKind } from "../../gen/RoomKind.ts";
import type { Sidebar as SidebarData } from "../../gen/Sidebar.ts";
import type { WorkspaceWelcome } from "../../gen/WorkspaceWelcome.ts";
import { beginRoomRequest } from "../../store/join-state.ts";
import type { RoomDetail, SidebarRow as Row } from "../../store/model.ts";
import { mutations, sidebarRowClock, store } from "../../store/store.ts";
import { directs } from "../../sync/directs.ts";
import { actions } from "../../sync/runtime.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { Button } from "../../ui/button.tsx";
import { Menu } from "../../ui/menu.tsx";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { DirectHeaderActions } from "../directs/direct-header-actions.tsx";
import { DetailsPane } from "../panes/details-pane.tsx";
import { HomeView } from "../shell/home-view.tsx";
import { RoomMenuItems } from "../sidebar/room-menu.tsx";
import { Sidebar } from "../sidebar/sidebar.tsx";
import { sidebarOrder } from "../switcher/room-navigation.ts";
import SwitcherDialog from "../switcher/switcher-dialog.tsx";
import { welcomeStore } from "../welcome/welcome-store.ts";
import LeaveRoomDialog from "./leave-room-dialog.tsx";
import RoomSettingsDialog from "./room-settings-dialog.tsx";
import { RoomSettingsHost, settingsOverState } from "./room-settings-host.tsx";

const { rooms } = SEED_IDS;

const {
  quiet: OPEN,
  launchPlanning: PRIVATE,
  lounge: VOICE,
  townHall: STAGE,
  dmMaya: ONE_TO_ONE,
  groupDm: GROUP,
  general: GENERAL,
} = rooms;

const NO_WELCOME: WorkspaceWelcome = {
  name: "Smart Data",
  description: "",
  messageHtml: null,
  rooms: [],
  guide: [],
  canAdminister: false,
};

let network: MockNetwork;

beforeAll(() => {
  network = installMockNetwork();

  const meta = document.createElement("meta");

  meta.name = "csrf-token";
  meta.content = network.server.csrfToken();
  document.head.append(meta);

  // Home and the switcher read the layout; the switcher keeps its active option in view. (The
  // network's own stubs are globals too, so these aren't unstubbed between tests.)
  vi.stubGlobal("matchMedia", (media: string) =>
    Object.assign(new EventTarget(), {
      media,
      matches: false,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
    }),
  );
  Element.prototype.scrollIntoView = () => {};
});

afterAll(() => {
  network.restore();
  Reflect.deleteProperty(Element.prototype, "scrollIntoView");
});

/** The viewer and their sidebar, as the server has them now. */
async function loadViewer(): Promise<Me> {
  const me: Me = await (await fetch("/api/v1/me")).json();
  const sidebar: SidebarData = await (await fetch("/api/v1/sidebar")).json();

  mutations.reset();
  mutations.setMe(me);
  mutations.loadSidebar(sidebar, sidebarRowClock());

  return me;
}

beforeEach(async () => {
  network.server.reset();
  await loadViewer();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();

  for (const record of toastSnapshot()) {
    removeToast(record.id);
  }
});

function viewer(): Me {
  const me = store.getState().me;

  if (me === null) {
    throw new Error("No viewer");
  }

  return me;
}

function rowOf(roomId: number): Row {
  const row = store.getState().sidebar.rows[roomId];

  if (row === undefined) {
    throw new Error(`No sidebar row for room ${roomId}`);
  }

  return row;
}

/** The room's header data, as opening it lands it. */
async function openRoom(roomId: number): Promise<RoomDetail> {
  const detail: RoomDetail = await (await fetch(`/api/v1/rooms/${roomId}`)).json();

  mutations.setRoomDetail(detail, beginRoomRequest());

  return detail;
}

function toastTitled(title: string) {
  return toastSnapshot().find((record) => record.title === title);
}

/** The alert dialog, open or playing its exit. */
function alertText(): string {
  return document.querySelector('[role="alertdialog"]')?.textContent ?? "";
}

interface MountOptions {
  /** What `/` shows (Home by default in these tests is opt-in). */
  readonly home?: () => ReactNode;
}

/** Renders `ui` on `/r/:roomId` (its id passed in) under a router that also knows `/`. */
async function mount(
  path: string,
  ui: (roomId: number) => ReactNode,
  { home = () => <p>Home</p> }: MountOptions = {},
) {
  function RoomPage() {
    const { roomId } = useParams({ strict: false });

    return <>{ui(Number(roomId))}</>;
  }

  const root = createRootRoute({ component: Outlet });
  const homeRoute = createRoute({ getParentRoute: () => root, path: "/", component: home });
  const room = createRoute({ getParentRoute: () => root, path: "/r/$roomId", component: RoomPage });

  const settings = createRoute({
    getParentRoute: () => room,
    path: "settings",
    component: () => null,
  });

  const router = createRouter({
    routeTree: root.addChildren([homeRoute, room.addChildren([settings])]),
    history: createMemoryHistory({ initialEntries: [path] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  return { router, user: userEvent.setup() };
}

const CHANNELS = [
  {
    roomId: OPEN,
    displayName: "quiet",
    kind: "open",
    item: "Leave channel",
    settings: "Channel settings",
    title: "Leave #quiet?",
    copy: "You'll stop receiving messages here. Because this is a public channel, you can rejoin anytime from Browse channels.",
    toast: "Left #quiet",
  },
  {
    roomId: PRIVATE,
    displayName: "launch-planning",
    kind: "closed",
    item: "Leave channel",
    settings: "Channel settings",
    title: "Leave #launch-planning?",
    copy: "You'll lose access to this private channel until someone adds you back.",
    toast: "Left #launch-planning",
  },
  {
    roomId: VOICE,
    displayName: "Lounge",
    kind: "voice",
    item: "Leave voice channel",
    settings: "Settings",
    title: "Leave Lounge?",
    copy: "You'll lose access to this voice channel until someone adds you back.",
    toast: "Left Lounge",
  },
  {
    roomId: STAGE,
    displayName: "Town Hall",
    kind: "stage",
    item: "Leave stage",
    settings: "Settings",
    title: "Leave Town Hall?",
    copy: "You'll lose access to this stage until someone adds you back.",
    toast: "Left Town Hall",
  },
] as const;

/** What the leave confirmation adds when it can't tell how many members a room has. */
const UNKNOWN = "If you're the last member, nobody will be able to add anyone back.";

/** What it says to the last member of a room only its members can add people to. */
const LAST = "You're the last member of this";

/** What it says of a stage when it can't tell whether the viewer is its only host. */
const MAYBE_HOST = "If you're its only host, leaving ends any live stage";

const BOARD_COPY = {
  kind: "board",
  displayName: "Roadmap",
  item: "Leave board",
  title: "Leave Roadmap?",
  copy: "You'll lose access to this board until someone adds you back.",
  toast: "Left Roadmap",
} as const;

describe("a channel's row menu", () => {
  it.each(CHANNELS)("offers $item after $settings, in the danger tone", async (channel) => {
    const onLeaveRoom = vi.fn();
    const row = rowOf(channel.roomId);

    const { user } = await mount("/", () => null, {
      home: () => (
        <Menu label="Options" trigger={(props) => <Button {...props}>Open</Button>}>
          <RoomMenuItems
            row={row}
            categories={[]}
            onNewCategory={() => {}}
            onLeaveRoom={onLeaveRoom}
          />
        </Menu>
      ),
    });

    await user.click(screen.getByRole("button", { name: "Open" }));

    const names = screen.getAllByRole("menuitem").map((item) => item.textContent);

    expect(names.slice(-2)).toEqual([channel.settings, channel.item]);
    expect(names).not.toContain("Leave group");

    const leave = screen.getByRole("menuitem", { name: channel.item });

    expect(leave.dataset.tone).toBe("danger");
    await user.click(leave);
    expect(onLeaveRoom).toHaveBeenCalledWith(row);
  });

  it("calls a board's Leave board", async () => {
    const board = { ...rowOf(OPEN), room: { ...rowOf(OPEN).room, kind: "board" as const } };

    const { user } = await mount("/", () => null, {
      home: () => (
        <Menu label="Options" trigger={(props) => <Button {...props}>Open</Button>}>
          <RoomMenuItems
            row={board}
            categories={[]}
            onNewCategory={() => {}}
            onLeaveRoom={vi.fn()}
          />
        </Menu>
      ),
    });

    await user.click(screen.getByRole("button", { name: "Open" }));
    expect(screen.getByRole("menuitem", { name: "Leave board" })).toBeDefined();
  });
});

describe("the sidebar", () => {
  it("marks a row's options button expanded while its menu is open", async () => {
    const { user } = await mount(`/r/${OPEN}`, () => <Sidebar />);
    const options = screen.getByRole("button", { name: "quiet options" });

    expect(options.getAttribute("aria-expanded")).toBe("false");
    await user.click(options);
    await screen.findByRole("menuitem", { name: "Leave channel" });
    expect(options.getAttribute("aria-expanded")).toBe("true");

    await user.keyboard("{Escape}");
    await waitFor(() => expect(options.getAttribute("aria-expanded")).toBe("false"));
  });

  it("leaves a channel from its row's menu, takes the viewer home, and drops the dialog", async () => {
    const { router, user } = await mount(`/r/${OPEN}`, () => <Sidebar />);

    await user.click(screen.getByRole("button", { name: "quiet options" }));
    await user.click(await screen.findByRole("menuitem", { name: "Leave channel" }));

    const dialog = await screen.findByRole("alertdialog", { name: "Leave #quiet?" });

    await user.click(within(dialog).getByRole("button", { name: "Leave channel" }));

    await waitFor(() => expect(toastTitled("Left #quiet")).toBeDefined());
    expect(store.getState().sidebar.rows[OPEN]).toBeUndefined();
    await waitFor(() => expect(router.state.location.pathname).toBe("/"));
    // Once it has faded out, the sidebar stops rendering it.
    await waitFor(() => expect(document.querySelector('[role="alertdialog"]')).toBeNull());
    // The room is still there for everyone else: a public channel can be joined again.
    const browse = await (await fetch("/api/v1/rooms/browse?joinable=1")).json();

    expect(browse.channels).toContainEqual(
      expect.objectContaining({ roomId: OPEN, joined: false }),
    );
  });
});

describe("LeaveRoomDialog", () => {
  it.each([...CHANNELS, { ...BOARD_COPY, roomId: OPEN }])(
    "says what leaving a $kind room does, and leaves it",
    async (room) => {
      const leave = vi.spyOn(actions.rooms, "leave").mockResolvedValue({
        roomId: room.roomId,
        deleted: false,
      });

      const onOpenChange = vi.fn();

      const { user } = await mount("/", () => null, {
        home: () => (
          <LeaveRoomDialog
            roomId={room.roomId}
            kind={room.kind}
            displayName={room.displayName}
            open
            onOpenChange={onOpenChange}
          />
        ),
      });

      const dialog = screen.getByRole("alertdialog", { name: room.title });

      expect(dialog.textContent).toContain(room.copy);
      await user.click(within(dialog).getByRole("button", { name: room.item }));

      await waitFor(() => expect(toastTitled(room.toast)).toBeDefined());
      expect(leave).toHaveBeenCalledWith(room.roomId);
      expect(onOpenChange).toHaveBeenCalledWith(false);
    },
  );

  /** The confirmation's copy for `roomId`, as the sidebar opens it (no props beyond the row's). */
  async function sidebarCopy(roomId: number, kind: RoomKind, displayName: string) {
    await mount("/", () => null, {
      home: () => (
        <LeaveRoomDialog
          roomId={roomId}
          kind={kind}
          displayName={displayName}
          open
          onOpenChange={() => undefined}
        />
      ),
    });

    return alertText();
  }

  it("hedges when it doesn't know a private room's size (a row lists no members)", async () => {
    const copy = await sidebarCopy(PRIVATE, "closed", "launch-planning");

    expect(copy).toContain(
      "You'll lose access to this private channel until someone adds you back.",
    );
    expect(copy).toContain(UNKNOWN);
    expect(copy).not.toContain(LAST);
  });

  it("doesn't hedge once the room's header has its member count", async () => {
    expect((await openRoom(PRIVATE)).memberCount).toBeGreaterThan(1);

    const copy = await sidebarCopy(PRIVATE, "closed", "launch-planning");

    expect(copy).toContain(
      "You'll lose access to this private channel until someone adds you back.",
    );
    expect(copy).not.toContain(UNKNOWN);
    expect(copy).not.toContain(LAST);
  });

  it("warns the last member that nobody can add anyone back", async () => {
    mutations.setRoomDetail({ ...(await openRoom(PRIVATE)), memberCount: 1 }, beginRoomRequest());

    const copy = await sidebarCopy(PRIVATE, "closed", "launch-planning");

    expect(copy).toContain(
      "You're the last member of this private channel. If you leave, it stays empty and nobody can open its settings to add anyone back.",
    );
    expect(copy).not.toContain("until someone adds you back");
  });

  it("says a stage may lose its host when it can't tell who hosts", async () => {
    const copy = await sidebarCopy(STAGE, "stage", "Town Hall");

    expect(copy).toContain("You'll lose access to this stage until someone adds you back.");
    expect(copy).toContain(
      "If you're its only host, leaving ends any live stage and makes another member the host.",
    );
  });

  it("uses the stage roster's size when the room detail isn't loaded", async () => {
    const me = viewer().user.id;

    mutations.setStage({
      roomId: STAGE,
      audienceCount: 0,
      audienceBudget: 100,
      audienceAvailability: "open",
      members: [
        { membershipId: 1, userId: me, role: "host", handRaisedAt: null, serverMuted: false },
      ],
      live: null,
    });

    const copy = await sidebarCopy(STAGE, "stage", "Town Hall");

    expect(copy).toContain(
      "You're the last member of this stage. If you leave, it stays empty and nobody can open its settings to add anyone back.",
    );
  });

  it("can't be dismissed while leaving", async () => {
    let finish: () => void = () => undefined;

    vi.spyOn(actions.rooms, "leave").mockReturnValue(
      new Promise((resolve) => {
        finish = () => resolve({ roomId: OPEN, deleted: false });
      }),
    );

    const onOpenChange = vi.fn();

    const { user } = await mount("/", () => null, {
      home: () => (
        <LeaveRoomDialog
          roomId={OPEN}
          kind="open"
          displayName="quiet"
          open
          onOpenChange={onOpenChange}
        />
      ),
    });

    await user.click(screen.getByRole("button", { name: "Leave channel" }));

    expect(screen.getByRole("button", { name: "Cancel" })).toHaveProperty("disabled", true);
    await user.keyboard("{Escape}");
    expect(onOpenChange).not.toHaveBeenCalled();

    await act(async () => finish());
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it("keeps the last person's warning while the deleted group's dialog fades", async () => {
    mutations.setRoomDetail({ ...(await openRoom(GROUP)), memberCount: 1 }, beginRoomRequest());

    let finish: () => void = () => undefined;

    vi.spyOn(actions.rooms, "leave").mockImplementation(() => {
      // As the real action does, the room leaves the store before the reply resolves.
      mutations.setRoomUnavailable(GROUP, beginRoomRequest(), sidebarRowClock());

      return new Promise((resolve) => {
        finish = () => resolve({ roomId: GROUP, deleted: true });
      });
    });

    function Host() {
      const [open, setOpen] = useState(true);

      return (
        <LeaveRoomDialog
          roomId={GROUP}
          kind="direct"
          displayName="Launch crew"
          open={open}
          onOpenChange={setOpen}
        />
      );
    }

    const { user } = await mount("/", () => null, { home: () => <Host /> });
    const last = "You're the last person in this group.";

    expect(alertText()).toContain(last);
    await user.click(screen.getByRole("button", { name: "Leave group" }));
    // The store no longer knows the group's size, but the copy doesn't change mid-leave...
    expect(store.getState().rooms[GROUP]?.detail).toBeNull();
    expect(alertText()).toContain(last);

    // ...nor as it closes.
    await act(async () => finish());
    expect(toastTitled("Left and deleted Launch crew")).toBeDefined();
    expect(alertText()).toContain(last);
  });

  it("closes instead of leaving when the group stops being one", async () => {
    const detail = await openRoom(GROUP);
    const leave = vi.spyOn(actions.rooms, "leave");
    const onOpenChange = vi.fn();

    const { user } = await mount("/", () => null, {
      home: () => (
        <LeaveRoomDialog
          roomId={GROUP}
          kind="direct"
          displayName={detail.displayName}
          open
          onOpenChange={onOpenChange}
        />
      ),
    });

    // Someone left an unnamed three-person group: it's a pair now.
    act(() => {
      mutations.setRoomDetail(
        { ...detail, groupCapable: false, directMemberIds: detail.directMemberIds.slice(0, 1) },
        beginRoomRequest(),
      );
      mutations.applyEvents(
        [
          {
            seq: 1,
            topic: "user:1",
            type: "sidebar.row.upserted",
            data: {
              ...rowOf(GROUP),
              groupCapable: false,
              directMemberIds: rowOf(GROUP).directMemberIds.slice(0, 1),
            },
          },
        ],
        Date.now(),
      );
    });

    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    // The host hasn't closed it yet; confirming still doesn't leave the pair.
    await user.click(screen.getByRole("button", { name: "Leave group" }));
    expect(leave).not.toHaveBeenCalled();
  });
});

describe("room settings", () => {
  function form(kind: Exclude<RoomKind, "direct">, patch: Partial<RoomForm> = {}): RoomForm {
    return {
      type: kind,
      roomId: OPEN,
      name: "quiet",
      iconName: null,
      displayName: "quiet",
      userIds: [1, 5],
      memberIds: [1, 5],
      candidateIds: [1, 5],
      displayMemberIds: [],
      users: [],
      allowedTypes: ["open", "closed"],
      conversionTypes: [],
      canSubmit: true,
      canDelete: true,
      canLeave: true,
      groupCapable: false,
      defaultInvolvement: "mentions",
      stageRoles: [],
      topic: null,
      voiceBitrate: null,
      voiceUserLimit: null,
      ...patch,
    };
  }

  const settings = () => <RoomSettingsDialog roomId={OPEN} open onOpenChange={() => undefined} />;

  /** Opens settings on `form`, then its leave confirmation; the Leave section and the dialog's text. */
  async function confirmLeaving(loaded: RoomForm) {
    vi.spyOn(actions.rooms, "editForm").mockResolvedValue(loaded);

    const { user } = await mount(`/r/${OPEN}/settings`, settings);
    const section = await screen.findByRole("region", { name: "Leave" });

    await user.click(within(section).getByRole("button", { name: "Leave…" }));
    await screen.findByRole("alertdialog");

    return { hint: section.textContent ?? "", copy: alertText() };
  }

  it("tells the last member of a private room nobody can add anyone back", async () => {
    const { hint, copy } = await confirmLeaving(
      form("closed", { canSubmit: false, userIds: [viewer().user.id] }),
    );

    expect(hint).toContain("You're the last member. If you leave, nobody can add anyone back.");
    expect(hint).not.toContain("until someone adds you back");
    expect(copy).toContain("You're the last member of this private channel.");
    expect(copy).not.toContain("until someone adds you back");
  });

  it("knows a private room's size from its members, without hedging", async () => {
    const { hint, copy } = await confirmLeaving(form("closed", { canSubmit: false }));

    expect(hint).toContain("You won't see it until someone adds you back.");
    expect(copy).toContain(
      "You'll lose access to this private channel until someone adds you back.",
    );
    expect(copy).not.toContain(UNKNOWN);
  });

  it("warns a stage's only host that leaving ends the stage and hands it on", async () => {
    const me = viewer().user.id;

    const { copy } = await confirmLeaving(
      form("stage", {
        canSubmit: false,
        userIds: [me, 5],
        stageRoles: [
          { userId: me, role: "host" },
          { userId: 5, role: "listener" },
        ],
      }),
    );

    expect(copy).toContain(
      "You're its only host, so leaving ends any live stage and makes another member the host.",
    );
    expect(copy).not.toContain(MAYBE_HOST);
  });

  it("says nothing of hosting when another host stays", async () => {
    const me = viewer().user.id;

    const { copy } = await confirmLeaving(
      form("stage", {
        canSubmit: false,
        userIds: [me, 5],
        stageRoles: [
          { userId: me, role: "host" },
          { userId: 5, role: "host" },
        ],
      }),
    );

    expect(copy).toContain("You'll lose access to this stage until someone adds you back.");
    expect(copy).not.toContain("only host");
  });

  it("doesn't put back someone removed while settings were open, on a topic-only save", async () => {
    const { user } = await mount(`/r/${PRIVATE}/settings`, (roomId) => (
      <RoomSettingsDialog roomId={roomId} open onOpenChange={() => undefined} />
    ));

    const topic = await screen.findByRole("textbox", { name: "Topic" });
    const before = await actions.rooms.editForm(PRIVATE);
    const departed = before.userIds.find((id) => id !== viewer().user.id);

    expect(departed).toBeDefined();

    // Someone else takes them out (or they leave) while this form still lists them.
    await actions.rooms.update(PRIVATE, {
      type: "closed",
      userIds: before.userIds.filter((id) => id !== departed),
    });

    await user.type(topic, "Launch week");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(toastTitled("Changes saved")).toBeDefined());

    const after = await actions.rooms.editForm(PRIVATE);

    expect(after.topic).toBe("Launch week");
    expect(after.memberIds).not.toContain(departed);
  });

  it.each([
    ["an administrator", { canSubmit: true, canDelete: true }],
    ["a member who can't change it", { canSubmit: false, canDelete: false }],
  ])("lets %s leave a public channel, above Delete", async (_who, rights) => {
    vi.spyOn(actions.rooms, "editForm").mockResolvedValue(form("open", rights));

    const leave = vi.spyOn(actions.rooms, "leave");
    const { router, user } = await mount(`/r/${OPEN}/settings`, settings);
    const section = await screen.findByRole("region", { name: "Leave" });

    expect(section.textContent).toContain("Leave this channel");
    expect(section.textContent).toContain("You can rejoin anytime from Browse channels.");

    const regions = screen
      .getAllByRole("region")
      .map((region) => region.getAttribute("aria-label"));

    expect(regions.filter((name) => name === "Leave" || name === "Delete")).toEqual(
      rights.canDelete ? ["Leave", "Delete"] : ["Leave"],
    );

    await user.click(within(section).getByRole("button", { name: "Leave…" }));

    const confirm = await screen.findByRole("alertdialog", { name: "Leave #quiet?" });

    await user.click(within(confirm).getByRole("button", { name: "Leave channel" }));

    await waitFor(() => expect(toastTitled("Left #quiet")).toBeDefined());
    expect(leave).toHaveBeenCalledWith(OPEN);
    // Home, which closes settings; the room is gone from the sidebar.
    await waitFor(() => expect(router.state.location.pathname).toBe("/"));
    expect(store.getState().sidebar.rows[OPEN]).toBeUndefined();
  });

  it.each([
    ["closed", "Leave this channel", "Leave #quiet?"],
    ["voice", "Leave this voice channel", "Leave quiet?"],
    ["board", "Leave this board", "Leave quiet?"],
  ] as const)("says what leaving a %s room loses", async (kind, title, confirmTitle) => {
    vi.spyOn(actions.rooms, "editForm").mockResolvedValue(form(kind, { canSubmit: false }));

    const { user } = await mount(`/r/${OPEN}/settings`, settings);
    const section = await screen.findByRole("region", { name: "Leave" });

    expect(section.textContent).toContain(title);
    expect(section.textContent).toContain("You won't see it until someone adds you back.");

    await user.click(within(section).getByRole("button", { name: "Leave…" }));
    expect(await screen.findByRole("alertdialog", { name: confirmTitle })).toBeDefined();
  });

  it("offers no Leave when the room can't be left", async () => {
    vi.spyOn(actions.rooms, "editForm").mockResolvedValue(form("open", { canLeave: false }));

    await mount(`/r/${OPEN}/settings`, settings);
    await screen.findByRole("region", { name: "Delete" });
    expect(screen.queryByRole("region", { name: "Leave" })).toBeNull();
  });

  it("updates the settings hint and leave dialog when live membership drops to one", async () => {
    const me = viewer().user.id;

    vi.spyOn(actions.rooms, "editForm").mockResolvedValue(
      form("closed", { canSubmit: false, userIds: [me, 5] }),
    );

    const { user } = await mount(`/r/${OPEN}/settings`, settings);
    const section = await screen.findByRole("region", { name: "Leave" });

    expect(section.textContent).toContain("You won't see it until someone adds you back.");

    const detail = await openRoom(OPEN);

    act(() => {
      mutations.setRoomDetail({ ...detail, memberCount: 1 }, beginRoomRequest());
    });

    expect(section.textContent).toContain(
      "You're the last member. If you leave, nobody can add anyone back.",
    );

    await user.click(within(section).getByRole("button", { name: "Leave…" }));
    await screen.findByRole("alertdialog");
    expect(alertText()).toContain("You're the last member of this private channel.");
  });

  it("warns in settings when a co-host leaves a stage after settings opened", async () => {
    const me = viewer().user.id;

    vi.spyOn(actions.rooms, "editForm").mockResolvedValue(
      form("stage", {
        canSubmit: false,
        userIds: [me, 5, 6],
        stageRoles: [
          { userId: me, role: "host" },
          { userId: 5, role: "host" },
          { userId: 6, role: "listener" },
        ],
      }),
    );

    const { user } = await mount(`/r/${OPEN}/settings`, settings);
    const section = await screen.findByRole("region", { name: "Leave" });

    act(() => {
      mutations.setStage({
        roomId: OPEN,
        audienceCount: 1,
        audienceBudget: 100,
        audienceAvailability: "open",
        members: [
          { membershipId: 1, userId: me, role: "host", handRaisedAt: null, serverMuted: false },
          { membershipId: 2, userId: 6, role: "listener", handRaisedAt: null, serverMuted: false },
        ],
        live: null,
      });
    });

    await user.click(within(section).getByRole("button", { name: "Leave…" }));
    await screen.findByRole("alertdialog");
    expect(alertText()).toContain(
      "You're its only host, so leaving ends any live stage and makes another member the host.",
    );
  });
});

describe("room settings over the room", () => {
  const LEAVE_TITLE = "Leave #launch-planning?";

  /** Settings for the private channel: over the room, as its header opens them, or on their own. */
  async function openSettings(over: boolean) {
    const mounted = await mount(over ? `/r/${PRIVATE}` : `/r/${PRIVATE}/settings`, (roomId) => (
      <RoomSettingsHost roomId={roomId} />
    ));

    if (over) {
      await act(() =>
        mounted.router.navigate({
          to: "/r/$roomId/settings",
          params: { roomId: PRIVATE },
          state: settingsOverState(PRIVATE),
        }),
      );
    }

    const section = await screen.findByRole("region", { name: "Leave" });

    await mounted.user.click(within(section).getByRole("button", { name: "Leave…" }));
    await screen.findByRole("alertdialog", { name: LEAVE_TITLE });

    return mounted;
  }

  /** Lets anything the leave set off (a step back, a redirect) land. */
  async function settle(router: Awaited<ReturnType<typeof mount>>["router"]) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
      await router.load();
    });
  }

  it.each([
    ["opened from the room", true],
    ["opened directly", false],
  ])("lands home after leaving from settings %s, not back in the room", async (_how, over) => {
    const { router, user } = await openSettings(over);
    const confirm = screen.getByRole("alertdialog", { name: LEAVE_TITLE });

    await user.click(within(confirm).getByRole("button", { name: "Leave channel" }));

    await waitFor(() => expect(toastTitled("Left #launch-planning")).toBeDefined());
    await waitFor(() => expect(router.state.location.pathname).toBe("/"));
    await settle(router);
    expect(router.state.location.pathname).toBe("/");
  });

  it("drops the leave confirmation when Back closes settings", async () => {
    const { router } = await openSettings(true);

    await act(() => router.history.back());
    await settle(router);

    expect(router.state.location.pathname).toBe(`/r/${PRIVATE}`);
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());

    // Settings opened again start without it.
    await act(() =>
      router.navigate({
        to: "/r/$roomId/settings",
        params: { roomId: PRIVATE },
        state: settingsOverState(PRIVATE),
      }),
    );
    await screen.findByRole("region", { name: "Leave" });
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });
});

describe("the details pane", () => {
  it.each(CHANNELS)("lists $item below $settings", async (channel) => {
    await openRoom(channel.roomId);

    const { user } = await mount(`/r/${channel.roomId}`, (roomId) => (
      <DetailsPane roomId={roomId} />
    ));

    const manage = screen.getByRole("list", { name: "Manage this conversation" });

    const labels = within(manage)
      .getAllByRole("listitem")
      .map((item) => item.textContent);

    expect(labels).toEqual([channel.settings, channel.item]);

    const leave = within(manage).getByRole("button", { name: channel.item });

    expect(leave.dataset.tone).toBe("danger");
    await user.click(leave);
    expect(await screen.findByRole("alertdialog", { name: channel.title })).toBeDefined();
  });

  it("drops an open confirmation on moving to another room", async () => {
    await openRoom(OPEN);
    await openRoom(PRIVATE);

    const { router, user } = await mount(`/r/${OPEN}`, (roomId) => <DetailsPane roomId={roomId} />);

    await user.click(screen.getByRole("button", { name: "Leave channel" }));
    await screen.findByRole("alertdialog", { name: "Leave #quiet?" });

    await act(() => router.navigate({ to: "/r/$roomId", params: { roomId: PRIVATE } }));

    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.getByRole("button", { name: "Leave channel" })).toBeDefined();
  });

  it("drops a DM's open confirmation on moving to another DM", async () => {
    await openRoom(GROUP);
    await openRoom(ONE_TO_ONE);

    const { router, user } = await mount(`/r/${GROUP}`, (roomId) => (
      <DirectHeaderActions roomId={roomId} />
    ));

    await user.click(screen.getByRole("button", { name: "Conversation options" }));
    await user.click(screen.getByRole("menuitem", { name: "Leave group" }));
    await screen.findByRole("alertdialog");

    await act(() => router.navigate({ to: "/r/$roomId", params: { roomId: ONE_TO_ONE } }));

    expect(screen.queryByRole("alertdialog")).toBeNull();

    // Back on the group, nothing has carried over either.
    await act(() => router.navigate({ to: "/r/$roomId", params: { roomId: GROUP } }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });
});

describe("Home after putting the last room away", () => {
  beforeEach(() => {
    vi.spyOn(actions, "welcome").mockResolvedValue(NO_WELCOME);
    welcomeStore.store.setState({ status: "idle", welcome: null });
  });

  function setLastRoom(roomId: number | null): void {
    mutations.setMe({ ...viewer(), lastRoomId: roomId });
  }

  /** The room Home should land on: the sidebar's first. */
  function firstRoom(): number | undefined {
    return sidebarOrder(store.getState().sidebar)[0]?.room.id;
  }

  const home = { home: () => <HomeView /> };

  it("doesn't go back into a DM closed from its header", async () => {
    await openRoom(ONE_TO_ONE);
    setLastRoom(ONE_TO_ONE);

    const { router, user } = await mount(
      `/r/${ONE_TO_ONE}`,
      (roomId) => <DirectHeaderActions roomId={roomId} />,
      home,
    );

    await user.click(screen.getByRole("button", { name: "Conversation options" }));
    await user.click(screen.getByRole("menuitem", { name: "Close conversation" }));

    await waitFor(() => expect(store.getState().sidebar.rows[ONE_TO_ONE]).toBeUndefined());
    expect(store.getState().me?.lastRoomId).toBeNull();
    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${firstRoom()}`));
    expect(firstRoom()).not.toBe(ONE_TO_ONE);
  });

  it("doesn't go back into a group DM it left", async () => {
    await openRoom(GROUP);
    setLastRoom(GROUP);

    const { router, user } = await mount(
      `/r/${GROUP}`,
      (roomId) => <DirectHeaderActions roomId={roomId} />,
      home,
    );

    await user.click(screen.getByRole("button", { name: "Conversation options" }));
    await user.click(screen.getByRole("menuitem", { name: "Leave group" }));
    await user.click(await screen.findByRole("button", { name: "Leave group" }));

    await waitFor(() => expect(store.getState().sidebar.rows[GROUP]).toBeUndefined());
    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${firstRoom()}`));
    expect(firstRoom()).not.toBe(GROUP);
  });

  it("doesn't go back into a channel it left", async () => {
    await openRoom(OPEN);
    setLastRoom(OPEN);

    const { router, user } = await mount(
      `/r/${OPEN}`,
      (roomId) => <DetailsPane roomId={roomId} />,
      home,
    );

    await user.click(screen.getByRole("button", { name: "Leave channel" }));
    await user.click(
      within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Leave channel" }),
    );

    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${firstRoom()}`));
    expect(firstRoom()).not.toBe(OPEN);
  });

  it("goes to the sidebar's first room when the last one is gone from it", async () => {
    setLastRoom(OPEN);
    await directs.close(ONE_TO_ONE);
    act(() => {
      mutations.applyEvents(
        [{ seq: 1, topic: "user:1", type: "sidebar.row.removed", data: { roomId: OPEN } }],
        Date.now(),
      );
    });

    const { router } = await mount("/", () => null, home);

    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${firstRoom()}`));
  });

  it("goes to the last room while the sidebar hasn't loaded", async () => {
    const me = viewer();

    mutations.reset();
    mutations.setMe({ ...me, lastRoomId: OPEN });

    const { router } = await mount("/", () => null, home);

    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${OPEN}`));
  });

  it("says there's nothing yet only when the sidebar has no rooms", async () => {
    const me = viewer();

    mutations.reset();
    mutations.setMe({ ...me, lastRoomId: null });
    mutations.loadSidebar(
      { ...(await (await fetch("/api/v1/sidebar")).json()), rows: [] },
      sidebarRowClock(),
    );

    await mount("/", () => null, home);

    expect(await screen.findByText("No conversations yet")).toBeDefined();
  });
});

describe("the quick switcher before the sidebar has loaded", () => {
  it("puts a picked DM back in the sidebar, as it can't tell whether it was closed", async () => {
    await directs.close(ONE_TO_ONE);

    const me = viewer();

    mutations.reset();
    mutations.setMe(me);

    const reopen = vi.spyOn(directs, "reopen");
    const name = "Maya";

    const { router, user } = await mount("/", () => null, {
      home: () => <SwitcherDialog open onOpenChange={() => {}} />,
    });

    await user.type(screen.getByRole("combobox"), name);
    await user.click(await screen.findByRole("option", { name: new RegExp(name) }));

    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${ONE_TO_ONE}`));
    expect(reopen).toHaveBeenCalledWith(ONE_TO_ONE);
    expect(store.getState().sidebar.status).not.toBe("ready");
  });

  it("opens a channel without reopening anything", async () => {
    const me = viewer();

    mutations.reset();
    mutations.setMe(me);

    const reopen = vi.spyOn(directs, "reopen");

    const { router, user } = await mount("/", () => null, {
      home: () => <SwitcherDialog open onOpenChange={() => {}} />,
    });

    await user.type(screen.getByRole("combobox"), "general");
    await user.click(await screen.findByRole("option", { name: /general/ }));

    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${GENERAL}`));
    expect(reopen).not.toHaveBeenCalled();
  });
});
