import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { SEED_IDS } from "../../../mock/server.ts";
import { roomDetailFixture } from "../../api/testing.ts";
import type { DirectAgentRequest } from "../../gen/DirectAgentRequest.ts";
import type { Me } from "../../gen/Me.ts";
import type { Sidebar } from "../../gen/Sidebar.ts";
import type { ThreadCreated } from "../../gen/ThreadCreated.ts";
import { beginRoomRequest } from "../../store/join-state.ts";
import type { RoomDetail, SidebarRow as Row } from "../../store/model.ts";
import { mutations, sidebarRowClock, store } from "../../store/store.ts";
import { directs } from "../../sync/directs.ts";
import { actions } from "../../sync/runtime.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { Button } from "../../ui/button.tsx";
import { Menu } from "../../ui/menu.tsx";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { DetailsPane } from "../panes/details-pane.tsx";
import LeaveRoomDialog from "../rooms/leave-room-dialog.tsx";
import { RoomMenuItems } from "../sidebar/room-menu.tsx";
import { SidebarRow } from "../sidebar/sidebar-row.tsx";
import SwitcherDialog from "../switcher/switcher-dialog.tsx";
import { DirectHeaderActions } from "./direct-header-actions.tsx";

const { dmMaya: ONE_TO_ONE, groupDm: GROUP, general: CHANNEL } = SEED_IDS.rooms;

// The commands run the real actions against the in-memory mock backend.
let network: MockNetwork;

let notesId: number;

beforeAll(() => {
  network = installMockNetwork();

  const meta = document.createElement("meta");

  meta.name = "csrf-token";
  meta.content = network.server.csrfToken();
  document.head.append(meta);
});

afterAll(() => network.restore());

beforeEach(async () => {
  network.server.reset();

  const me: Me = await (await fetch("/api/v1/me")).json();

  // Your note-to-self exists once opened: the server marks its row.
  const notes: Row = await (
    await fetch("/api/v1/directs", {
      method: "POST",
      headers: { "content-type": "application/json", "x-csrf-token": network.server.csrfToken() },
      body: JSON.stringify({ userIds: [] }),
    })
  ).json();

  notesId = notes.room.id;

  const sidebar: Sidebar = await (await fetch("/api/v1/sidebar")).json();

  mutations.reset();
  mutations.setMe(me);
  mutations.loadSidebar(sidebar, sidebarRowClock());
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();

  for (const record of toastSnapshot()) {
    removeToast(record.id);
  }
});

function rowOf(roomId: number): Row {
  const row = store.getState().sidebar.rows[roomId];

  if (row === undefined) {
    throw new Error(`No sidebar row for room ${roomId}`);
  }

  return row;
}

function toastTitled(title: string) {
  return toastSnapshot().find((record) => record.title === title);
}

/** Renders `ui` on `path` under a router that also knows the home page. */
async function mount(path: string, ui: () => ReactNode) {
  const root = createRootRoute({ component: Outlet });
  const home = createRoute({ getParentRoute: () => root, path: "/", component: () => ui() });

  const room = createRoute({
    getParentRoute: () => root,
    path: "/r/$roomId",
    component: () => ui(),
  });

  const thread = createRoute({
    getParentRoute: () => root,
    path: "/r/$roomId/t/$threadId",
    component: () => ui(),
  });

  const router = createRouter({
    routeTree: root.addChildren([home, room, thread]),
    history: createMemoryHistory({ initialEntries: [path] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  return { router, user: userEvent.setup() };
}

/** Starts a thread called `name` on a message the viewer posts in `roomId`; returns its id. */
async function startThread(roomId: number, name: string): Promise<number> {
  const parent = network.server.post(roomId, SEED_IDS.viewer, `About ${name}`);

  const reply = await fetch(`/api/v1/rooms/${roomId}/threads`, {
    method: "POST",
    headers: { "content-type": "application/json", "x-csrf-token": network.server.csrfToken() },
    body: JSON.stringify({
      parentMessageId: parent.id,
      name,
      message: {
        clientMessageId: `thread-${name}`,
        markdownSource: "Following up",
        replyToMessageId: null,
        replyNotifyAuthor: null,
      },
    }),
  });

  const created: ThreadCreated = await reply.json();

  return created.detail.thread.id;
}

/** A DM's header detail, as the room page has it (it stays when the row goes). */
function directDetail(roomId: number, memberCount: number): RoomDetail {
  const row = rowOf(roomId);

  return {
    ...roomDetailFixture(roomId),
    room: row.room,
    membership: row.membership,
    displayName: row.displayName,
    sidebarDisplayName: row.sidebarDisplayName,
    directMemberIds: row.directMemberIds,
    groupCapable: roomId === GROUP,
    memberCount,
  };
}

describe("a DM's sidebar row", () => {
  it("offers a close button on 1:1 and group DMs, not on notes or channels", async () => {
    const rows = [ONE_TO_ONE, GROUP, notesId, CHANNEL].map(rowOf);

    await mount("/", () => (
      <ul>
        {rows.map((row) => (
          <SidebarRow key={row.room.id} row={row} selected={false} />
        ))}
      </ul>
    ));

    const closers = screen.getAllByRole("button", { name: /^Close / });

    expect(closers.map((button) => button.getAttribute("aria-label"))).toEqual([
      `Close ${rowOf(ONE_TO_ONE).sidebarDisplayName}`,
      `Close ${rowOf(GROUP).sidebarDisplayName}`,
    ]);
    // Every row keeps its menu button.
    expect(screen.getAllByRole("button", { name: / options$/ })).toHaveLength(4);
  });

  it("closes the DM being read, goes home, and Undo puts it back", async () => {
    const row = rowOf(ONE_TO_ONE);

    const { router, user } = await mount(`/r/${ONE_TO_ONE}`, () => (
      <ul>
        <SidebarRow row={row} selected />
      </ul>
    ));

    await user.click(screen.getByRole("button", { name: `Close ${row.sidebarDisplayName}` }));

    await waitFor(() => expect(store.getState().sidebar.rows[ONE_TO_ONE]).toBeUndefined());
    await waitFor(() => expect(router.state.location.pathname).toBe("/"));
    // Closing isn't leaving: the room is still there to open.
    expect((await fetch(`/api/v1/rooms/${ONE_TO_ONE}`)).status).toBe(200);

    const closed = toastTitled(`Closed ${row.sidebarDisplayName}`);

    expect(closed?.description).toBe("New messages will bring it back.");
    expect(closed?.action?.label).toBe("Undo");

    act(() => closed?.action?.onClick());

    await waitFor(() => expect(store.getState().sidebar.rows[ONE_TO_ONE]).toBeDefined());
  });

  it("stays put when the closed DM isn't the one being read", async () => {
    const row = rowOf(GROUP);

    const { router, user } = await mount(`/r/${CHANNEL}`, () => (
      <ul>
        <SidebarRow row={row} selected={false} />
      </ul>
    ));

    await user.click(screen.getByRole("button", { name: `Close ${row.sidebarDisplayName}` }));

    await waitFor(() => expect(store.getState().sidebar.rows[GROUP]).toBeUndefined());
    expect(router.state.location.pathname).toBe(`/r/${CHANNEL}`);
  });

  it("stays on the DM without a Closed toast when a newer message kept it open", async () => {
    const row = rowOf(ONE_TO_ONE);

    vi.spyOn(directs, "close").mockResolvedValue(false);

    const { router, user } = await mount(`/r/${ONE_TO_ONE}`, () => (
      <ul>
        <SidebarRow row={row} selected />
      </ul>
    ));

    await user.click(screen.getByRole("button", { name: `Close ${row.sidebarDisplayName}` }));

    await waitFor(() => expect(directs.close).toHaveBeenCalledWith(ONE_TO_ONE));
    expect(router.state.location.pathname).toBe(`/r/${ONE_TO_ONE}`);
    expect(toastTitled(`Closed ${row.sidebarDisplayName}`)).toBeUndefined();
  });
});

describe("a room's menu", () => {
  async function openMenu(roomId: number, onLeaveRoom = vi.fn()) {
    const row = rowOf(roomId);

    const mounted = await mount("/", () => (
      <Menu label="Options" trigger={(props) => <Button {...props}>Open</Button>}>
        <RoomMenuItems
          row={row}
          categories={[]}
          onNewCategory={() => {}}
          onLeaveRoom={onLeaveRoom}
        />
      </Menu>
    ));

    await mounted.user.click(screen.getByRole("button", { name: "Open" }));

    return { ...mounted, onLeaveRoom };
  }

  const item = (name: string) => screen.queryByRole("menuitem", { name });

  it("closes a 1:1 DM, and offers no Leave group", async () => {
    const { user } = await openMenu(ONE_TO_ONE);

    expect(item("Leave group")).toBeNull();

    await user.click(screen.getByRole("menuitem", { name: "Close conversation" }));
    await waitFor(() => expect(store.getState().sidebar.rows[ONE_TO_ONE]).toBeUndefined());
  });

  it("offers a group DM both, Leave group asking the sidebar for its confirmation", async () => {
    const { user, onLeaveRoom } = await openMenu(GROUP);

    expect(item("Close conversation")).not.toBeNull();

    const leave = screen.getByRole("menuitem", { name: "Leave group" });

    expect(leave.dataset.tone).toBe("danger");
    await user.click(leave);
    expect(onLeaveRoom).toHaveBeenCalledWith(rowOf(GROUP));
  });

  it.each([
    ["your notes", () => notesId],
    ["a channel", () => CHANNEL],
  ])("offers %s neither", async (_label, roomId) => {
    await openMenu(roomId());

    expect(item("Close conversation")).toBeNull();
    expect(item("Leave group")).toBeNull();
  });
});

describe("LeaveRoomDialog for a group DM", () => {
  function dialog(memberCount: number | null, open = true) {
    const onOpenChange = vi.fn();
    const name = rowOf(GROUP).sidebarDisplayName;

    return {
      name,
      onOpenChange,
      ui: () => (
        <LeaveRoomDialog
          roomId={GROUP}
          kind="direct"
          displayName={name}
          memberCount={memberCount}
          open={open}
          onOpenChange={onOpenChange}
        />
      ),
    };
  }

  it("says what leaving a group with others in it does", async () => {
    const { name, ui } = dialog(3);

    await mount("/", ui);

    expect(screen.getByRole("alertdialog", { name: `Leave ${name}?` }).textContent).toContain(
      "You'll stop receiving messages here, and the group will see that you left. Someone in the group can add you back later; if everyone leaves, the conversation is permanently deleted.",
    );
  });

  it("warns the last person that leaving deletes the conversation", async () => {
    const { ui } = dialog(1);

    await mount("/", ui);

    expect(screen.getByRole("alertdialog").textContent).toContain(
      "You're the last person in this group. Leaving permanently deletes the conversation and its messages.",
    );
  });

  it("reads the group's size from the room when it isn't given", async () => {
    mutations.setRoomDetail(directDetail(GROUP, 1), beginRoomRequest());

    const name = rowOf(GROUP).sidebarDisplayName;

    await mount("/", () => (
      <LeaveRoomDialog
        roomId={GROUP}
        kind="direct"
        displayName={name}
        open
        onOpenChange={() => {}}
      />
    ));

    expect(screen.getByRole("alertdialog").textContent).toContain("You're the last person");
  });

  it("leaves, takes the viewer home from the group, and says so", async () => {
    const leave = vi.spyOn(actions.rooms, "leave");
    const { name, onOpenChange, ui } = dialog(3);
    const { router, user } = await mount(`/r/${GROUP}`, ui);

    await user.click(screen.getByRole("button", { name: "Leave group" }));

    await waitFor(() => expect(toastTitled(`Left ${name}`)).toBeDefined());
    expect(leave).toHaveBeenCalledWith(GROUP);
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(router.state.location.pathname).toBe("/");
    expect(store.getState().sidebar.rows[GROUP]).toBeUndefined();
  });

  it("says when leaving deleted the group", async () => {
    vi.spyOn(actions.rooms, "leave").mockResolvedValue({ roomId: GROUP, deleted: true });

    const { name, ui } = dialog(1);
    const { router, user } = await mount(`/r/${CHANNEL}`, ui);

    await user.click(screen.getByRole("button", { name: "Leave group" }));

    await waitFor(() => expect(toastTitled(`Left and deleted ${name}`)).toBeDefined());
    // Somewhere else, the viewer stays put.
    expect(router.state.location.pathname).toBe(`/r/${CHANNEL}`);
  });

  it("keeps the dialog open and says why when leaving fails", async () => {
    vi.spyOn(actions.rooms, "leave").mockRejectedValue(new Error("Try again later"));

    const { name, onOpenChange, ui } = dialog(3);
    const { user } = await mount(`/r/${GROUP}`, ui);

    await user.click(screen.getByRole("button", { name: "Leave group" }));

    await waitFor(() =>
      expect(toastTitled(`Couldn't leave ${name}`)).toMatchObject({
        description: "Try again later",
        tone: "danger",
      }),
    );
    expect(onOpenChange).not.toHaveBeenCalled();
  });
});

describe("a DM's header and details", () => {
  async function headerMenu(roomId: number) {
    const mounted = await mount(`/r/${roomId}`, () => <DirectHeaderActions roomId={roomId} />);

    await mounted.user.click(screen.getByRole("button", { name: "Conversation options" }));

    return mounted;
  }

  const items = () => screen.getAllByRole("menuitem").map((item) => item.textContent);

  it("puts closing a 1:1 DM in the header's menu, with nothing to leave", async () => {
    await headerMenu(ONE_TO_ONE);

    expect(screen.getByRole("button", { name: "Add people" })).toBeDefined();
    expect(items()).toEqual(["Agent access", "Close conversation"]);
  });

  it("offers a group DM rename beside the menu, and close and leave in it", async () => {
    await headerMenu(GROUP);

    expect(screen.getByRole("button", { name: "Rename conversation" })).toBeDefined();
    expect(items()).toEqual(["Agent access", "Close conversation", "Leave group"]);
  });

  it("offers a closed DM Show in sidebar, which puts it back", async () => {
    mutations.setRoomDetail(directDetail(ONE_TO_ONE, 2), beginRoomRequest());
    await directs.close(ONE_TO_ONE);

    const { user } = await headerMenu(ONE_TO_ONE);

    expect(items()).toEqual(["Agent access", "Show in sidebar"]);
    await user.click(screen.getByRole("menuitem", { name: "Show in sidebar" }));
    await waitFor(() => expect(store.getState().sidebar.rows[ONE_TO_ONE]).toBeDefined());
  });

  it("opens Leave group's confirmation from the header's menu", async () => {
    const { user } = await headerMenu(GROUP);

    await user.click(screen.getByRole("menuitem", { name: "Leave group" }));

    expect(
      await screen.findByRole("alertdialog", {
        name: `Leave ${rowOf(GROUP).displayName}?`,
      }),
    ).toBeDefined();
  });

  it("lists close and leave among a group DM's details", async () => {
    mutations.setRoomDetail(directDetail(GROUP, 3), beginRoomRequest());

    const { user } = await mount(`/r/${GROUP}`, () => <DetailsPane roomId={GROUP} />);
    const manage = screen.getByRole("list", { name: "Manage this conversation" });
    const leave = screen.getByRole("button", { name: "Leave group" });

    expect(manage.contains(leave)).toBe(true);
    expect(manage.contains(screen.getByRole("button", { name: "Agent access" }))).toBe(true);
    expect(leave.dataset.tone).toBe("danger");

    await user.click(screen.getByRole("button", { name: "Close conversation" }));
    await waitFor(() => expect(store.getState().sidebar.rows[GROUP]).toBeUndefined());
    expect(await screen.findByRole("button", { name: "Show in sidebar" })).toBeDefined();
  });

  it("does not offer agent access in a conversation with a bot", async () => {
    await headerMenu(SEED_IDS.rooms.dmEmber);
    expect(items()).toEqual(["Close conversation"]);
  });

  const pending: DirectAgentRequest = {
    id: 937,
    agentId: 23,
    agentName: "Research helper",
    ownerId: SEED_IDS.viewer,
    ownerName: "Riel",
    approved: true,
    approvalCount: 1,
    participantCount: 2,
    active: false,
    approvalsEnabled: true,
  };

  it("requests access in just this DM and lets the owner cancel while waiting", async () => {
    const { user } = await headerMenu(ONE_TO_ONE);
    const path = `/api/v1/directs/${ONE_TO_ONE}/agent-access`;
    const agents = [{ id: pending.agentId, name: pending.agentName }];
    const available = { status: 200, json: { eligible: true, agents, requests: [] } };

    const handle = vi
      .spyOn(network.server, "handle")
      .mockResolvedValueOnce(available)
      .mockResolvedValueOnce({
        status: 200,
        json: { eligible: true, agents: [], requests: [pending] },
      })
      .mockResolvedValueOnce(available);

    await user.click(screen.getByRole("menuitem", { name: "Agent access" }));
    const request = await screen.findByRole("button", { name: "Request access" });
    expect(screen.getByRole("dialog").textContent).toContain("past and future");
    expect(screen.getByRole("dialog").textContent).toContain("connections and tokens");
    expect(screen.getByRole("dialog").textContent).toContain("everyone must agree again");
    expect(screen.getByRole("dialog").textContent).toContain("counts as your approval");
    expect(screen.getByRole("dialog").textContent).toContain("Requests don’t send notifications");
    expect(handle).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ method: "GET", path }),
    );
    await user.click(request);
    expect(await screen.findByText(/1 of 2 approved/)).toBeDefined();
    expect(screen.getByRole("dialog").textContent).toContain("Ask everyone else");
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    expect(handle).toHaveBeenLastCalledWith(
      expect.objectContaining({ method: "POST", path, body: { agentId: 23 } }),
    );
    await user.click(screen.getByRole("button", { name: "Cancel request" }));
    expect(await screen.findByRole("button", { name: "Request access" })).toBeDefined();
    expect(handle).toHaveBeenLastCalledWith(
      expect.objectContaining({ method: "DELETE", path: `${path}/937` }),
    );
  });

  const other = {
    ...pending,
    ownerId: SEED_IDS.users.priya,
    ownerName: "Priya",
    approved: false,
    approvalCount: 2,
    participantCount: 3,
  };

  it("shows the requester, waits for approval to succeed, then lets any member revoke", async () => {
    const { user } = await headerMenu(GROUP);
    const path = `/api/v1/directs/${GROUP}/agent-access/937`;
    const active = { ...other, approved: true, approvalCount: 3, active: true };
    const release = Promise.withResolvers<void>();

    const handle = vi
      .spyOn(network.server, "handle")
      .mockResolvedValueOnce({
        status: 200,
        json: { eligible: true, agents: [], requests: [other] },
      })
      .mockImplementationOnce(async () => {
        await release.promise;

        return { status: 200, json: { eligible: true, agents: [], requests: [active] } };
      })
      .mockResolvedValueOnce({ status: 200, json: { eligible: true, agents: [], requests: [] } });

    await user.click(screen.getByRole("menuitem", { name: "Agent access" }));
    const approve = await screen.findByRole("button", { name: "Approve" });
    expect(screen.getByRole("dialog").textContent).toContain("Research helper");
    expect(screen.getByRole("dialog").textContent).toContain("Priya");
    expect(screen.getByRole("button", { name: "Decline" })).toBeDefined();
    await user.click(approve);
    await waitFor(() =>
      expect(handle).toHaveBeenLastCalledWith(expect.objectContaining({ method: "PUT", path })),
    );
    await user.click(screen.getByRole("button", { name: "Done" }));
    expect(screen.getByRole("dialog")).toBeDefined();
    expect(screen.queryByRole("button", { name: "Revoke access" })).toBeNull();
    release.resolve();
    await user.click(await screen.findByRole("button", { name: "Revoke access" }));
    await waitFor(() =>
      expect(screen.getByRole("dialog").textContent).not.toContain("Research helper"),
    );
    expect(handle).toHaveBeenLastCalledWith(expect.objectContaining({ method: "DELETE", path }));
  });

  it("refreshes another participant’s decision in the open dialog", async () => {
    const { user } = await headerMenu(ONE_TO_ONE);
    const active = { ...pending, active: true, approvalCount: 2 };

    vi.spyOn(network.server, "handle")
      .mockResolvedValueOnce({
        status: 200,
        json: { eligible: true, agents: [], requests: [pending] },
      })
      .mockResolvedValueOnce({
        status: 200,
        json: { eligible: true, agents: [], requests: [active] },
      });

    await user.click(screen.getByRole("menuitem", { name: "Agent access" }));
    expect(await screen.findByText(/1 of 2 approved/)).toBeDefined();
    await user.click(screen.getByRole("button", { name: "Refresh access" }));
    expect(await screen.findByText(/Access granted/)).toBeDefined();
    expect(screen.getByRole("button", { name: "Revoke access" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Cancel request" })).toBeNull();
  });

  it("shows a pause to someone who already approved and still allows cancellation", async () => {
    const { user } = await headerMenu(GROUP);
    const path = `/api/v1/directs/${GROUP}/agent-access`;
    const approved = { ...other, approved: true };

    const handle = vi
      .spyOn(network.server, "handle")
      .mockResolvedValueOnce({
        status: 200,
        json: { eligible: true, agents: [], requests: [approved] },
      })
      .mockResolvedValueOnce({
        status: 200,
        json: {
          eligible: true,
          agents: [],
          requests: [{ ...approved, approvalsEnabled: false }],
        },
      })
      .mockResolvedValueOnce({
        status: 200,
        json: { eligible: true, agents: [], requests: [] },
      });

    await user.click(screen.getByRole("menuitem", { name: "Agent access" }));
    expect(await screen.findByText(/2 of 3 approved/)).toBeDefined();
    expect(screen.getByRole("dialog").textContent).toContain("Ask everyone else");
    await user.click(screen.getByRole("button", { name: "Refresh access" }));
    expect(await screen.findByText(/Approvals paused/)).toBeDefined();
    expect(screen.getByRole("dialog").textContent).not.toContain("Ask everyone else");
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    await user.click(await screen.findByRole("button", { name: "Cancel request" }));
    expect(await screen.findByText(/No agents have access/)).toBeDefined();
    expect(handle).toHaveBeenLastCalledWith(
      expect.objectContaining({ method: "DELETE", path: `${path}/937` }),
    );
  });

  it("declines the selected request and reloads if it has since been replaced", async () => {
    const { user } = await headerMenu(GROUP);
    const path = `/api/v1/directs/${GROUP}/agent-access`;
    const replacement = { ...other, id: 938, agentName: "New helper" };

    const handle = vi
      .spyOn(network.server, "handle")
      .mockResolvedValueOnce({
        status: 200,
        json: { eligible: true, agents: [], requests: [other] },
      })
      .mockResolvedValueOnce({ status: 404, json: null })
      .mockResolvedValueOnce({
        status: 200,
        json: { eligible: true, agents: [], requests: [replacement] },
      });

    await user.click(screen.getByRole("menuitem", { name: "Agent access" }));
    await user.click(await screen.findByRole("button", { name: "Decline" }));
    expect(await screen.findByText("New helper")).toBeDefined();
    expect(screen.getByRole("alert")).toBeDefined();
    expect(handle.mock.calls.map(([{ method, path: url }]) => [method, url])).toEqual([
      ["GET", path],
      ["DELETE", `${path}/937`],
      ["GET", path],
    ]);
  });

  it("reads again on reopen and ignores an earlier reply after the request was withdrawn", async () => {
    const { user } = await headerMenu(ONE_TO_ONE);
    const release = Promise.withResolvers<void>();

    const handle = vi
      .spyOn(network.server, "handle")
      .mockImplementationOnce(async () => {
        await release.promise;

        return { status: 200, json: { eligible: true, agents: [], requests: [pending] } };
      })
      .mockResolvedValueOnce({ status: 200, json: { eligible: true, agents: [], requests: [] } });

    await user.click(screen.getByRole("menuitem", { name: "Agent access" }));
    await waitFor(() => expect(handle).toHaveBeenCalledTimes(1));
    await user.click(screen.getByRole("button", { name: "Done" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await user.click(screen.getByRole("button", { name: "Conversation options" }));
    await user.click(screen.getByRole("menuitem", { name: "Agent access" }));
    expect(await screen.findByText(/No agents have access/)).toBeDefined();
    await act(async () => {
      release.resolve();
      await release.promise;
    });
    expect(screen.queryByRole("button", { name: "Cancel request" })).toBeNull();
    expect(handle).toHaveBeenCalledTimes(2);
  });

  it("can retry a failed read and revoke access even when sharing is paused", async () => {
    const { user } = await headerMenu(ONE_TO_ONE);
    const paused = { ...pending, approvalCount: 2 };

    const handle = vi
      .spyOn(network.server, "handle")
      .mockResolvedValueOnce({ status: 404, json: null })
      .mockResolvedValueOnce({
        status: 200,
        json: { eligible: false, agents: [], requests: [paused] },
      })
      .mockResolvedValueOnce({ status: 200, json: { eligible: false, agents: [], requests: [] } });

    await user.click(screen.getByRole("menuitem", { name: "Agent access" }));
    await user.click(await screen.findByRole("button", { name: "Try again" }));
    expect(await screen.findByText(/Access paused/)).toBeDefined();
    await user.click(screen.getByRole("button", { name: "Revoke access" }));
    await waitFor(() =>
      expect(handle).toHaveBeenLastCalledWith(expect.objectContaining({ method: "DELETE" })),
    );
  });
});

describe("the quick switcher", () => {
  // The switcher reads the layout and keeps its active option in view.
  beforeEach(() => {
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: (media: string) =>
        Object.assign(new EventTarget(), {
          matches: false,
          media,
          onchange: null,
          addListener: () => undefined,
          removeListener: () => undefined,
        }),
    });
    Element.prototype.scrollIntoView = () => {};
  });

  afterEach(() => {
    Reflect.deleteProperty(window, "matchMedia");
    Reflect.deleteProperty(Element.prototype, "scrollIntoView");
  });

  async function pick(query: string, option: RegExp) {
    const mounted = await mount("/", () => <SwitcherDialog open onOpenChange={() => {}} />);

    await mounted.user.type(screen.getByRole("combobox"), query);
    await mounted.user.click(await screen.findByRole("option", { name: option }));

    return mounted;
  }

  it("puts a closed 1:1 DM back in the sidebar as it opens it", async () => {
    const name = rowOf(ONE_TO_ONE).sidebarDisplayName;

    await directs.close(ONE_TO_ONE);

    const reopen = vi.spyOn(directs, "reopen");
    const { router } = await pick(name, new RegExp(name));

    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${ONE_TO_ONE}`));
    expect(reopen).toHaveBeenCalledWith(ONE_TO_ONE);
    expect(store.getState().sidebar.rows[ONE_TO_ONE]).toBeDefined();
  });

  it("puts a closed group DM back in the sidebar as it opens it", async () => {
    await directs.close(GROUP);

    const reopen = vi.spyOn(directs, "reopen");
    // The server's catalogue names a group by its people.
    const { router } = await pick("Priya", /Jonah .*Priya/);

    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${GROUP}`));
    expect(reopen).toHaveBeenCalledWith(GROUP);
    expect(store.getState().sidebar.rows[GROUP]).toBeDefined();
  });

  it("names a DM thread's conversation without a channel's #", async () => {
    const name = rowOf(ONE_TO_ONE).sidebarDisplayName;

    await startThread(ONE_TO_ONE, "Weekend plans");
    await startThread(CHANNEL, "Launch plans");
    await mount("/", () => <SwitcherDialog open onOpenChange={() => {}} />);
    await userEvent.setup().type(screen.getByRole("combobox"), "plans");

    const direct = await screen.findByRole("option", { name: /Weekend plans/ });
    const channel = await screen.findByRole("option", { name: /Launch plans/ });

    expect(direct.textContent).toContain(`in ${name}`);
    expect(direct.textContent).not.toContain("#");
    expect(channel.textContent).toContain("in #general");
  });

  it("names a note-to-self thread by the viewer, opening it in place", async () => {
    const me = store.getState().me?.user.name ?? "";

    expect(me).not.toBe("");

    const threadId = await startThread(notesId, "Reading list");
    const reopen = vi.spyOn(directs, "reopen");
    const { router } = await pick("Reading", /Reading list/);

    expect(screen.getByRole("option", { name: /Reading list/ }).textContent).toContain(`in ${me}`);
    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${notesId}/t/${threadId}`));
    expect(reopen).not.toHaveBeenCalled();
  });

  it("puts a closed DM back in the sidebar as it opens one of its threads", async () => {
    const threadId = await startThread(ONE_TO_ONE, "Weekend plans");

    await directs.close(ONE_TO_ONE);

    const reopen = vi.spyOn(directs, "reopen");
    const { router } = await pick("Weekend", /Weekend plans/);

    await waitFor(() =>
      expect(router.state.location.pathname).toBe(`/r/${ONE_TO_ONE}/t/${threadId}`),
    );
    expect(reopen).toHaveBeenCalledWith(ONE_TO_ONE);
    expect(store.getState().sidebar.rows[ONE_TO_ONE]).toBeDefined();
  });

  it("treats a thread in a DM the catalogue doesn't list (a hidden one) as the DM's", async () => {
    const name = rowOf(ONE_TO_ONE).sidebarDisplayName;
    const threadId = await startThread(ONE_TO_ONE, "Weekend plans");

    // A legacy hidden DM (`invisible`): its threads are in the catalogue, the room itself isn't.
    await actions.organize.setInvolvement(ONE_TO_ONE, "invisible");
    // The row's removal, as the server publishes it.
    mutations.applyEvents(
      [{ seq: 1, topic: "user", type: "sidebar.row.removed", data: { roomId: ONE_TO_ONE } }],
      Date.now(),
    );
    expect(store.getState().sidebar.rows[ONE_TO_ONE]).toBeUndefined();

    const reopen = vi.spyOn(directs, "reopen");

    const { router, user } = await mount("/", () => (
      <SwitcherDialog open onOpenChange={() => {}} />
    ));

    await user.type(screen.getByRole("combobox"), "Weekend");

    const option = await screen.findByRole("option", { name: /Weekend plans/ });

    expect(option.textContent).toContain(`in ${name}`);
    expect(option.textContent).not.toContain("#");
    expect(screen.queryByRole("option", { name: new RegExp(`^${name}`) })).toBeNull();

    await user.click(option);

    await waitFor(() =>
      expect(router.state.location.pathname).toBe(`/r/${ONE_TO_ONE}/t/${threadId}`),
    );
    expect(reopen).toHaveBeenCalledWith(ONE_TO_ONE);
    // Showing it again restores the sidebar row, following everything as the server does.
    expect(store.getState().sidebar.rows[ONE_TO_ONE]?.membership.involvement).toBe("everything");
  });

  it("opens a DM already in the sidebar without reopening it", async () => {
    const name = rowOf(ONE_TO_ONE).sidebarDisplayName;
    const reopen = vi.spyOn(directs, "reopen");
    const { router } = await pick(name, new RegExp(name));

    await waitFor(() => expect(router.state.location.pathname).toBe(`/r/${ONE_TO_ONE}`));
    expect(reopen).not.toHaveBeenCalled();
  });
});
