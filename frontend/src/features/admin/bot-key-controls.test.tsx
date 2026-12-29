import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import type { Bot } from "../../gen/Bot.ts";
import type { BotChange } from "../../gen/BotChange.ts";
import type { Workspace } from "../../gen/Workspace.ts";
import { bots, oauthClients } from "../../sync/admin.ts";
import { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { toastSnapshot } from "../../ui/toast-store.ts";
import { AdminContext } from "./admin-parts.tsx";
import { BotSection } from "./bot-section.tsx";
import { BotsSection } from "./bots-section.tsx";

const workspace: Workspace = {
  name: "Smartfire",
  logoUrl: "/logo",
  logoStillUrl: null,
  bannerUrl: null,
  bannerStillUrl: null,
  logoAttached: false,
  inviteSplashUrl: null,
  joinUrl: "https://chat.example/join/test",
  canAdminister: true,
  restrictRoomCreationToAdministrators: false,
  afkPolicy: { roomId: null, timeoutMinutes: 5 },
  uploadLimitBytes: 100 * 1024 * 1024,
  stageAudienceBudget: 300,
  memberAgentsEnabled: true,
  memberAgentLimit: 3,
  agentPingTrustDefault: "everyone",
  version: "test",
  description: "",
  agentGuidelines: "",
  vanitySlug: null,
  vanityUrl: null,
  defaultSummaryAgentId: null,
  storageMaxFileBytes: 10_485_760,
  storageQuotaBytes: 104_857_600,
};

const bot = {
  id: 9,
  name: "Personal helper",
  avatarUrl: "/avatar.svg",
  avatarAttached: false,
  iconName: null,
  icon: null,
  webhookUrl: null,
  canAdminister: true,
  supportsBotKey: false,
  agent: {
    id: 11,
    provider: null,
    runtime: null,
    description: null,
    dailyMessageCap: null,
    dailyExternalActionCap: null,
    usage: "0 messages",
    suspended: false,
    paused: false,
    ledgerUrl: "/agents/11/events",
    approvalsUrl: "/agents/11/approvals",
  },
  signingSecret: null,
  github: null,
  botAvatar: null,
} satisfies Bot;

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

async function renderSection(ui: ReactNode, detail = false, canAdminister = true) {
  const root = createRootRoute({
    component: () => (
      <AdminContext value={{ workspace: { ...workspace, canAdminister }, replace: () => {} }}>
        {ui}
      </AdminContext>
    ),
  });

  const section = createRoute({
    getParentRoute: () => root,
    path: detail ? "admin/bots/$botId" : "admin/bots",
  });

  const router = createRouter({
    routeTree: root.addChildren([
      section,
      ...["agents/$agentId", "agents/$agentId/events", "agents/$agentId/approvals"].map((path) =>
        createRoute({ getParentRoute: () => root, path }),
      ),
    ]),
    basepath: "/app",
    history: createMemoryHistory({
      initialEntries: [detail ? "/app/admin/bots/9" : "/app/admin/bots"],
    }),
    defaultNotFoundComponent: () => null,
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());
}

it("keeps personal-agent management without offering an unavailable bot key", async () => {
  vi.spyOn(bots, "get").mockResolvedValue(bot);
  await renderSection(<BotSection />, true);
  expect(await screen.findByRole("link", { name: "Credentials" })).toBeTruthy();
  expect(screen.getByRole("link", { name: "Grants" })).toBeTruthy();
  expect(screen.getByRole("link", { name: "Activity ledger" }).getAttribute("href")).toBe(
    "/app/agents/11/events",
  );
  expect(screen.getByRole("link", { name: "Profile" }).getAttribute("href")).toBe("/app/agents/11");
  expect(screen.getByRole("button", { name: "Kill switch" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Remove this bot" })).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Generate a new key" })).toBeNull();
});

it("keeps workspace bot-key generation available", async () => {
  vi.spyOn(bots, "get").mockResolvedValue({ ...bot, supportsBotKey: true });
  await renderSection(<BotSection />, true);
  expect(await screen.findByRole("button", { name: "Generate a new key" })).toBeTruthy();
});

it("shows bot-key posting commands only for bots that support keys", async () => {
  const summary = {
    id: bot.id,
    name: bot.name,
    avatarUrl: bot.avatarUrl,
    icon: null,
    botAvatar: null,
    ownership: "Personal agent · Owned by David",
    paused: false,
    supportsBotKey: false,
    rooms: [
      {
        id: 1,
        name: "Ops",
        messageCommand: "curl -d 'Hello!' /rooms/1/BOT_KEY/messages",
        attachmentCommand: 'curl -F "attachment=@/path/to/file" /rooms/1/BOT_KEY/messages',
      },
    ],
  };

  vi.spyOn(bots, "list").mockResolvedValue({
    bots: [summary, { ...summary, id: 10, name: "Workspace helper", supportsBotKey: true }],
  });
  vi.spyOn(oauthClients, "list").mockResolvedValue({ clients: [], oauthAvailable: false });
  await renderSection(<BotsSection />);

  const personal = (await screen.findByText("Personal helper", { selector: "strong" })).closest(
    "li",
  );

  const workspaceBot = screen.getByText("Workspace helper", { selector: "strong" }).closest("li");

  if (personal === null || workspaceBot === null) throw new Error("Missing bot row");
  expect(within(personal).getByText("Edit", { selector: "a" })).toBeTruthy();
  expect(personal.querySelector("details")).toBeNull();
  expect(workspaceBot.querySelector("details")).toBeTruthy();
  expect(within(workspaceBot).getByText("curl -d 'Hello!' /rooms/1/BOT_KEY/messages")).toBeTruthy();
});

it("lets an administrator pause and resume any agent, and shows it paused", async () => {
  vi.spyOn(bots, "get").mockResolvedValue(bot);

  const setPaused = vi
    .spyOn(bots, "setPaused")
    .mockResolvedValueOnce({ bot: { ...bot, agent: { ...bot.agent, paused: true } }, notice: null })
    .mockResolvedValueOnce({ bot, notice: null });

  await renderSection(<BotSection />, true);
  fireEvent.click(await screen.findByRole("button", { name: "Pause" }));

  expect(await screen.findByText("This agent is paused.")).toBeTruthy();
  expect(setPaused).toHaveBeenCalledWith(9, true);
  expect(toastSnapshot().some((shown) => shown.title === "Agent paused")).toBe(true);

  fireEvent.click(screen.getByRole("button", { name: "Resume" }));

  expect(await screen.findByRole("button", { name: "Pause" })).toBeTruthy();
  expect(setPaused).toHaveBeenLastCalledWith(9, false);
  expect(screen.queryByText("This agent is paused.")).toBeNull();
});

it("offers the owner no pause on the bot page: theirs is in Settings → Agents", async () => {
  vi.spyOn(bots, "get").mockResolvedValue({ ...bot, canAdminister: false });
  await renderSection(<BotSection />, true);

  expect(await screen.findByRole("button", { name: "Kill switch" })).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Pause" })).toBeNull();
});

it("skips directory and bot reads for a non-administrator", async () => {
  const directory = vi.spyOn(actions.agents, "loadDirectory");
  const list = vi.spyOn(bots, "list");
  await renderSection(<BotsSection />, false, false);
  expect(directory).not.toHaveBeenCalled();
  expect(list).not.toHaveBeenCalled();
});

it("marks a paused agent on the bot list", async () => {
  const summary = {
    id: 9,
    name: "Personal helper",
    avatarUrl: "/avatar.svg",
    icon: null,
    botAvatar: null,
    ownership: "Personal agent · Owned by David",
    paused: true,
    supportsBotKey: false,
    rooms: [],
  };

  vi.spyOn(bots, "list").mockResolvedValue({
    bots: [summary, { ...summary, id: 10, name: "Runner", paused: false }],
  });
  vi.spyOn(oauthClients, "list").mockResolvedValue({ clients: [], oauthAvailable: false });
  await renderSection(<BotsSection />);

  const paused = (await screen.findByText("Personal helper", { selector: "strong" })).closest("li");
  const running = screen.getByText("Runner", { selector: "strong" }).closest("li");

  if (paused === null || running === null) throw new Error("Missing bot row");
  expect(within(paused).getByText("Paused")).toBeTruthy();
  expect(within(running).queryByText("Paused")).toBeNull();
});

it("keeps an unsaved name edit when the agent is paused", async () => {
  vi.spyOn(bots, "get").mockResolvedValue(bot);
  vi.spyOn(bots, "setPaused").mockResolvedValue({
    bot: { ...bot, agent: { ...bot.agent, paused: true } },
    notice: null,
  });
  await renderSection(<BotSection />, true);
  const name = await screen.findByRole("textbox", { name: "Name" });
  fireEvent.change(name, { target: { value: "Unsaved new name" } });
  fireEvent.click(screen.getByRole("button", { name: "Pause" }));
  await screen.findByText("This agent is paused.");
  expect(name).toHaveProperty("value", "Unsaved new name");
});

function deferred<T>() {
  let resolve!: (answer: T) => void;
  let reject!: (error: Error) => void;

  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });

  return { promise, resolve, reject };
}

it("keeps a pause that answers before a save sent while it was out", async () => {
  const pause = deferred<BotChange>();
  const edit = deferred<BotChange>();
  vi.spyOn(bots, "get").mockResolvedValue(bot);
  vi.spyOn(bots, "setPaused").mockReturnValue(pause.promise);
  const update = vi.spyOn(bots, "update").mockReturnValue(edit.promise);
  await renderSection(<BotSection />, true);
  fireEvent.click(await screen.findByRole("button", { name: "Pause" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Name" }), { target: { value: "Renamed" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(update).toHaveBeenCalledOnce());
  await act(async () =>
    pause.resolve({ bot: { ...bot, agent: { ...bot.agent, paused: true } }, notice: null }),
  );
  expect(screen.getByRole("button", { name: "Resume" })).toBeTruthy();
  await act(async () => edit.resolve({ bot: { ...bot, name: "Renamed" }, notice: null }));
  expect(screen.getByRole("textbox", { name: "Name" })).toHaveProperty("value", "Renamed");
  expect(screen.queryByRole("button", { name: "Resume" })).not.toBeNull();
});

it("pauses again after a pause whose answer was lost", async () => {
  vi.spyOn(bots, "get").mockResolvedValue(bot);

  const request = vi
    .spyOn(bots, "setPaused")
    .mockRejectedValueOnce(new ActionError("NetworkError", "Lost pause response"))
    .mockResolvedValueOnce({ bot: { ...bot, agent: { ...bot.agent, paused: true } }, notice: null })
    .mockResolvedValueOnce({ bot, notice: null });

  await renderSection(<BotSection />, true);
  fireEvent.click(await screen.findByRole("button", { name: "Pause" }));
  await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
  await act(async () => {});
  fireEvent.click(screen.getByRole("button", { name: "Pause" }));
  fireEvent.click(await screen.findByRole("button", { name: "Resume" }));
  await screen.findByRole("button", { name: "Pause" });
  expect(request).toHaveBeenCalledTimes(3);
});
