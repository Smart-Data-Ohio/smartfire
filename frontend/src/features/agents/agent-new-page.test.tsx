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
import { WIZARD_DRAFT_KEY } from "../settings/agent-wizard.tsx";
import { emptyDraft, serializeDraft } from "../settings/agents-format.ts";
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

it("returns a member who reached the limit during confirmation to the available sign-in clients", async () => {
  vi.spyOn(meAgents, "list").mockResolvedValue({
    agents: [
      {
        id: 8,
        userId: 29,
        name: "Existing",
        iconName: null,
        iconUrl: null,
        botAvatar: null,
        avatarUrl: null,
        provider: null,
        runtime: null,
        description: null,
        dailyMessageCap: null,
        suspended: false,
        wakePolicy: "owner",
        pausedAt: null,
        pausedBy: null,
        roomIds: [],
        capabilities: [],
        lastUsedAt: null,
        createdAt: "2026-10-13T12:00:00Z",
        credentials: [],
      },
    ],
    enabled: true,
    limit: 1,
    capabilities: [],
    rooms: [],
    mcpUrl: null,
    oauthAvailable: true,
  });
  sessionStorage.setItem(
    WIZARD_DRAFT_KEY,
    serializeDraft({ ...emptyDraft([]), client: "cursor", name: "Second agent" }),
  );
  await mount(false);
  expect(await screen.findByRole("radio", { name: /Claude Code/i })).toBeTruthy();
  expect(screen.queryByRole("radio", { name: /Cursor/i })).toBeNull();
  expect(screen.queryByRole("button", { name: "Create agent" })).toBeNull();
});

it.each(["personal", "workspace"] as const)(
  "removes unavailable rooms from a restored %s draft before issuing credentials",
  async (kind) => {
    const rooms = [{ id: 1, name: "Design", open: true, private: false }];
    const options = { rooms, capabilities: ["react"], mcpUrl: null };
    vi.spyOn(bots, "workspaceSetup").mockResolvedValue(options);
    vi.spyOn(meAgents, "list").mockResolvedValue({
      ...options,
      agents: [],
      enabled: true,
      limit: 2,
      oauthAvailable: false,
    });
    vi.spyOn(avatarUploads, "render").mockResolvedValue(new File(["png"], "avatar.png"));
    vi.spyOn(avatarUploads, "upload").mockResolvedValue("signed-avatar");

    const create =
      kind === "personal" ? vi.spyOn(meAgents, "create") : vi.spyOn(bots, "createWorkspace");

    create.mockRejectedValue(new Error("Offline"));

    const draft = serializeDraft({
      ...emptyDraft(["react"]),
      client: "codex",
      name: "Helper",
      roomIds: [1, 3],
    });

    if (kind === "personal") sessionStorage.setItem(WIZARD_DRAFT_KEY, draft);
    else
      sessionStorage.setItem(
        "smartfire.draft.workspace-agent",
        new URLSearchParams({ wizard: draft, scope: "rooms" }).toString(),
      );
    await mount(kind === "workspace", `?kind=${kind}`);
    expect(await screen.findByText(/some selected rooms are no longer available/i)).toBeTruthy();
    expect(screen.getByRole("checkbox", { name: /Design/ })).toHaveProperty("checked", true);
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
    fireEvent.click(screen.getByRole("button", { name: "Create agent" }));
    await waitFor(() =>
      expect(create).toHaveBeenCalledWith(expect.objectContaining({ roomIds: [1] })),
    );
  },
);

it("recovers an uploaded personal avatar at Identity and asks the member to choose the image again", async () => {
  vi.spyOn(meAgents, "list").mockResolvedValue({
    agents: [],
    enabled: true,
    limit: 2,
    capabilities: [],
    rooms: [],
    mcpUrl: null,
    oauthAvailable: false,
  });

  const draft = serializeDraft({
    ...emptyDraft([]),
    client: "codex",
    name: "Helper",
    avatar: { kind: "upload", file: new File(["private image data"], "private-photo.png") },
  });

  expect(draft).not.toContain("private");
  sessionStorage.setItem(WIZARD_DRAFT_KEY, draft);
  await mount(false);
  expect(await screen.findByLabelText("Name")).toHaveProperty("value", "Helper");
  expect(screen.getByRole("radio", { name: "Upload an image" })).toHaveProperty("checked", true);
  fireEvent.click(screen.getByRole("button", { name: "Next" }));
  expect(screen.getByText(/choose your image again/i)).toBeTruthy();
  expect(screen.getByLabelText("Name")).toBeTruthy();
});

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
    .mockRejectedValueOnce(
      new ActionError("Validation", "Validation failed", {
        webhookUrl: ["must be an HTTP or HTTPS URL"],
      }),
    )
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
  expect(await screen.findByText("must be an HTTP or HTTPS URL")).toBeTruthy();
  expect(screen.getByLabelText("Webhook URL").getAttribute("aria-invalid")).toBe("true");
  fireEvent.change(screen.getByLabelText("Webhook URL"), {
    target: { value: "https://correct.example/hooks" },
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
      webhookUrl: "https://correct.example/hooks",
    }),
  );
  expect(sessionStorage.getItem("smartfire.draft.workspace-agent")).toBeNull();
});
