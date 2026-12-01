import type { Page } from "@playwright/test";
import {
  contrastRatio,
  oklchToRgb,
  parseOklch,
  type Rgb,
  relativeLuminance,
} from "../../src/lib/color.ts";
import { parseColour } from "../../src/lib/custom-palette.ts";
import { expect, openApp, PHONE_SMALL, test } from "./support.ts";

/** A custom property as set on <html>. */
const rootToken = (page: Page, name: string) =>
  page.evaluate((token) => document.documentElement.style.getPropertyValue(token), name);

function computedRgb(value: string): Rgb {
  const oklch = parseOklch(value);

  if (oklch !== null) return oklchToRgb(oklch);

  const parsed = parseColour(value);

  if (parsed !== null) return parsed.rgb;

  throw new Error(`unreadable computed colour: ${value}`);
}

/** WCAG 2 contrast ratio between two elements' computed foreground and background colours. */
async function computedContrast(
  page: Page,
  foregroundSelector: string,
  backgroundSelector: string,
): Promise<{ readonly fg: string; readonly bg: string; readonly ratio: number }> {
  const { fg, bg } = await page.evaluate(
    ([fgSel, bgSel]) => {
      const fgEl = document.querySelector(fgSel);
      const bgEl = document.querySelector(bgSel);

      if (fgEl === null || bgEl === null) throw new Error(`missing ${fgSel} or ${bgSel}`);

      return {
        fg: getComputedStyle(fgEl).color,
        bg: getComputedStyle(bgEl).backgroundColor,
      };
    },
    [foregroundSelector, backgroundSelector] as const,
  );

  return { fg, bg, ratio: contrastRatio(computedRgb(fg), computedRgb(bg)) };
}

test("an edited accent colour shows at once, saves per theme and survives reload", async ({
  page,
}) => {
  await openApp(page, "settings/appearance");
  const editor = page.getByRole("region", { name: "Custom palette" });
  const hex = editor.getByLabel("Accent hex value", { exact: true });
  const sample = editor.locator(".palette-preview-button");

  await hex.fill("#c2410c");
  // Live: on <html> for the active light theme before any save, leaving dark completely clean.
  await expect.poll(() => rootToken(page, "--accent-solid")).toBe("#c2410c");
  await expect(sample).toHaveCSS("background-color", "rgb(194, 65, 12)");
  await expect(editor.getByText("Unsaved changes")).toBeVisible();
  await expect(editor.getByText(/pairs? (is|are) below WCAG AA/)).toHaveCount(0);

  const saved = page.waitForResponse(
    (response) =>
      response.request().method() === "PATCH" && response.url().endsWith("/settings/appearance"),
  );

  await editor.getByRole("button", { name: "Save colours" }).click();
  const response = await saved;
  expect(response.ok()).toBe(true);
  expect(response.request().postDataJSON()).toMatchObject({
    appearancePreferences: { lightTokens: { "--accent-solid": "#c2410c" } },
  });
  await expect(editor.getByText("Unsaved changes")).toHaveCount(0);

  await page.reload();
  await expect.poll(() => rootToken(page, "--accent-solid")).toBe("#c2410c");
  await expect(
    page
      .getByRole("region", { name: "Custom palette" })
      .getByLabel("Accent hex value", { exact: true }),
  ).toHaveValue("#c2410c");

  // A colour too light for white labels is called out, and still saves.
  await page
    .getByRole("region", { name: "Custom palette" })
    .getByLabel("Accent hex value", { exact: true })
    .fill("#fde68a");
  await expect(page.getByText(/2 of 18 pairs are below WCAG AA/)).toBeVisible();
  await expect(
    page.getByRole("listitem").filter({ hasText: "Text on accent buttons" }),
  ).toContainText("Below 4.5:1");

  // Reset light clears only the light theme's custom colours.
  await page.getByRole("button", { name: "Reset light to Smartfire" }).click();
  await expect.poll(() => rootToken(page, "--accent-solid")).toBe("");

  const cleared = page.waitForResponse(
    (response) =>
      response.request().method() === "PATCH" && response.url().endsWith("/settings/appearance"),
  );

  await page.getByRole("button", { name: "Save colours" }).click();
  expect((await cleared).request().postDataJSON()).toMatchObject({
    appearancePreferences: { lightTokens: null },
  });
  await page.reload();
  await expect(page.getByRole("region", { name: "Custom palette" })).toBeVisible();
  expect(await rootToken(page, "--accent-solid")).toBe("");
});

test("the palette editor stacks with finger-sized controls on a phone", async ({ page }) => {
  await page.setViewportSize(PHONE_SMALL);
  await openApp(page, "settings/appearance");
  const editor = page.getByRole("region", { name: "Custom palette" });
  const swatch = editor.getByLabel("Accent", { exact: true });

  await swatch.scrollIntoViewIfNeeded();
  const box = await swatch.boundingBox();
  expect(box?.width).toBeGreaterThanOrEqual(44);
  expect(box?.height).toBeGreaterThanOrEqual(44);

  const reset = await editor
    .getByRole("button", { name: "Reset Accent to the preset" })
    .boundingBox();

  expect(reset?.height).toBeGreaterThanOrEqual(44);

  const width = await page.evaluate(() => document.documentElement.scrollWidth);
  expect(width).toBeLessThanOrEqual(PHONE_SMALL.width);
});

test("contrast reads the colours the page computes, workspace CSS included, for the edited theme", async ({
  page,
}) => {
  await openApp(page, "settings/profile");
  // Workspace custom CSS, unlayered after the stylesheets: a black messages pane.
  await page.addStyleTag({ content: ":root { --bg-pane: #000000; }" });
  await page.getByRole("link", { name: "Appearance" }).click();
  const editor = page.getByRole("region", { name: "Custom palette" });

  await expect(editor.getByLabel("Messages hex value", { exact: true })).toHaveValue("#000000");
  await expect(editor.getByLabel("Accent hex value", { exact: true })).toHaveValue("#3b5bd4");

  await editor.getByLabel("Primary text hex value", { exact: true }).fill("#000000");
  await expect(
    editor.getByRole("listitem").filter({ hasText: "Primary text on messages" }),
  ).toContainText("1.0:1");
  // Light edits do not fail dark sidebar contrast; switching to Dark shows dark's own contrast.
  await expect(
    editor.getByRole("listitem").filter({ hasText: "Primary text on sidebar" }),
  ).toContainText("Meets 4.5:1");
});

test("mobile Settings cards stay legible in both light and dark mode with a light custom palette", async ({
  page,
}) => {
  await page.setViewportSize(PHONE_SMALL);
  await openApp(page, "settings/appearance", "light");

  // Save the exact ChronarPay light custom palette on Ocean (in legacy flat `tokens` format too).
  const saved = await page.evaluate(async () => {
    const csrf = document.querySelector<HTMLMetaElement>('meta[name="csrf-token"]')?.content ?? "";

    const response = await fetch("/api/v1/settings/appearance", {
      method: "PATCH",
      headers: { "content-type": "application/json", "x-csrf-token": csrf },
      body: JSON.stringify({
        theme: "system",
        textSize: null,
        timeZone: null,
        appearancePreferences: {
          version: 1,
          palette: "ocean",
          tokens: {
            "--bg-app": "#eef1f5",
            "--bg-sidebar": "#eef1f5",
            "--bg-pane": "#ffffff",
            "--bg-selected": "#e8eaff",
            "--text": "#0d0d12",
            "--text-muted": "#596273",
            "--accent-solid": "#4353ff",
            "--accent": "#3442d9",
            "--border": "#d5dae2",
          },
        },
      }),
    });

    return response.ok;
  });

  expect(saved).toBe(true);

  // Dark-mode phone: Ocean dark renders cleanly with no dark-on-dark Settings cards.
  await openApp(page, "settings", "dark");
  await expect(page.locator(".settings-nav ul").first()).toBeVisible();
  const darkCard = await computedContrast(page, ".settings-nav-link", ".settings-nav ul");
  expect(
    darkCard.ratio,
    `dark mobile card ${darkCard.fg} on ${darkCard.bg}`,
  ).toBeGreaterThanOrEqual(4.5);

  // Light-mode phone: ChronarPay light + derived sunken card stays legible too.
  await openApp(page, "settings", "light");
  await expect(page.locator(".settings-nav ul").first()).toBeVisible();
  const lightCard = await computedContrast(page, ".settings-nav-link", ".settings-nav ul");
  expect(
    lightCard.ratio,
    `light mobile card ${lightCard.fg} on ${lightCard.bg}`,
  ).toBeGreaterThanOrEqual(4.5);
});

test("palette preview and base colours switch to true dark/light in both dev and production builds", async ({
  page,
}) => {
  await openApp(page, "settings/appearance", "light");
  const editor = page.getByRole("region", { name: "Custom palette" });

  await editor.getByRole("tab", { name: "Dark" }).click();

  const darkPreview = await computedContrast(
    page,
    ".palette-preview-message",
    ".palette-preview-pane",
  );

  const darkPaneLum = relativeLuminance(computedRgb(darkPreview.bg));

  expect(darkPaneLum, `dark preview pane ${darkPreview.bg}`).toBeLessThan(0.1);
  expect(
    darkPreview.ratio,
    `dark preview text ${darkPreview.fg} on ${darkPreview.bg}`,
  ).toBeGreaterThanOrEqual(4.5);

  const darkPaneHex = await editor.getByLabel("Messages hex value", { exact: true }).inputValue();
  const darkHexRgb = parseColour(darkPaneHex)?.rgb;

  expect(darkHexRgb).toBeDefined();

  if (darkHexRgb !== undefined) {
    expect(relativeLuminance(darkHexRgb), `dark Messages base ${darkPaneHex}`).toBeLessThan(0.1);
  }

  // And the reverse: editing Light while the page is in Dark mode renders a real light preview.
  await openApp(page, "settings/appearance", "dark");
  const darkPageEditor = page.getByRole("region", { name: "Custom palette" });

  await darkPageEditor.getByRole("tab", { name: "Light" }).click();

  const lightPreview = await computedContrast(
    page,
    ".palette-preview-message",
    ".palette-preview-pane",
  );

  const lightPaneLum = relativeLuminance(computedRgb(lightPreview.bg));

  expect(lightPaneLum, `light preview pane ${lightPreview.bg}`).toBeGreaterThan(0.8);
  expect(
    lightPreview.ratio,
    `light preview text ${lightPreview.fg} on ${lightPreview.bg}`,
  ).toBeGreaterThanOrEqual(4.5);
  await expect(darkPageEditor.getByLabel("Messages hex value", { exact: true })).toHaveValue(
    "#ffffff",
  );
});

test("dark preview carries an opaque dark backing surface under transparent app and pane tokens on a light page", async ({
  page,
}) => {
  await openApp(page, "settings/appearance", "light");

  const saved = await page.evaluate(async () => {
    const csrf = document.querySelector<HTMLMetaElement>('meta[name="csrf-token"]')?.content ?? "";

    const response = await fetch("/api/v1/settings/appearance", {
      method: "PATCH",
      headers: { "content-type": "application/json", "x-csrf-token": csrf },
      body: JSON.stringify({
        theme: "light",
        textSize: null,
        timeZone: null,
        appearancePreferences: {
          version: 1,
          palette: "smartfire",
          darkTokens: {
            "--bg-app": "#0000",
            "--bg-pane": "#0000",
            "--text": "#ffffff",
          },
        },
      }),
    });

    return response.ok;
  });

  expect(saved).toBe(true);
  await openApp(page, "settings/appearance", "light");

  const editor = page.getByRole("region", { name: "Custom palette" });

  await editor.getByRole("tab", { name: "Dark" }).click();

  const backing = await page.evaluate(() => {
    const figure = document.querySelector(".palette-preview");

    if (figure === null) throw new Error("missing .palette-preview");

    return getComputedStyle(figure).backgroundColor;
  });

  const parsedBacking = parseColour(backing);

  expect(parsedBacking?.alpha, `dark preview backing alpha ${backing}`).toBe(1);
  expect(relativeLuminance(computedRgb(backing)), `dark preview backing ${backing}`).toBeLessThan(
    0.05,
  );
});
