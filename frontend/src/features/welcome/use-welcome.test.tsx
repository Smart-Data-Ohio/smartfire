import { act, cleanup, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { WorkspaceWelcome } from "../../gen/WorkspaceWelcome.ts";
import { actions } from "../../sync/runtime.ts";
import { useWelcome, welcomeStore } from "./welcome-store.ts";

const welcome: WorkspaceWelcome = {
  name: "Smart Data",
  description: "",
  messageHtml: "<p>Hi</p>",
  rooms: [],
  guide: [],
  canAdminister: false,
};

function Status() {
  return <p>{useWelcome().status}</p>;
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("reads the welcome once for the views that mount together", async () => {
  const read = vi.spyOn(actions, "welcome").mockResolvedValue(welcome);

  welcomeStore.store.setState({ status: "idle", welcome: null });

  // Home's welcome, the sidebar's card and its destinations all ask on the same mount.
  await act(async () => {
    render(
      <>
        <Status />
        <Status />
        <Status />
      </>,
    );
  });

  expect(read).toHaveBeenCalledTimes(1);
  expect(welcomeStore.store.getState()).toEqual({ status: "ready", welcome });
});
