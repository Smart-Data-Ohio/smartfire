import type { Page } from "@playwright/test";
import { AGENT_IDS } from "../../mock/s4/agents.ts";
import {
  expect,
  openApp,
  PHONE,
  postMessage,
  ROOM_IDS,
  shot,
  test,
  THEMES,
  USER_IDS,
} from "./support.ts";

const ENGINEERING = ROOM_IDS.engineering;

const EMBER = AGENT_IDS.ember;

const ROOT = `/api/v1/storage/${EMBER}`;

const CHART = `![Weekly signups](${ROOT}/charts/weekly-signups.png)`;

const REPORT = `[Signups report](${ROOT}/reports/weekly-signups.md)`;

const pane = (page: Page) => page.locator("aside.right-pane");

const crumbs = (page: Page) => page.getByRole("navigation", { name: "Folder" });

async function openRoomWithFiles(page: Page, theme: "light" | "dark" = "light") {
  await postMessage(page.request, {
    roomId: ENGINEERING,
    userId: USER_IDS.ember,
    markdown: `Here's this week's chart, and the ${REPORT}.\n\n${CHART}`,
  });
  await openApp(page, `r/${ENGINEERING}`, theme);
}

for (const theme of THEMES) {
  test(`a stored image and link in a message open beside it, in ${theme}`, async ({ page }) => {
    await openRoomWithFiles(page, theme);

    const image = page.getByRole("button", { name: "Weekly signups" });

    await expect(image).toBeVisible();
    // It loaded, and it fits the message.
    await expect
      .poll(() => image.evaluate((node) => node instanceof HTMLImageElement && node.naturalWidth))
      .toBe(800);
    await image.click();

    await expect(pane(page).getByRole("heading", { name: "Storage" })).toBeVisible();
    await expect(pane(page).getByRole("img", { name: "weekly-signups.png" })).toBeVisible();
    await expect(crumbs(page)).toContainText("Ember");
    await shot(page, "storage-image", theme);

    await page.getByRole("link", { name: "Signups report" }).click();
    await expect(pane(page).getByRole("heading", { name: "Weekly signups" })).toBeVisible();
    await expect(page).toHaveURL(new RegExp(`/app/r/${ENGINEERING}$`));
    await shot(page, "storage-markdown", theme);

    // The report links to the numbers behind it.
    await pane(page).getByRole("link", { name: "signups.csv" }).click();
    await expect(pane(page).getByRole("columnheader", { name: "Signups" })).toBeVisible();
    await expect(pane(page).getByRole("cell", { name: "Dec 21, 2026" })).toBeVisible();
    await shot(page, "storage-table", theme);

    await page.keyboard.press("Escape");
    await expect(pane(page)).toHaveCount(0);
  });

  test(`browsing, previewing and deleting in ${theme}`, async ({ page }) => {
    await openApp(page, `agents/${EMBER}`, theme);
    await page.getByRole("button", { name: "Storage" }).click();

    const dialog = page.getByRole("dialog", { name: "Storage" });

    await expect(dialog.getByRole("meter", { name: "Storage used" })).toBeVisible();
    await expect(dialog.getByRole("list", { name: "Files" }).getByRole("listitem")).toHaveCount(4);
    await shot(page, "storage-folder", theme);

    await dialog.getByRole("button", { name: /^dashboard\.html/ }).click();

    // The page renders, its script doesn't run, and nothing in it reaches the app.
    const frame = dialog.locator('iframe[sandbox=""]');

    await expect(frame.contentFrame().getByRole("heading", { name: "412 signups" })).toBeVisible();
    await shot(page, "storage-html", theme);
    await dialog.getByRole("tab", { name: "Source" }).click();
    await expect(dialog.getByText("Scripts ran")).toBeVisible();
    await expect(frame).toHaveCount(0);

    await crumbs(page).getByRole("button", { name: "Ember" }).click();
    await dialog.getByRole("button", { name: /^settings\.json/ }).click();
    await expect(dialog.getByRole("button", { name: /Copy/ })).toBeVisible();
    await expect(dialog.getByText('"weekly-signups"')).toBeVisible();
    await shot(page, "storage-code", theme);

    await crumbs(page).getByRole("button", { name: "Ember" }).click();
    await dialog.getByRole("button", { name: /^reports/ }).click();
    await dialog.getByRole("button", { name: /^archive\.bin/ }).click();

    const downloading = page.waitForEvent("download");

    await dialog.locator(".storage-binary").getByRole("button", { name: "Download" }).click();
    expect((await downloading).suggestedFilename()).toBe("archive.bin");

    await dialog.getByRole("button", { name: "Delete" }).click();
    await page
      .getByRole("alertdialog", { name: "Delete archive.bin?" })
      .getByRole("button", { name: "Delete" })
      .click();
    // Back in its folder, without it.
    await expect(dialog.getByRole("list", { name: "Files" }).getByRole("listitem")).toHaveCount(2);

    // The whole folder.
    await dialog.getByRole("button", { name: "Delete", exact: true }).click();
    await page
      .getByRole("alertdialog", { name: "Delete reports?" })
      .getByRole("button", { name: "Delete" })
      .click();
    await expect(dialog.getByRole("list", { name: "Files" }).getByRole("listitem")).toHaveCount(3);
  });
}

test("uploading from a folder, and a file over the limit is refused", async ({ page }) => {
  await openApp(page, `agents/${EMBER}`);
  await page.getByRole("button", { name: "Storage" }).click();

  const dialog = page.getByRole("dialog", { name: "Storage" });

  await dialog.getByRole("button", { name: /^charts/ }).click();
  await dialog
    .getByLabel("Upload files")
    .setInputFiles({ name: "Q4 plan.txt", mimeType: "text/plain", buffer: Buffer.from("Ship it") });
  await dialog.getByRole("button", { name: /^Q4 plan\.txt/ }).click();
  await expect(dialog.getByText("Ship it")).toBeVisible();

  await crumbs(page).getByRole("button", { name: "charts" }).click();
  await dialog.getByLabel("Upload files").setInputFiles({
    name: "huge.bin",
    mimeType: "application/octet-stream",
    buffer: Buffer.alloc(10 * 1024 * 1024 + 1),
  });
  await expect(page.getByText("Couldn't upload huge.bin")).toBeVisible();
});

test("storage opened over the doc leaves its draft alone", async ({ page }) => {
  await openRoomWithFiles(page);
  await page.locator(".room-header").getByRole("button", { name: "Doc", exact: true }).click();
  await pane(page).getByRole("button", { name: "Create doc" }).click();

  const editor = pane(page).getByRole("textbox", { name: "Channel doc" });

  await editor.fill("Half a thought");
  await page.getByRole("button", { name: "Weekly signups" }).click();
  await expect(pane(page).getByRole("img", { name: "weekly-signups.png" })).toBeVisible();
  await expect(editor).toBeHidden();

  await page.keyboard.press("Escape");
  await expect(pane(page).getByRole("img", { name: "weekly-signups.png" })).toHaveCount(0);
  await expect(editor).toHaveValue("Half a thought");
});

test("an agent's card opens its folder in the pane", async ({ page }) => {
  await openRoomWithFiles(page);

  const card = page.getByRole("dialog", { name: "Ember" });

  // The room may still be settling at its newest message, which moves the name off the pointer.
  await expect(async () => {
    await page.mouse.move(0, 0);
    await page.getByRole("link", { name: "Ember", exact: true }).last().hover();
    await expect(card).toBeVisible({ timeout: 1000 });
  }).toPass();
  await shot(page, "storage-card", "light");

  await card.getByRole("button", { name: "Storage" }).click();
  await expect(card).toHaveCount(0);
  await expect(pane(page).getByRole("button", { name: /^charts/ })).toBeVisible();
});

test("a phone shows a stored file full screen, and Back returns to the room", async ({ page }) => {
  await page.setViewportSize(PHONE);
  await openRoomWithFiles(page);
  await page.getByRole("button", { name: "Weekly signups" }).click();
  await expect(pane(page).getByRole("img", { name: "weekly-signups.png" })).toBeVisible();
  await shot(page, "storage-image", "light");
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(PHONE.width);

  await pane(page).getByRole("button", { name: "Back" }).first().click();
  await expect(pane(page)).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Signups report" })).toBeVisible();
});

test("an administrator sets the storage limits, and the change is audited", async ({ page }) => {
  await openApp(page, "admin");

  const quota = page.getByRole("spinbutton", { name: "Storage per agent (MiB)" });

  await expect(quota).toHaveValue("100");
  await quota.fill("250");
  await page.getByRole("button", { name: "Save storage limits" }).click();
  await expect(page.getByText("Storage limits saved")).toBeVisible();
  await shot(page, "storage-limits", "light");

  const listed = await page.request.get(ROOT);

  expect(await listed.json()).toMatchObject({ quotaBytes: 250 * 1024 * 1024 });

  await page.getByRole("link", { name: "Audit log" }).click();
  await expect(
    page.getByRole("cell", { name: "storage_quota_bytes: 104857600 → 262144000" }),
  ).toBeVisible();
});
