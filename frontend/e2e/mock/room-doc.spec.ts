import type { Page } from "@playwright/test";
import { expect, openHeaderTool, ROOM_IDS, test, USER_IDS } from "./support.ts";

const GENERAL = ROOM_IDS.general;

async function openRoom(page: Page): Promise<void> {
  await page.emulateMedia({ colorScheme: "light", reducedMotion: "reduce" });
  await page.goto(`/app/r/${GENERAL}`);
  await page.getByRole("main").waitFor();
}

function pane(page: Page) {
  return page.locator("aside.right-pane");
}

test("creates, edits, receives live sync updates, resolves conflicts, and restores history in the Doc pane", async ({
  page,
}) => {
  await openRoom(page);
  await openHeaderTool(page, /^Doc$/);

  await expect(pane(page).getByRole("heading", { name: "Doc" })).toBeVisible();
  await expect(pane(page).getByText("No doc yet.")).toBeVisible();

  // Create v1.
  await pane(page).getByRole("button", { name: "Create doc" }).click();
  const editor = pane(page).getByRole("textbox", { name: "Channel doc" });

  await editor.fill("# Launch Plan\n\n- Cut release branch");
  await pane(page).getByRole("button", { name: "Save" }).click();

  await expect(pane(page).getByRole("heading", { name: "Launch Plan" })).toBeVisible();
  await expect(pane(page).getByText("v1", { exact: true })).toBeVisible();

  // Live update from another member refreshes View mode immediately.
  const remoteV2 = await page.request.post("/__mock/room-doc", {
    data: {
      roomId: GENERAL,
      userId: USER_IDS.priya,
      body: "# Launch Plan\n\n- Cut release branch\n- Verify staging",
    },
  });

  expect(remoteV2.ok()).toBe(true);
  await expect(pane(page).getByText("Verify staging")).toBeVisible();
  await expect(pane(page).getByText("v2", { exact: true })).toBeVisible();

  // Enter Edit mode; concurrent edit from Priya does not overwrite draft and causes 409 conflict on Save.
  await pane(page).getByRole("button", { name: "Edit" }).click();
  await editor.fill("# Launch Plan\n\nMy local edits");

  const remoteV3 = await page.request.post("/__mock/room-doc", {
    data: {
      roomId: GENERAL,
      userId: USER_IDS.priya,
      body: "# Launch Plan\n\nPriya's v3 update",
    },
  });

  expect(remoteV3.ok()).toBe(true);
  await expect(pane(page).getByText("Updated to v3 by Priya Raman")).toBeVisible();
  await expect(editor).toHaveValue("# Launch Plan\n\nMy local edits");

  // Save against stale v2 triggers 409 DocConflict, keeping draft intact.
  await pane(page).getByRole("button", { name: "Save" }).click();
  await expect(pane(page).getByRole("button", { name: "Load latest" })).toBeVisible();
  await expect(editor).toHaveValue("# Launch Plan\n\nMy local edits");

  // Inspect latest, merge, and save onto v3 -> v4.
  await pane(page).getByRole("button", { name: "View latest" }).click();
  await expect(pane(page).getByText("Priya's v3 update")).toBeVisible();
  await editor.fill("# Launch Plan\n\nMerged v4");
  await pane(page).getByRole("button", { name: "Save onto v3" }).click();

  await expect(pane(page).getByText("Merged v4")).toBeVisible();
  await expect(pane(page).getByText("v4", { exact: true })).toBeVisible();

  // Open History, preview v1, restore into editor onto current v4 -> v5.
  await pane(page).getByRole("button", { name: "History" }).click();
  await expect(pane(page).getByRole("heading", { name: "Doc history" })).toBeVisible();
  await pane(page).getByRole("button", { name: /v1/ }).click();
  await expect(pane(page).getByText("Cut release branch")).toBeVisible();

  await pane(page).getByRole("button", { name: "Restore in editor" }).click();
  await expect(editor).toHaveValue("# Launch Plan\n\n- Cut release branch");
  await pane(page).getByRole("button", { name: "Save" }).click();

  await expect(pane(page).getByText("v5", { exact: true })).toBeVisible();
  await expect(pane(page).getByText("Cut release branch")).toBeVisible();
});
