import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { roomDetailFixture, userFixture } from "../../api/testing.ts";
import { store } from "../../store/store.ts";
import { directs } from "../../sync/directs.ts";
import { DirectAgentsList } from "./direct-agents.tsx";

const initialState = store.getState();

beforeEach(() => {
  store.setState(initialState, true);
  store.setState({ users: { 21: userFixture(21, "Ember"), 22: userFixture(22, "Scout") } });
});

afterEach(() => vi.restoreAllMocks());

it("removes a participant and adds one of your own", async () => {
  const user = userEvent.setup();
  const remove = vi.spyOn(directs, "removeAgent").mockResolvedValue(roomDetailFixture(31));
  const add = vi.spyOn(directs, "addAgent").mockResolvedValue(roomDetailFixture(31));

  render(
    <DirectAgentsList
      roomId={31}
      agents={{
        participating: [{ agentId: 1, userId: 21, ownerId: 2 }],
        addable: [{ agentId: 3, userId: 22, ownerId: 7 }],
      }}
    />,
  );

  await user.click(screen.getByRole("button", { name: "Remove Ember" }));
  expect(remove).toHaveBeenCalledWith(31, 1);

  await user.click(screen.getByRole("button", { name: "Add agent" }));
  await user.click(await screen.findByRole("menuitem", { name: "Scout" }));
  expect(add).toHaveBeenCalledWith(31, 3);
});

it("shows nothing when there's no agent to show or add", () => {
  const { container } = render(
    <DirectAgentsList roomId={31} agents={{ participating: [], addable: [] }} />,
  );

  expect(container.childElementCount).toBe(0);
});
