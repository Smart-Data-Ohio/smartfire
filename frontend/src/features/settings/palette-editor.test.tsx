import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  applyAccountAppearance,
  setThemeOverride,
  showAccountPreferences,
} from "../../lib/appearance.ts";
import type { CustomTokensPatch } from "../../lib/custom-palette.ts";
import { applyWorkspaceStyles } from "../../lib/workspace-styles.ts";
import { saveAccountPersonalAppearance, settings } from "../../sync/settings.ts";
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
  expect(accent()).toBe("#123456");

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

  const preview = () => document.querySelector<HTMLElement>(".palette-preview");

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
  // Light page stays on light's accent while the dark preview shows dark's accent directly.
  expect(accent()).toBe("#4353ff");
  expect(preview()?.style.getPropertyValue("--accent-solid")).toBe("#7c8aff");

  // Resetting dark leaves light edits intact.
  await user.click(screen.getByRole("button", { name: "Reset dark to Smartfire" }));
  expect(accent()).toBe("#4353ff");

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

it("sends only the edited theme when migrating off legacy flat tokens so the server migrates atomically", async () => {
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
      lightTokens: {
        "--accent-solid": "#4353ff",
        "--bg-pane": "#ffffff",
        "--text": "#0d0d12",
      },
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
  expect(accent()).toBe("#aabbcc");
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
  expect(accent()).toBe("#222222");

  await act(async () => finish());
  expect(accent()).toBe("#222222");
});

it("preserves dark colours saved from another device while saving a light-only edit", async () => {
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
  await user.type(hex, "#4353ff");

  // Another device saves dark colours while this editor has unsaved light edits.
  act(() => {
    applyAccountAppearance({
      theme: "system",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        darkTokens: { "--bg-pane": "#10141c" },
      },
    });
  });

  await user.click(screen.getByRole("button", { name: "Save colours" }));
  expect(saved).toEqual([{ lightTokens: { "--accent-solid": "#4353ff" } }]);

  // Untouched dark tab reflects the incoming account update.
  await user.click(screen.getByRole("tab", { name: "Dark" }));
  expect(screen.getByRole("textbox", { name: "Messages hex value" })).toHaveProperty(
    "value",
    "#10141c",
  );
});

it("drops a theme draft on reset so a later remote edit is never deleted by saving the other theme", async () => {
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

  const accentInput = () => screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(accentInput());
  await user.type(accentInput(), "#4353ff");
  await user.click(screen.getByRole("button", { name: "Reset light to Smartfire" }));
  expect(screen.getByRole("button", { name: "Save colours" })).toHaveProperty("disabled", true);

  // Another device now saves a light accent colour.
  act(() => {
    applyAccountAppearance({
      theme: "system",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        lightTokens: { "--accent-solid": "#11aa22" },
      },
    });
  });

  // Editing and saving Dark must send ONLY darkTokens, never lightTokens: null.
  await user.click(screen.getByRole("tab", { name: "Dark" }));
  await user.clear(accentInput());
  await user.type(accentInput(), "#7c8aff");
  await user.click(screen.getByRole("button", { name: "Save colours" }));

  expect(saved).toEqual([{ darkTokens: { "--accent-solid": "#7c8aff" } }]);
});

it("does not overwrite a reopened editor's live preview when an unmounted editor's partial save resolves", async () => {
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

  const accentInput = () => screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(accentInput());
  await user.type(accentInput(), "#111111");
  await user.click(screen.getByRole("button", { name: "Save colours" }));

  // Make an unsaved dark edit in the first editor while the light save is still in flight.
  await user.click(screen.getByRole("tab", { name: "Dark" }));
  await user.clear(accentInput());
  await user.type(accentInput(), "#333333");
  first.unmount();

  render(<PaletteEditor disabled={false} onSave={async () => undefined} />);
  await user.clear(accentInput());
  await user.type(accentInput(), "#222222");
  expect(accent()).toBe("#222222");

  // Completing the unmounted editor's in-flight save must not replace the reopened editor's preview.
  await act(async () => finish());
  expect(accent()).toBe("#222222");
});

it("prunes a reset draft once a matching remote reset arrives so a later remote light edit is preserved", async () => {
  const user = userEvent.setup();
  const saved: CustomTokensPatch[] = [];

  applyAccountAppearance({
    theme: "system",
    textSize: "default",
    appearancePreferences: {
      version: 1,
      lightTokens: { "--accent-solid": "#111111" },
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

  // Local user resets Light (creating an unsaved empty draft against saved #111111).
  await user.click(screen.getByRole("button", { name: "Reset light to Smartfire" }));
  expect(screen.getByRole("button", { name: "Save colours" })).toHaveProperty("disabled", false);

  // Another device commits the same Light reset, then later saves a new Light accent.
  act(() => {
    applyAccountAppearance({
      theme: "system",
      textSize: "default",
      appearancePreferences: { version: 1 },
    });
  });
  act(() => {
    applyAccountAppearance({
      theme: "system",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        lightTokens: { "--accent-solid": "#22aa44" },
      },
    });
  });

  // Editing and saving Dark must NOT send lightTokens: null to wipe #22aa44.
  await user.click(screen.getByRole("tab", { name: "Dark" }));

  const accentInput = screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(accentInput);
  await user.type(accentInput, "#7c8aff");
  await user.click(screen.getByRole("button", { name: "Save colours" }));

  expect(saved).toEqual([{ darkTokens: { "--accent-solid": "#7c8aff" } }]);
});

it("retains unsaved drafts across a failed optimistic save", async () => {
  const user = userEvent.setup();

  render(
    <PaletteEditor
      disabled={false}
      onSave={async (patch) => {
        // Optimistic save updates account preferences, then rolls back before rejecting.
        const optimistic =
          patch.lightTokens !== undefined && patch.lightTokens !== null
            ? { version: 1, lightTokens: patch.lightTokens }
            : { version: 1 };

        showAccountPreferences(optimistic);
        await Promise.resolve();
        showAccountPreferences(null);
        throw new Error("save failed");
      }}
    />,
  );

  const accentInput = screen.getByRole("textbox", { name: "Accent hex value" });

  await user.clear(accentInput);
  await user.type(accentInput, "#4353ff");
  await user.click(screen.getByRole("button", { name: "Save colours" }));

  // Draft and live preview remain intact so the user can retry.
  expect(screen.getByRole("button", { name: "Save colours" })).toHaveProperty("disabled", false);
  expect(accentInput).toHaveProperty("value", "#4353ff");
  expect(accent()).toBe("#4353ff");
});

it("retains drafts across a failed save when startViewTransition defers the rollback callback", async () => {
  const user = userEvent.setup();
  const transitions: Array<() => void> = [];
  let rejectSave: (error: Error) => void = () => undefined;

  const updateSpy = vi.spyOn(settings, "updateAppearance").mockImplementation(
    () =>
      new Promise((_resolve, reject) => {
        rejectSave = reject;
      }),
  );

  Object.defineProperty(document, "startViewTransition", {
    configurable: true,
    value: (callback: () => void) => {
      transitions.push(callback);

      return {};
    },
  });

  try {
    render(
      <PaletteEditor disabled={false} onSave={(patch) => saveAccountPersonalAppearance(patch)} />,
    );

    const accentInput = screen.getByRole("textbox", { name: "Accent hex value" });

    await user.clear(accentInput);
    await user.type(accentInput, "#4353ff");
    await user.click(screen.getByRole("button", { name: "Save colours" }));

    // Let saveAccountPersonalAppearance enqueue the optimistic transition, then paint it.
    await act(async () => {
      await Promise.resolve();
    });
    expect(transitions).toHaveLength(1);
    act(() => {
      transitions[0]?.();
    });

    // Server rejects: rollback enqueues a deferred View Transition before the promise rejects.
    await act(async () => {
      rejectSave(new Error("save failed"));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(transitions).toHaveLength(2);

    // Run the deferred rollback transition.
    act(() => {
      transitions[1]?.();
    });

    // Draft, Save button and live preview must all survive the deferred rollback intact.
    expect(accentInput).toHaveProperty("value", "#4353ff");
    expect(screen.getByRole("button", { name: "Save colours" })).toHaveProperty("disabled", false);
    expect(accent()).toBe("#4353ff");
  } finally {
    updateSpy.mockRestore();
    Reflect.deleteProperty(document, "startViewTransition");
  }
});

it("resolves workspace CSS aliases against explicit custom tokens inside the editor", async () => {
  try {
    applyWorkspaceStyles(":root { --text: var(--text-muted); --text-muted: #000000; }");
    applyAccountAppearance({
      theme: "light",
      textSize: "default",
      appearancePreferences: {
        version: 1,
        palette: "smartfire",
        lightTokens: { "--text-muted": "#ffffff", "--bg-pane": "#222222" },
      },
    });

    render(<PaletteEditor disabled={false} onSave={async () => undefined} />);

    // --text follows custom --text-muted (#ffffff), so cards are derived dark and pass contrast.
    expect(screen.getByRole("textbox", { name: "Primary text hex value" })).toHaveProperty(
      "value",
      "#ffffff",
    );

    const cardRow = screen.getByText("Primary text on cards and inputs").closest("li");

    expect(cardRow?.getAttribute("data-low")).toBeNull();
  } finally {
    applyWorkspaceStyles(null);
  }
});

it("re-samples workspace base tokens when switching from system to explicit light on a light OS", () => {
  try {
    applyWorkspaceStyles(
      ':root:not([data-theme]) { --bg-pane: #112233; } :root[data-theme="light"] { --bg-pane: #445566; }',
    );
    applyAccountAppearance({
      theme: "system",
      textSize: "default",
      appearancePreferences: { version: 1, palette: "smartfire" },
    });

    render(<PaletteEditor disabled={false} onSave={async () => undefined} />);

    const paneInput = screen.getByRole("textbox", { name: "Messages hex value" });

    expect(paneInput).toHaveProperty("value", "#112233");

    act(() => {
      setThemeOverride("light");
    });

    expect(paneInput).toHaveProperty("value", "#445566");
  } finally {
    setThemeOverride(null);
    applyWorkspaceStyles(null);
  }
});
