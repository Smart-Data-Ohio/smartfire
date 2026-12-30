import { cleanup, fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Workspace } from "../../gen/Workspace.ts";
import { admin } from "../../sync/admin.ts";
import { AdminContext } from "./admin-parts.tsx";
import { renderInRouter } from "./testing.tsx";
import { WorkspaceSection } from "./workspace-section.tsx";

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

beforeEach(() => {
  vi.stubGlobal("matchMedia", (media: string) =>
    Object.assign(new EventTarget(), { media, matches: false, onchange: null }),
  );
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("lets an administrator save the upload limit in MB", async () => {
  const next = { ...workspace, uploadLimitBytes: 125 * 1024 * 1024 };
  const save = vi.spyOn(admin, "updateWorkspace").mockResolvedValue(next);
  const replace = vi.fn();
  await renderInRouter(
    <AdminContext value={{ workspace, replace }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  const input = screen.getByRole("spinbutton", { name: "Maximum file size (MB)" });
  expect(input).toHaveProperty("value", "100");
  fireEvent.change(input, { target: { value: "125" } });
  fireEvent.click(screen.getByRole("button", { name: "Save upload limit" }));
  await waitFor(() => expect(save).toHaveBeenCalledWith({ uploadLimitBytes: 125 * 1024 * 1024 }));
  await waitFor(() => expect(replace).toHaveBeenCalledWith(next));
});

it("shows the limit to members without giving them an edit control", async () => {
  await renderInRouter(
    <AdminContext value={{ workspace: { ...workspace, canAdminister: false }, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  expect(screen.queryByRole("spinbutton", { name: "Maximum file size (MB)" })).toBeNull();
  expect(screen.getByText("Up to 100 MB per file.")).toBeTruthy();
});

it("saves a trimmed description and a vanity slug with an invite preview", async () => {
  const save = vi.spyOn(admin, "updateWorkspace").mockResolvedValue(workspace);
  await renderInRouter(
    <AdminContext value={{ workspace, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  fireEvent.change(screen.getByRole("textbox", { name: "Description" }), {
    target: { value: "  Our community  " },
  });
  fireEvent.click(screen.getByRole("button", { name: "Save description" }));
  await waitFor(() => expect(save).toHaveBeenCalledWith({ description: "Our community" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Vanity slug" }), {
    target: { value: "smart-data" },
  });
  expect(screen.getByRole("textbox", { name: "Vanity invite URL" })).toHaveProperty(
    "value",
    "https://chat.example/join/smart-data",
  );
  fireEvent.click(screen.getByRole("button", { name: "Save vanity slug" }));
  await waitFor(() => expect(save).toHaveBeenCalledWith({ vanitySlug: "smart-data" }));
});

it("validates reserved words, charset, boundaries and lengths before saving a slug", async () => {
  await renderInRouter(
    <AdminContext value={{ workspace, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  const input = screen.getByRole("textbox", { name: "Vanity slug" });

  for (const value of ["app", "api", "ab", "a".repeat(33), "UPPER", "a_b", "-abc", "abc-"]) {
    fireEvent.change(input, { target: { value } });
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByRole("button", { name: "Save vanity slug" })).toHaveProperty(
      "disabled",
      true,
    );
  }

  fireEvent.change(input, { target: { value: "" } });
  expect(screen.getByRole("button", { name: "Save vanity slug" })).toHaveProperty(
    "disabled",
    false,
  );
});

it("shows a member the workspace About text without editing controls", async () => {
  await renderInRouter(
    <AdminContext
      value={{
        workspace: { ...workspace, canAdminister: false, description: "R&D <plain text>" },
        replace: () => {},
      }}
    >
      <WorkspaceSection />
    </AdminContext>,
  );
  const about = screen.getByRole("region", { name: "About Smartfire" });
  expect(about.textContent).toContain("R&D <plain text>");
  expect(about.querySelector("plain")).toBeNull();
  expect(screen.queryByRole("textbox", { name: "Description" })).toBeNull();
  expect(screen.queryByRole("textbox", { name: "Vanity slug" })).toBeNull();
});

it("rejects HTML and oversized descriptions, but accepts 300 Unicode characters", async () => {
  await renderInRouter(
    <AdminContext value={{ workspace, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  const input = screen.getByRole("textbox", { name: "Description" });
  const button = screen.getByRole("button", { name: "Save description" });

  for (const value of ["<b>About</b>", "x".repeat(301), "bad\u0000text"]) {
    fireEvent.change(input, { target: { value } });
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(button).toHaveProperty("disabled", true);
  }

  fireEvent.change(input, { target: { value: "😀".repeat(300) } });
  expect(button).toHaveProperty("disabled", false);
});

it("copies a saved vanity invite and disables copying a changed slug", async () => {
  const copy = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { clipboard: { writeText: copy } });

  const saved = {
    ...workspace,
    vanitySlug: "smart-data",
    vanityUrl: "https://chat.example/join/smart-data",
  };

  await renderInRouter(
    <AdminContext value={{ workspace: saved, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Copy vanity invite" }));
  await waitFor(() => expect(copy).toHaveBeenCalledWith("https://chat.example/join/smart-data"));
  fireEvent.change(screen.getByRole("textbox", { name: "Vanity slug" }), {
    target: { value: "another-slug" },
  });
  expect(screen.getByRole("button", { name: "Copy vanity invite" })).toHaveProperty(
    "disabled",
    true,
  );
});

it("shows the empty About state to members", async () => {
  await renderInRouter(
    <AdminContext value={{ workspace: { ...workspace, canAdminister: false }, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  expect(screen.getByRole("region", { name: "About Smartfire" }).textContent).toContain(
    "No description yet.",
  );
});

it("points administrators to private invites, and members nowhere", async () => {
  const router = await renderInRouter(
    <AdminContext value={{ workspace, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );

  fireEvent.click(screen.getByRole("link", { name: "create a private invite" }));
  await waitFor(() => expect(router.pathname()).toBe("/admin/invites"));
  cleanup();

  await renderInRouter(
    <AdminContext value={{ workspace: { ...workspace, canAdminister: false }, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  expect(screen.queryByRole("link", { name: "create a private invite" })).toBeNull();
});

it("saves and clears the AFK voice policy with the five-minute default", async () => {
  const { store } = await import("../../store/store.ts");
  const { sidebarRowFixture } = await import("../../api/testing.ts");
  const voice = sidebarRowFixture(8, "AFK");
  const text = sidebarRowFixture(9, "Text");
  store.setState({
    sidebar: {
      ...store.getState().sidebar,
      rows: {
        8: { ...voice, room: { ...voice.room, kind: "voice" } },
        9: text,
      },
    },
  });
  const next = { ...workspace, afkPolicy: { roomId: 8, timeoutMinutes: 15 } };
  const save = vi.spyOn(admin, "updateWorkspace").mockResolvedValue(next);
  const replace = vi.fn();
  await renderInRouter(
    <AdminContext value={{ workspace, replace }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  const room = screen.getByRole("combobox", { name: "AFK voice room" });
  const timeout = screen.getByRole("combobox", { name: "Idle timeout" });
  expect(timeout).toHaveProperty("value", "5");
  expect(timeout).toHaveProperty("disabled", true);
  expect(screen.queryByRole("option", { name: "Text" })).toBeNull();
  fireEvent.change(room, { target: { value: "8" } });
  expect(timeout).toHaveProperty("disabled", false);
  expect([...timeout.querySelectorAll("option")].map((option) => option.value)).toEqual([
    "1",
    "5",
    "15",
    "30",
    "60",
  ]);
  fireEvent.change(timeout, { target: { value: "15" } });
  fireEvent.click(screen.getByRole("button", { name: "Save AFK policy" }));
  await waitFor(() =>
    expect(save).toHaveBeenCalledWith({ afkPolicy: { roomId: 8, timeoutMinutes: 15 } }),
  );
  await waitFor(() => expect(replace).toHaveBeenCalledWith(next));
  fireEvent.change(room, { target: { value: "" } });
  fireEvent.click(screen.getByRole("button", { name: "Save AFK policy" }));
  await waitFor(() =>
    expect(save).toHaveBeenCalledWith({ afkPolicy: { roomId: null, timeoutMinutes: 15 } }),
  );
});

it("keeps AFK settings read-only for members", async () => {
  await renderInRouter(
    <AdminContext value={{ workspace: { ...workspace, canAdminister: false }, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  expect(screen.queryByRole("combobox", { name: "AFK voice room" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Save AFK policy" })).toBeNull();
});

it("saves, validates, and clears agent guidelines for admins only", async () => {
  const next = { ...workspace, agentGuidelines: "Reply in thread." };
  const save = vi.spyOn(admin, "updateWorkspace").mockResolvedValue(next);
  const replace = vi.fn();
  await renderInRouter(
    <AdminContext value={{ workspace, replace }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  const input = screen.getByRole("textbox", { name: "Agent guidelines" });
  const button = screen.getByRole("button", { name: "Save guidelines" });

  fireEvent.change(input, { target: { value: "x".repeat(16_001) } });
  expect(input.getAttribute("aria-invalid")).toBe("true");
  expect(button).toHaveProperty("disabled", true);

  fireEvent.change(input, { target: { value: "bad\u0000text" } });
  expect(input.getAttribute("aria-invalid")).toBe("true");
  expect(button).toHaveProperty("disabled", true);

  fireEvent.change(input, { target: { value: "  Reply in thread.  " } });
  expect(button).toHaveProperty("disabled", false);
  fireEvent.click(button);
  await waitFor(() => expect(save).toHaveBeenCalledWith({ agentGuidelines: "Reply in thread." }));
  await waitFor(() => expect(replace).toHaveBeenCalledWith(next));

  fireEvent.change(input, { target: { value: "" } });
  fireEvent.click(button);
  await waitFor(() => expect(save).toHaveBeenCalledWith({ agentGuidelines: "" }));
  cleanup();

  await renderInRouter(
    <AdminContext value={{ workspace: { ...workspace, canAdminister: false }, replace: () => {} }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  expect(screen.queryByRole("textbox", { name: "Agent guidelines" })).toBeNull();
});

it("lets administrators restrict the default personal agent audience", async () => {
  const next: Workspace = { ...workspace, agentPingTrustDefault: "trusted" };
  const save = vi.spyOn(admin, "updateWorkspace").mockResolvedValue(next);
  const replace = vi.fn();
  await renderInRouter(
    <AdminContext value={{ workspace, replace }}>
      <WorkspaceSection />
    </AdminContext>,
  );
  fireEvent.click(screen.getByLabelText("Only trusted people can wake personal agents by default"));
  await waitFor(() => expect(save).toHaveBeenCalledWith({ agentPingTrustDefault: "trusted" }));
  await waitFor(() => expect(replace).toHaveBeenCalledWith(next));
});
