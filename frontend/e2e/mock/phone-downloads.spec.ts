import type { Page } from "@playwright/test";
import { gradientPng } from "./png.ts";
import { expect, openApp, PHONE_TOUCH, ROOM_IDS, test } from "./support.ts";

declare global {
  interface Window {
    __sharedFiles?: { name: string; type: string; bytes: number[] }[];
    /** How many calls to `share` fail as if the tap no longer counted. */
    __lateTaps?: number;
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
        if ((window.__lateTaps ?? 0) > 0) {
          window.__lateTaps = (window.__lateTaps ?? 0) - 1;
          throw new DOMException("Too late", "NotAllowedError");
        }

        for (const file of files) {
          const bytes = [...new Uint8Array(await file.arrayBuffer())];

          shared.push({ name: file.name, type: file.type, bytes });
        }
      },
    });
  });
}

const sharedFiles = (page: Page) => page.evaluate(() => window.__sharedFiles ?? []);

const chart = {
  name: "chart.png",
  mimeType: "image/png",
  buffer: gradientPng(64, 40, [0, 0, 0], [255, 255, 255]),
};

async function sendFile(page: Page, file: typeof chart): Promise<void> {
  await page.locator('.composer input[type="file"]').setInputFiles([file]);
  await expect(page.locator('.tray-chip[data-phase="done"]')).toHaveCount(1);
  await page.getByRole("button", { name: "Send message" }).click();
}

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

  await sendFile(page, notes);
  await sendFile(page, chart);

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

test("a picture that arrives after the tap stopped counting waits for a tap over the viewer", async ({
  page,
}) => {
  await fromHomeScreen(page);
  await openApp(page, `r/${ROOM_IDS.general}`);
  await sendFile(page, chart);
  await page.evaluate(() => {
    window.__lateTaps = 1;
  });

  const viewer = page.getByRole("dialog", { name: "chart.png" });

  await page.getByRole("button", { name: "Open chart.png", exact: true }).tap();
  await viewer.getByRole("button", { name: "Download", exact: true }).tap();

  const ready = page.getByRole("status").filter({ hasText: "chart.png is ready" });

  await ready.getByRole("button", { name: "Save" }).tap();
  await expect.poll(() => sharedFiles(page)).toHaveLength(1);
  await expect(ready).toHaveCount(0);
  await expect(viewer).toBeVisible();

  // Left waiting, it outlives the viewer.
  await page.evaluate(() => {
    window.__lateTaps = 1;
  });
  await viewer.getByRole("button", { name: "Download", exact: true }).tap();
  await expect(ready).toBeVisible();
  await viewer.getByRole("button", { name: "Close" }).tap();
  await expect(viewer).toHaveCount(0);
  await ready.getByRole("button", { name: "Save" }).tap();
  await expect.poll(() => sharedFiles(page)).toHaveLength(2);
});
