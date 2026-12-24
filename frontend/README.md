# Smartfire front end

The React 19 application UI. The Rust app always serves its production build under `/app/`;
production runs no Node. Authentication and public pages retain their server-rendered shell.

Stack: Vite 8 (Rolldown), React 19 with the React Compiler (Babel preset), typescript@7, Effect 4
in the data layer, Oxfmt, Oxlint with the vendored anti-slop rules, Vitest and Playwright. pnpm, with
the versions pinned in `package.json` and `pnpm-lock.yaml`.

## Commands

Run from `frontend/`, with Node 24 or later and pnpm (pnpm switches itself to the version in
`package.json`'s `packageManager` field):

| Command             | What                                                                                                                                                                                                                 |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `pnpm install`      | Install the locked dependencies                                                                                                                                                                                      |
| `pnpm dev`          | Vite dev server on http://localhost:5173/app/; it proxies `/api`, `/cable`, `/rails` and `/session` to `cargo run` on :3000                                                                                          |
| `pnpm build`        | Production build into `dist/` (asset URLs under `/app/`)                                                                                                                                                             |
| `pnpm preview`      | Serve `dist/`                                                                                                                                                                                                        |
| `pnpm gen`          | Regenerate `src/gen/` from the Rust API types (`crates/api_types`, through `cargo test -p campfire_api_types export_bindings`; needs the Rust toolchain). Commit the result: CI fails if it differs                  |
| `pnpm format`       | Format files and sort imports with Oxfmt                                                                                                                                                                             |
| `pnpm format:check` | Check formatting without writing files                                                                                                                                                                               |
| `pnpm lint`         | Run Oxlint, including the import restrictions and anti-slop rules                                                                                                                                                    |
| `pnpm typecheck`    | `tsc --noEmit` for the app, then for the vendored plugin                                                                                                                                                             |
| `pnpm test`         | Vitest unit tests (`src/**/*.test.ts(x)`)                                                                                                                                                                            |
| `pnpm test:e2e`     | Playwright specs in `e2e/` against `vite preview` (first run: `pnpm exec playwright install chromium`); set `SHOTS_DIR=/some/dir` to also write kitchen-sink screenshots there (light, dark, compact; not committed) |
| `pnpm motion:scan`  | Score the motion locally with `transitions-agent scan` (static analysis, no upload). Never run its `fix` or `--pr` modes: they upload code                                                                           |
| `pnpm check`        | Check formatting, lint, typecheck, run unit tests and build                                                                                                                                                          |

Leave a blank line after each file header comment so Oxfmt keeps it above the imports when sorting.

Oxfmt skips `index.html` because the first-paint tests read the theme-color tags and parse
the inline text-size list as JSON. Reflowing the tags or adding a trailing comma breaks those checks.

## Layout

`src/main.tsx` mounts the app. `src/api/` is the HTTP client and `src/sync/` the live-update
engine and the shared Effect runtime; `src/store/` holds client state, `src/routes/` the routes,
`src/features/` one folder per product area, `src/ui/` the design system, and `src/motion/`,
`src/styles/` and `src/lib/` the shared pieces. `e2e/` holds the Playwright specs.

## API types

`src/gen/` holds the TypeScript types ts-rs generates from the Rust DTOs in `crates/api_types`
(`pnpm gen`); never edit it by hand. They are the only definition of the API's wire shapes: each
endpoint in `src/api/*-endpoints.ts` types its reply with `wire<GeneratedType>()` and trusts it.
The few values whose shape decides what happens next are checked at runtime with the plain guards
in `src/api/json.ts`: error bodies (`src/api/errors.ts`), sign-in and confirmation answers (by
`kind`), sync frames and events (`src/sync/protocol.ts`), the boot data, and what the browser kept
in storage. A guard declared as `const isX: Guard<GeneratedType> = struct(...)` fails `tsc` when
the generated type drifts from it. After changing a Rust DTO, run `pnpm gen`, then
`pnpm typecheck`.

## Coexistence with the classic UI

The SPA is the only application UI. `crates/spa/src/screens.rs` maps historic page URLs to
SPA destinations; `pnpm gen` writes it to `src/gen/screens.json`. Old bookmarks and
same-origin page links open the mapped SPA route. Stored UI choices and `classic=1` no longer
select another UI. Unknown routes show the SPA's not-found page.

When changing the map, update the router and run `pnpm gen`; `src/router.test.ts` checks agreement.

The reserved signed-out shell routes and JSON session contracts are documented in
[`docs/signed-out-auth.md`](../docs/signed-out-auth.md). They add no auth UI or navigation links.

## URL cutover contract

[`crates/spa/compat/urls.json`](../crates/spa/compat/urls.json) pins incoming navigation URLs,
their current responses, and their destinations after the root cutover. It includes old
bookmarks and notification links, `/app/` deep links, and the auth, public, PWA, file, API and
socket URLs that root routing must reserve. This is an acceptance contract; runtime routing
still comes from the route table and screen map.

Later default, root-dispatch and prefix changes should update the affected expectations in
this JSON alongside the implementation. Keep the old incoming paths as cases, preserve their
query context, and retain cases proving old UI choices and `classic=1` do not bypass the SPA.
The Rust HTTP test reads every entry from the file, so changing an expected response requires
no test-code edit. A missing screen's eventual destination records required future work, not
a claim that the screen exists today.

Each entry records `owner_today`, `after_cutover`, bookmark and notification dependencies,
and request `cases`. Update `cases[].expect` for a later step's status, redirect or content
marker; `expect_stub` and `expect_built` distinguish a Cargo-only shell from the built SPA.
Keep `after_cutover` as the final destination and retain cases for each older incoming URL.
`known_bug.fix_before` identifies blockers for `default-next` or `classic-retirement`;
`none` records an unrelated defect. Fixes should update the observed expectations alongside
the implementation, rather than preserving a bug through the cutover.

Authenticated integration cases use private fixture profiles and optional `before`/`after`
HTTP steps to establish OAuth state or verify a successful mutation. Machine requests specify
`csrf: false` so browser-session bootstrap cannot hide an accidental CSRF dependency. CSRF
tokens come from the session cookie, with the retained sign-in page as a fallback. Successful
file responses can pin their bytes with `body_sha256`; redirects compare both origin and path.
The `follow_location` expectation fetches the returned same-origin URL and checks its response,
including signatures and file bytes. `expect.json` parses the body, matches object fields
recursively, and requires each declared array element to appear (array order is immaterial).
Use nonempty objects or arrays with representative identities and values.

The `browser_cases` array pins fragments and query strings through actual browser navigation,
so later routing changes update these expectations in the same JSON file.

Restore the frozen seeds before running the contract tests from the repository root:

```sh
python3 parity/bin/frozen-seeds restore
cargo test -j 4 -p campfire url_contract_tests -- --nocapture
```

CI runs the mock suite in five Frontend e2e shards. Each shard runs four workers at once:
`SMARTFIRE_E2E_WORKERS` sets how many (default 1), and every worker gets its own mock server on
the ports from `SMARTFIRE_E2E_PORT` up. The first shard also runs the inline layout specs against
the production build. The required `Frontend` check runs the production-preview tests, including
the PWA checks. Ordinary Rust tests retain
the URL contract, manifests, worker selection and response-header checks.
The separate real-server SPA and PWA browser suites have been removed.
Deploy verifies public auth pages and the enabled SPA's built offline shell and
asset responses after health succeeds.

## Design system

`/app/_kitchen-sink` (the `pnpm dev` server, or a build) shows every component in every variant
and state, a miniature of the app, and switches for theme, density, motion and a side-by-side
light/dark view. Check changes to `src/ui/`, `src/motion/` or `src/styles/` there.

- `src/styles/`: OKLCH design tokens (`tokens.css`; every colour is a `light-dark()` pair, themed
  by `:root[data-theme]` or the OS), the type scale, the base layer and the self-hosted Inter and
  JetBrains Mono subsets (`tools/fonts/subset.sh` rebuilds them). `tokens.test.ts` holds every
  text token to 4.5:1 on the surfaces it sits on, in both themes. Components use only the
  semantic tokens; violet (`--agent`) is reserved for agents.
- `src/motion/`: duration, easing, distance and scale tokens (reduced motion folds into the
  tokens, and `<html data-motion>` overrides the OS), `usePresence` for exit animations, and
  `recipes/`, 16 adapted transitions.dev recipes (license in `THIRD_PARTY_NOTICES.md`: they ship
  inside the app, never as a standalone kit).
- `src/ui/`: the components. Overlays use the platform: `<dialog>`, the Popover API and CSS
  anchor positioning (with a JS fallback in `src/lib/anchor.ts`), so there is no headless UI
  dependency. Jakub Antalik's canvas effects (`thinking-orbs`, `border-beam`, `voice-glow`,
  `bot-avatars`, `metal-fx`) are wrapped as AgentThinking, Beam, SpeakingRing, AgentAvatar and
  the metal Button, each lazy-loaded with a static fallback for reduced motion.
- `src/lib/appearance.ts`: the per-device theme, density and motion settings.

Stylesheets share one cascade-layer order, `tokens, base, motion, recipes, ui, app`, so a
component's styles beat a recipe's without specificity fights.

## The Effect boundary

Effect is used only in `src/api/` and `src/sync/`. Everything else in `src/` (components, routes,
the store, the design system) is plain TypeScript and React, and calls the plain async functions
in `src/sync/runtime.ts` (`actions`), which run Effect programs on the app's one
`ManagedRuntime`. The `eslint/no-restricted-imports` override in `.oxlintrc.json` rejects
`effect`, its subpaths and `@effect/*` elsewhere in `src/`. It allows only the listed sync
facades and the API helpers `testing.ts` and `appearance.ts`. Import `actions` from
`sync/runtime.ts`. The override checks `runtime` and `runAction` by name before allowing
the facade. Keep that regex before the sync glob because the glob exempts the entire file.
Test Effect code with `@effect/vitest` inside `src/api/` or `src/sync/`.

## Anti-slop

`tools/oxlint-anti-slop/` is a vendored copy of
[dmmulroy/anti-slop](https://github.com/dmmulroy/anti-slop) (MIT; commit and update steps in
its `UPSTREAM.md`). Oxlint runs the generic and Effect rules alongside its built-in
checks. All vendored rules are set to `error` in `.oxlintrc.json`. We maintain these rules
in the repository. Fix findings without disabling a rule or casting around it.
