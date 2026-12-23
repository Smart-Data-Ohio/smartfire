/// <reference types="vitest/config" />
import { readdirSync, readFileSync } from "node:fs";
import { basename } from "node:path";
import babel from "@rolldown/plugin-babel";
import react, { reactCompilerPreset } from "@vitejs/plugin-react";
import { defineConfig, type Plugin, type ProxyOptions } from "vite";
import { isMockEnabled, smartfireMock } from "./mock/vite-plugin.ts";
import { inlinePaletteTable } from "./src/lib/palette-table.ts";
import { smartfirePreviewPolicy } from "./tools/preview-policy.ts";
import { smartfireServiceWorker } from "./tools/service-worker.ts";

// The Rust app serves the built SPA under /app/ (crates/spa). In development Vite serves it and
// forwards everything the SPA asks the Rust app for to `cargo run` on :3000, keeping the request's
// Origin so the session cookie and the CSRF origin check line up.
const rust = { target: "http://127.0.0.1:3000", changeOrigin: false };

/**
 * Every palette's tokens, built into index.html's blocking script (src/lib/palette-table.ts). Only
 * the app shell carries that script; offline.html has no palette table.
 */
const paletteTable: Plugin = {
  name: "smartfire-palette-table",
  transformIndexHtml: {
    order: "pre",
    handler: (html, { filename }) =>
      basename(filename) === "index.html" ? inlinePaletteTable(html) : html,
  },
};

const fonts = new URL("./src/styles/fonts/", import.meta.url);

/**
 * Each self-hosted font's licence, beside the fonts in the build's assets/: the SIL Open Font
 * License travels with the fonts (crates/spa's tests check every shipped font has its licence).
 */
const fontLicences: Plugin = {
  name: "smartfire-font-licences",
  apply: "build",
  generateBundle() {
    for (const name of readdirSync(fonts).filter((file) => file.startsWith("LICENSE-"))) {
      this.emitFile({
        type: "asset",
        fileName: `assets/${name}`,
        source: readFileSync(new URL(name, fonts)),
      });
    }
  },
};

export default defineConfig(({ mode }) => {
  // With the mock (`SMARTFIRE_MOCK=1` or `--mode mock`) the dev server answers /api itself
  // (mock/vite-plugin.ts), so /api must not be proxied to Rust.
  const proxy = new Map<string, ProxyOptions>([
    ["/cable", { ...rust, ws: true }],
    ["/rails", rust],
    ["/session", rust],
    // Classic's product tour stamp (src/api/tour-endpoints.ts).
    ["/users/me/tour", rust],
  ]);

  if (!isMockEnabled(mode)) {
    proxy.set("/api", { ...rust, ws: true });
    proxy.set("/stickers", rust);
  }

  return {
    base: "/app/",
    plugins: [
      react(),
      babel({ presets: [reactCompilerPreset()] }),
      smartfireMock(),
      paletteTable,
      fontLicences,
      smartfireServiceWorker(),
      // The embedded files' policy under `vite preview`, so the browser suite exercises its
      // same-origin script, worker, style and font rules (tools/preview-policy.ts).
      smartfirePreviewPolicy(),
    ],
    build: {
      // The bundle-size report in CI reads the entry chunks from here.
      manifest: true,
      rolldownOptions: {
        // The app's shell, and the page the service worker shows for a navigation that fails
        // offline (src/features/offline).
        input: { index: "index.html", offline: "offline.html" },
        output: {
          // Vendor code changes far less often than the app, so it ships in its own chunks and
          // stays cached across deploys. All three load with the entry (see the CI size report).
          codeSplitting: {
            groups: [
              { name: "react", test: /node_modules[\\/](react|react-dom|scheduler)[\\/]/ },
              { name: "effect", test: /node_modules[\\/]effect[\\/]/ },
              { name: "router", test: /node_modules[\\/]@tanstack[\\/]/ },
            ],
          },
        },
      },
    },
    // The code-highlight worker (src/lib/code-highlight) loads each grammar as its own chunk,
    // which needs a module worker.
    worker: { format: "es" },
    server: { proxy: Object.fromEntries(proxy) },
    test: {
      include: [
        "src/**/*.test.{ts,tsx}",
        "mock/**/*.test.ts",
        "tools/service-worker.test.ts",
        "tools/preview-policy.test.ts",
      ],
      maxWorkers: Number(process.env.VITEST_MAX_WORKERS ?? 4),
      // Component tests need a DOM. jsdom has no Popover API, showModal() or anchor positioning,
      // so these tests exercise the components' fallbacks (their own focus, Esc and outside-click
      // handling); the native paths are covered by the Playwright pass.
      environment: "jsdom",
      setupFiles: ["src/test/setup.ts"],
    },
  };
});
