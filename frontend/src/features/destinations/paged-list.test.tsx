import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { stubListViewport } from "../../test/list-viewport.ts";
import { PagedList, type PagedState } from "./paged-list.tsx";

function state(overrides: Partial<PagedState>): PagedState {
  return {
    status: "ready",
    loadingMore: false,
    hasMore: false,
    error: null,
    loadMore: vi.fn(),
    reload: vi.fn(),
    retry: vi.fn(),
    ...overrides,
  };
}

function renderList(paged: PagedState) {
  render(
    <PagedList
      state={paged}
      label="Saved messages"
      errorText="Your saved messages couldn't be loaded."
      isEmpty
      empty={<p>Nothing saved for later</p>}
    >
      {[]}
    </PagedList>,
  );
}

it("leaves Home and End to the reply field inside a row", async ({ onTestFinished }) => {
  stubListViewport();
  onTestFinished(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  render(
    <PagedList state={state({})} label="Tasks" errorText="" isEmpty={false} empty={null}>
      {[
        <div key="task" className="list-row">
          <button className="list-row-open" type="button">
            Task
          </button>
          <textarea aria-label="Reply" />
        </div>,
      ]}
    </PagedList>,
  );

  const field = await screen.findByRole("textbox");

  field.focus();

  for (const key of ["Home", "End"]) {
    expect(fireEvent.keyDown(field, { key })).toBe(true);
    expect(document.activeElement).toBe(field);
  }
});

describe("a paged list with no rows loaded", () => {
  it("shows the empty state once the server has nothing more", () => {
    const paged = state({ hasMore: false });

    renderList(paged);

    expect(screen.getByText("Nothing saved for later")).toBeTruthy();
    expect(paged.loadMore).not.toHaveBeenCalled();
  });

  it("keeps loading, not caught up, when rows left locally and more wait", () => {
    const paged = state({ hasMore: true });

    renderList(paged);

    expect(screen.queryByText("Nothing saved for later")).toBeNull();
    expect(document.querySelector(".t-skel")?.getAttribute("aria-busy")).toBe("true");
    expect(paged.loadMore).toHaveBeenCalledTimes(1);
  });

  it("offers Try again when loading the rest failed", () => {
    const paged = state({ hasMore: true, error: "Couldn't load more" });

    renderList(paged);

    expect(screen.queryByText("Nothing saved for later")).toBeNull();
    expect(screen.getByRole("alert").textContent).toContain("Couldn't load more");
    expect(screen.getByRole("button", { name: "Try again" })).toBeTruthy();
    expect(paged.loadMore).not.toHaveBeenCalled();

    // Try again asks for what failed, which the list's state decides.
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(paged.retry).toHaveBeenCalledTimes(1);
  });
});
