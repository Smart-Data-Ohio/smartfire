import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { callController } from "./call-controller.ts";
import { callStore, initialCallState } from "./call-store.ts";
import HuddleDockPanel from "./huddle-dock-panel.tsx";
import { type DockPanelLoader, dockWithPanel } from "./huddle-dock.tsx";

afterEach(() => {
  cleanup();
  callStore.setState(initialCallState, true);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

interface CallSpies {
  readonly toggleMute: ReturnType<typeof vi.spyOn>;
  readonly leave: ReturnType<typeof vi.spyOn>;
}

/** The dock in a connected call with the microphone on, its full panel loaded by `load`. */
async function renderDock(load: DockPanelLoader): Promise<CallSpies> {
  const Dock = dockWithPanel(load);
  const toggleMute = vi.spyOn(callController, "toggleMute").mockResolvedValue();
  const leave = vi.spyOn(callController, "leave").mockResolvedValue();

  callStore.setState({
    phase: "connected",
    roomId: 4,
    status: "Voice connected",
    snapshot: { ...callStore.getState().snapshot, microphoneEnabled: true },
  });

  await act(async () => {
    render(<Dock />);
  });

  return { toggleMute, leave };
}

/** Mute and leave work from whatever dock shows. */
function expectEmergencyControls(calls: CallSpies) {
  fireEvent.click(screen.getByRole("button", { name: "Mute microphone" }));
  fireEvent.click(screen.getByRole("button", { name: "Leave call" }));

  expect(calls.toggleMute).toHaveBeenCalledOnce();
  expect(calls.leave).toHaveBeenCalledOnce();
}

it("offers mute and leave while the full dock is still loading", async () => {
  const calls = await renderDock(() => new Promise(() => {}));

  expect(screen.getByRole("status").textContent).toBe("Voice connected");
  expectEmergencyControls(calls);
});

it("keeps the fallback microphone usable during SDK resume only", async () => {
  const calls = await renderDock(() => new Promise(() => {}));
  act(() => callStore.setState({ phase: "reconnecting" }));
  const mute = screen.getByRole("button", { name: "Mute microphone" });
  fireEvent.click(mute);
  expect(calls.toggleMute).toHaveBeenCalledOnce();
  act(() => callStore.setState({ recovering: true }));
  expect(mute.hasAttribute("disabled")).toBe(true);
});

it("keeps live media controls during SDK resume and disables them during a fresh join", async () => {
  vi.stubGlobal("matchMedia", () => Object.assign(new EventTarget(), { matches: true }));
  vi.stubGlobal("scrollTo", vi.fn());
  callStore.setState({
    phase: "reconnecting",
    roomId: 4,
    snapshot: {
      ...initialCallState.snapshot,
      microphoneEnabled: true,
      cameraEnabled: true,
      screenSharing: true,
    },
  });

  const router = createRouter({
    routeTree: createRootRoute({ component: () => <HuddleDockPanel compact /> }),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  const controls = ["Mute microphone", "Deafen", "Turn camera off", "Stop sharing"].map((name) =>
    screen.getByRole("button", { name }),
  );

  for (const control of controls) expect(control.hasAttribute("disabled")).toBe(false);
  act(() => callStore.setState({ recovering: true }));

  for (const control of controls) expect(control.hasAttribute("disabled")).toBe(true);
  expect(screen.getByRole("button", { name: "Reconnect" }).hasAttribute("disabled")).toBe(false);
});

it("keeps mute and leave when the full dock's chunk can't be fetched", async () => {
  const calls = await renderDock(() =>
    Promise.reject(
      new TypeError("Failed to fetch dynamically imported module: /assets/huddle-dock-panel.js"),
    ),
  );

  await screen.findByRole("button", { name: "Leave call" });
  expectEmergencyControls(calls);
});

it("keeps mute and leave when the full dock fails to load or render", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});

  const calls = await renderDock(async () => ({
    default: () => {
      throw new Error("broken dock");
    },
  }));

  await screen.findByRole("button", { name: "Leave call" });
  expectEmergencyControls(calls);
});
