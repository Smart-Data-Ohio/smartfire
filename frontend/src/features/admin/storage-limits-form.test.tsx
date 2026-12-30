import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Workspace } from "../../gen/Workspace.ts";
import { admin } from "../../sync/admin.ts";
import { AdminContext } from "./admin-parts.tsx";
import { StorageLimitsForm } from "./storage-limits-form.tsx";

const MIB = 1024 * 1024;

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
  uploadLimitBytes: 100 * MIB,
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
  storageMaxFileBytes: 10 * MIB,
  storageQuotaBytes: 100 * MIB,
};

afterEach(() => {
  vi.restoreAllMocks();
});

it("saves both limits, entered in MiB, as bytes", async () => {
  const next = { ...workspace, storageMaxFileBytes: 2.5 * MIB, storageQuotaBytes: 0 };
  const save = vi.spyOn(admin, "updateWorkspace").mockResolvedValue(next);
  const replace = vi.fn();

  render(
    <AdminContext value={{ workspace, replace }}>
      <StorageLimitsForm workspace={workspace} />
    </AdminContext>,
  );

  const maxFile = screen.getByRole("spinbutton", { name: "Maximum file size (MiB)" });
  const quota = screen.getByRole("spinbutton", { name: "Storage per agent (MiB)" });

  expect(maxFile).toHaveProperty("value", "10");
  expect(quota).toHaveProperty("value", "100");

  fireEvent.change(maxFile, { target: { value: "2.5" } });
  fireEvent.change(quota, { target: { value: "0" } });
  fireEvent.click(screen.getByRole("button", { name: "Save storage limits" }));

  await waitFor(() =>
    expect(save).toHaveBeenCalledWith({ storageMaxFileBytes: 2.5 * MIB, storageQuotaBytes: 0 }),
  );
  await waitFor(() => expect(replace).toHaveBeenCalledWith(next));
});
