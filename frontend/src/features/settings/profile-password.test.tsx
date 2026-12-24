import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";
import { isRecord, type Json } from "../../../mock/json.ts";
import type { Settings } from "../../gen/Settings.ts";
import { mutations } from "../../store/store.ts";
import { confirmationGate } from "../../sync/runtime.ts";
import { settings } from "../../sync/settings.ts";
import { installFakePushBrowser } from "../../test/fake-push-browser.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { ReauthenticateDialog } from "../auth/reauthenticate.tsx";
import { ProfileSection } from "./profile-section.tsx";
import { SettingsContext } from "./settings-parts.tsx";

/** The mock's password (mock/s2/settings.ts). */
const PASSWORD = "secret123456";

const NEW_PASSWORD = "a brand new passphrase";

let network: MockNetwork;

beforeAll(() => {
  network = installMockNetwork();

  const meta = document.createElement("meta");

  meta.name = "csrf-token";
  meta.content = network.server.csrfToken();
  document.head.append(meta);
});

afterAll(() => network.restore());

beforeEach(async () => {
  await fetch("/__mock/reset", { method: "POST" });
});

afterEach(() => {
  confirmationGate.cancel();
  cleanup();
  vi.restoreAllMocks();
  mutations.reset();
});

const control = (name: string, body: Json) =>
  network.server.handle({
    method: "POST",
    path: `/__mock/${name}`,
    body,
    headers: { "x-csrf-token": network.server.csrfToken() },
  });

/** Lapses the confirmation on the mock: guarded writes answer `SudoRequired`. */
const lapseSudo = () => control("lapse-sudo", { on: true, methods: ["password"] });

/** What each write to `path` carried, in order. */
function writesTo(path: string) {
  const writes: { readonly path: string; readonly body: Json | undefined }[] = [];
  const handle = network.server.handle.bind(network.server);

  vi.spyOn(network.server, "handle").mockImplementation((request) => {
    if (request.method !== "GET" && request.path.startsWith(path)) {
      writes.push({ path: `${request.path}?${request.query ?? ""}`, body: request.body });
    }

    return handle(request);
  });

  return writes;
}

function Harness({ initial }: { initial: Settings }) {
  const [value, replace] = useState(initial);

  return (
    <SettingsContext value={{ settings: value, replace, update: replace }}>
      <ProfileSection />
      <ReauthenticateDialog />
    </SettingsContext>
  );
}

async function confirmInDialog() {
  const dialog = await screen.findByRole("dialog", { name: "Confirm it's you" });

  await userEvent.type(within(dialog).getByLabelText("Password"), PASSWORD);
  await userEvent.click(within(dialog).getByRole("button", { name: "Confirm password" }));
}

const save = () => userEvent.click(screen.getByRole("button", { name: "Save profile" }));

const newPassword = () => screen.getByLabelText("New password");

it("asks for the current password beside a new one, and says when it's wrong", async () => {
  const push = installFakePushBrowser();
  const writes = writesTo("/api/v1/settings/profile");

  try {
    render(<Harness initial={await settings.load()} />);
    expect(screen.queryByLabelText("Current password")).toBeNull();
    await userEvent.type(newPassword(), NEW_PASSWORD);
    await userEvent.type(screen.getByLabelText("Current password"), "not it");
    await save();

    expect(await screen.findByText("Current password is incorrect.")).toBeTruthy();
    expect(newPassword()).toHaveProperty("value", NEW_PASSWORD);

    await userEvent.clear(screen.getByLabelText("Current password"));
    await userEvent.type(screen.getByLabelText("Current password"), PASSWORD);
    await save();

    await waitFor(() => expect(newPassword()).toHaveProperty("value", ""));
    // This browser's notifications stay on: the server is told which subscription is its own.
    expect(writes.at(-1)?.path).toContain(encodeURIComponent(push.endpoint));
  } finally {
    push.restore();
  }
});

it("confirms a new password another way when the current one is left blank", async () => {
  await lapseSudo();
  render(<Harness initial={await settings.load()} />);
  await userEvent.type(screen.getByLabelText("Bio"), "Hello");
  await userEvent.type(newPassword(), NEW_PASSWORD);
  await save();
  await confirmInDialog();

  await waitFor(() => expect(newPassword()).toHaveProperty("value", ""));
  expect((await settings.load()).profile.bio).toContain("Hello");
});

/** The form for someone who signs in with Google alone. */
async function withoutPassword() {
  await control("no-password", {});
  render(<Harness initial={await settings.load()} />);
}

const emailField = () => screen.getByLabelText("Email address");

it("sends a first password with the email address, after the other changes", async () => {
  await withoutPassword();

  const writes = writesTo("/api/v1/settings/profile");

  await userEvent.type(screen.getByRole("textbox", { name: "Pronouns" }), "they/them");
  await userEvent.clear(emailField());
  await userEvent.type(emailField(), "new@smartdata.example");
  await userEvent.type(newPassword(), NEW_PASSWORD);
  expect(screen.queryByLabelText("Current password")).toBeNull();
  await save();

  await waitFor(() => expect(newPassword()).toHaveProperty("value", ""));

  const bodies = writes.map((write) => (isRecord(write.body) ? write.body : {}));

  // A Google confirmation can't keep the password, so nothing that needs one goes without it.
  expect(bodies).toMatchObject([
    { pronouns: "they/them", emailAddress: null, password: null },
    { pronouns: null, emailAddress: "new@smartdata.example", password: NEW_PASSWORD },
  ]);
});

it("keeps a refused email address and first password in the form", async () => {
  await withoutPassword();
  await userEvent.type(screen.getByRole("textbox", { name: "Pronouns" }), "they/them");
  await userEvent.clear(emailField());
  await userEvent.type(emailField(), "nobody");
  await userEvent.type(newPassword(), NEW_PASSWORD);
  await save();

  expect(await screen.findByText(/is invalid/)).toBeTruthy();
  expect(emailField()).toHaveProperty("value", "nobody");
  expect(newPassword()).toHaveProperty("value", NEW_PASSWORD);
  expect((await settings.load()).profile.pronouns).toBe("they/them");
});
