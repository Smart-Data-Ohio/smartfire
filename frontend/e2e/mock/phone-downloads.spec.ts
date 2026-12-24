import type { Page } from "@playwright/test";
import { gradientPng } from "./png.ts";
import { expect, openApp, PHONE_TOUCH, ROOM_IDS, test } from "./support.ts";

declare global {
  interface Window {
    __sharedFiles?: { name: string; type: string; bytes: number[] }[];
  }
}

test.use(PHONE_TOUCH);

/** What WebKit adds in an app opened from the Home Screen; Chromium has neither. */
async function fromHomeScreen(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const shared: NonNullable<Window["__sharedFiles"]> = [];

    window.__sharedFiles = shared;
    Object.defineProperty(navigator, "standalone", { value: true });
    Object.defineProperty(navigator, "canShare", { value: () => true });
    Object.defineProperty(navigator, "share", {
      value: async ({ files = [] }: ShareData) => {
        for (const file of files) {
          const bytes = [...new Uint8Array(await file.arrayBuffer())];

          shared.push({ name: file.name, type: file.type, bytes });
        }
      },
    });
  });
}

const sharedFiles = (page: Page) => page.evaluate(() => window.__sharedFiles ?? []);

test("a Home Screen app hands a file and a picture to the share sheet, and stays where it is", async ({
  page,
}) => {
  await fromHomeScreen(page);
  await openApp(page, `r/${ROOM_IDS.general}`);

  let downloads = 0;

  page.on("download", () => {
    downloads += 1;
  });

  const notes = { name: "notes.md", mimeType: "text/markdown", buffer: Buffer.from("# Notes\n") };

  const chart = {
    name: "chart.png",
    mimeType: "image/png",
    buffer: gradientPng(64, 40, [0, 0, 0], [255, 255, 255]),
  };

  for (const file of [notes, chart]) {
    await page.locator('.composer input[type="file"]').setInputFiles([file]);
    await expect(page.locator('.tray-chip[data-phase="done"]')).toHaveCount(1);
    await page.getByRole("button", { name: "Send message" }).click();
  }

  const address = page.url();

  await page.getByRole("button", { name: "Download notes.md" }).tap();
  await expect.poll(() => sharedFiles(page)).toHaveLength(1);

  // Its name would open a view that stays white: the file is no page.
  await page.getByRole("link", { name: "notes.md" }).tap();
  await expect.poll(() => sharedFiles(page)).toHaveLength(2);

  await page.getByRole("button", { name: "Open chart.png", exact: true }).tap();
  await page
    .getByRole("dialog", { name: "chart.png" })
    .getByRole("button", { name: "Download", exact: true })
    .tap();
  await expect.poll(() => sharedFiles(page)).toHaveLength(3);

  expect(await sharedFiles(page)).toEqual([
    { name: "notes.md", type: "text/markdown", bytes: [...notes.buffer] },
    { name: "notes.md", type: "text/markdown", bytes: [...notes.buffer] },
    { name: "chart.png", type: "image/png", bytes: [...chart.buffer] },
  ]);
  expect(downloads).toBe(0);
  expect(page.context().pages()).toHaveLength(1);
  expect(page.url()).toBe(address);
});
