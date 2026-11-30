import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { applyAccountAppearance } from "../../lib/appearance.ts";
import type { CustomTokensPatch } from "../../lib/custom-palette.ts";
import { PaletteEditor } from "./palette-editor.tsx";

const accent = () => document.documentElement.style.getPropertyValue("--accent-solid");

beforeEach(() => {
  vi.stubGlobal("matchMedia", (media: string) =>
    Object.assign(new EventTarget(), { media, matches: false, onchange: null }),
  );
  applyAccountAppearance({ theme: "system", textSize: "default", appearancePreferences: null });
});

afterEach(() => {
  cleanup();
  applyAccountAppearance({ theme: "system", textSize: "default", appearancePreferences: null });
  vi.unstubAllGlobals();
  document.documentElement.removeAttribute("style");
});

it("keeps a hex as typed and saves the whole colour under lightTokens without affecting dark", async () => {
  const user = userEvent.setup();
  const saved: CustomTokensPatch[] = [];

  render(
    <PaletteEditor
      disabled={false}
      onSave={async (patch) => {
        saved.push(patch);
      }}
    />,
  );

  const hex = screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(hex);
  await user.type(hex, "#123");
  expect(hex).toHaveProperty("value", "#123");
  await user.type(hex, "456");
  expect(hex).toHaveProperty("value", "#123456");
  expect(accent()).toMatch(/^light-dark\(#123456, oklch\(/);

  await user.click(screen.getByRole("button", { name: "Save colours" }));
  expect(saved).toEqual([{ lightTokens: { "--accent-solid": "#123456" } }]);
});

it("edits light and dark themes independently and switches the preview scheme", async () => {
  const user = userEvent.setup();
  const saved: CustomTokensPatch[] = [];

  render(
    <PaletteEditor
      disabled={false}
      onSave={async (patch) => {
        saved.push(patch);
      }}
    />,
  );

  const preview = () => document.querySelector(".palette-preview");

  expect(preview()?.getAttribute("data-scheme")).toBe("light");

  const lightAccent = screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(lightAccent);
  await user.type(lightAccent, "#4353ff");

  await user.click(screen.getByRole("tab", { name: "Dark" }));
  expect(preview()?.getAttribute("data-scheme")).toBe("dark");
  expect(screen.getByText(/Editing dark colours while Smartfire is in light mode/)).toBeTruthy();

  const darkAccent = screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(darkAccent);
  await user.type(darkAccent, "#7c8aff");
  expect(accent()).toBe("light-dark(#4353ff, #7c8aff)");

  // Resetting dark leaves light edits intact.
  await user.click(screen.getByRole("button", { name: "Reset dark to Smartfire" }));
  expect(accent()).toMatch(/^light-dark\(#4353ff, oklch\(/);

  await user.click(screen.getByRole("button", { name: "Save colours" }));
  expect(saved).toEqual([{ lightTokens: { "--accent-solid": "#4353ff" } }]);
});

it("lets a person explicitly pin a hex equal to the preset default without dirtying on tab focus", async () => {
  const user = userEvent.setup();
  const saved: CustomTokensPatch[] = [];

  render(
    <PaletteEditor
      disabled={false}
      onSave={async (patch) => {
        saved.push(patch);
      }}
    />,
  );

  const raised = screen.getByRole("textbox", { name: "Menus and cards hex value" });

  // Focusing and leaving without editing keeps it uncustomised.
  await user.click(raised);
  await user.tab();
  expect(screen.getByRole("button", { name: "Save colours" })).toHaveProperty("disabled", true);

  // Explicitly typing #ffffff marks Menus and cards as custom and saves it.
  await user.clear(raised);
  await user.type(raised, "#ffffff{Enter}");
  expect(screen.getByRole("button", { name: "Save colours" })).toHaveProperty("disabled", false);
  await user.click(screen.getByRole("button", { name: "Save colours" }));
  expect(saved).toEqual([{ lightTokens: { "--bg-raised": "#ffffff" } }]);
});

it("migrates legacy flat tokens to lightTokens and clears tokens on save", async () => {
  const user = userEvent.setup();
  const saved: CustomTokensPatch[] = [];

  applyAccountAppearance({
    theme: "system",
    textSize: "default",
    appearancePreferences: {
      version: 1,
      palette: "ocean",
      tokens: { "--bg-pane": "#ffffff", "--text": "#0d0d12" },
    },
  });

  render(
    <PaletteEditor
      disabled={false}
      onSave={async (patch) => {
        saved.push(patch);
      }}
    />,
  );

  const hex = screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(hex);
  await user.type(hex, "#4353ff");
  await user.click(screen.getByRole("button", { name: "Save colours" }));
  expect(saved).toEqual([
    {
      tokens: null,
      lightTokens: {
        "--accent-solid": "#4353ff",
        "--bg-pane": "#ffffff",
        "--text": "#0d0d12",
      },
      darkTokens: null,
    },
  ]);
});

it("marks an incomplete hex invalid on blur and keeps the last good colour", async () => {
  const user = userEvent.setup();

  render(<PaletteEditor disabled={false} onSave={async () => undefined} />);

  const hex = screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(hex);
  await user.type(hex, "#12345");
  await user.tab();
  expect(hex.getAttribute("aria-invalid")).toBe("true");
  expect(screen.getByRole("alert").textContent).toMatch(/hex colour/);
  expect(accent()).toBe("");

  // Enter accepts a short hex, expanded.
  await user.clear(hex);
  await user.type(hex, "#abc{Enter}");
  expect(hex).toHaveProperty("value", "#aabbcc");
  expect(accent()).toMatch(/^light-dark\(#aabbcc, oklch\(/);
});

it("ignores a save from an earlier editor that finishes after the page was reopened", async () => {
  const user = userEvent.setup();
  let finish: () => void = () => undefined;

  const first = render(
    <PaletteEditor
      disabled={false}
      onSave={() =>
        new Promise<void>((resolve) => {
          finish = resolve;
        })
      }
    />,
  );

  const hex = () => screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(hex());
  await user.type(hex(), "#111111");
  await user.click(screen.getByRole("button", { name: "Save colours" }));
  first.unmount();

  render(<PaletteEditor disabled={false} onSave={async () => undefined} />);
  await user.clear(hex());
  await user.type(hex(), "#222222");
  expect(accent()).toMatch(/^light-dark\(#222222, oklch\(/);

  await act(async () => finish());
  expect(accent()).toMatch(/^light-dark\(#222222, oklch\(/);
});
