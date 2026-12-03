import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { meFixture } from "../../api/testing.ts";
import { store } from "../../store/store.ts";
import { bots } from "../../sync/admin.ts";
import { ActionError } from "../../sync/run.ts";
import { meAgents } from "../../sync/settings.ts";
import { avatarUploads } from "../bot-avatar/avatar-choice.ts";
import { AgentNewPage } from "./agent-new-page.tsx";

async function mount(admin: boolean, search = "") {
  store.setState({
    me: { ...meFixture, user: { ...meFixture.user, role: admin ? "administrator" : "member" } },
  });
  const root = createRootRoute({ component: Outlet });
  const shell = createRoute({ getParentRoute: () => root, id: "shell", component: Outlet });

  const route = createRoute({
    getParentRoute: () => shell,
    path: "agents/new",
    component: AgentNewPage,
    validateSearch: (s: { kind?: string }) => s,
  });

  const router = createRouter({
    routeTree: root.addChildren([shell.addChildren([route])]),
    history: createMemoryHistory({ initialEntries: [`/agents/new${search}`] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());
}

afterEach(() => {
  sessionStorage.clear();
  vi.restoreAllMocks();
  store.setState({ me: null });
});

it("offers both onboarding paths to administrators", async () => {
  await mount(true);
  expect(screen.getByRole("link", { name: "Personal agent" }).getAttribute("href")).toContain(
    "kind=personal",
  );
  expect(screen.getByRole("link", { name: "Workspace agent" }).getAttribute("href")).toContain(
    "kind=workspace",
  );
});

it.each([
  { enabled: false, limit: 1, message: /turned off/ },
  { enabled: true, limit: 0, message: /as many agents/ },
])(
  "honors personal agent policy even on a member's workspace URL",
  async ({ enabled, limit, message }) => {
    const workspace = vi.spyOn(bots, "workspaceSetup");
    vi.spyOn(meAgents, "list").mockResolvedValue({
      agents: [],
      enabled,
      limit,
      capabilities: [],
      rooms: [],
      mcpUrl: null,
      oauthAvailable: false,
    });
    await mount(false, "?kind=workspace");
    expect(await screen.findByText(message)).toBeTruthy();
    expect(workspace).not.toHaveBeenCalled();
  },
);

it("restores webhook setup after Google confirmation without storing its URL or returned key", async () => {
  window.matchMedia = (query) =>
    Object.assign(new EventTarget(), {
      matches: false,
      media: query,
      onchange: null,
      addListener: () => {},
      removeListener: () => {},
    });
  vi.spyOn(bots, "workspaceSetup").mockResolvedValue({
    rooms: [],
    capabilities: ["react"],
    mcpUrl: null,
  });
  vi.spyOn(avatarUploads, "render").mockResolvedValue(new File(["png"], "avatar.png"));
  vi.spyOn(avatarUploads, "upload").mockResolvedValue("signed-avatar");

  const create = vi
    .spyOn(bots, "createWorkspace")
    .mockRejectedValueOnce(new ActionError("SudoRequired", "Confirm with Google"))
    .mockResolvedValueOnce({
      agentId: 82,
      botId: 91,
      name: "Hooks",
      botKey: { id: 91, name: "Hooks", key: "one-time-key", exampleCommand: "curl example" },
      credential: null,
      secret: null,
      mcpUrl: null,
    });

  const next = () => fireEvent.click(screen.getByRole("button", { name: "Next" }));
  await mount(true, "?kind=workspace");
  fireEvent.click(await screen.findByRole("radio", { name: "Webhook bot" }));
  next();
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Hooks" } });
  fireEvent.change(screen.getByLabelText("Webhook URL"), {
    target: { value: "https://example.test/private-key" },
  });
  next();
  next();
  fireEvent.click(screen.getByRole("button", { name: "Create agent" }));
  await waitFor(() =>
    expect(sessionStorage.getItem("smartfire.draft.workspace-agent")).toContain("Hooks"),
  );
  expect(sessionStorage.getItem("smartfire.draft.workspace-agent")).not.toContain("private-key");
  cleanup();
  await mount(true, "?kind=workspace");
  expect(await screen.findByLabelText("Name")).toHaveProperty("value", "Hooks");
  expect(screen.getByLabelText("Webhook URL")).toHaveProperty("value", "");
  fireEvent.change(screen.getByLabelText("Webhook URL"), {
    target: { value: "https://example.test/private-key" },
  });
  next();
  next();
  fireEvent.click(screen.getByRole("button", { name: "Create agent" }));
  expect(await screen.findByText("one-time-key")).toBeTruthy();
  expect(create).toHaveBeenLastCalledWith(
    expect.objectContaining({
      issueToken: false,
      includeBotKey: true,
      runtime: "webhook",
      webhookUrl: "https://example.test/private-key",
    }),
  );
  expect(sessionStorage.getItem("smartfire.draft.workspace-agent")).toBeNull();
});
