import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Dialog } from "./dialog.tsx";
import { closeModal, openModal, topModal } from "./modal.ts";
import { removeToast, toast, toastSnapshot } from "./toast-store.ts";
import { Toaster } from "./toast.tsx";

const save = { label: "Save", onClick: () => {} };

/** jsdom has no modals: these only open and close. */
beforeEach(() => {
  Object.assign(HTMLDialogElement.prototype, {
    showModal(this: HTMLDialogElement) {
      this.setAttribute("open", "");
    },
    close(this: HTMLDialogElement) {
      this.removeAttribute("open");
    },
  });
});

afterEach(() => {
  for (const name of ["showModal", "close"]) {
    Reflect.deleteProperty(HTMLDialogElement.prototype, name);
  }

  for (const { id } of toastSnapshot()) {
    removeToast(id);
  }

  vi.useRealTimers();
});

const region = () => screen.getByRole("region", { name: "Notifications", hidden: true });

function modal(): HTMLDialogElement {
  const dialog = document.createElement("dialog");

  document.body.append(dialog);
  act(() => openModal(dialog));

  return dialog;
}

describe("Toaster", () => {
  it("moves into the modal on top while a toast offers an action", () => {
    render(<Toaster />);

    const below = modal();
    const above = modal();

    act(() => void toast({ title: "Link copied" }));
    expect(region().closest("dialog")).toBeNull();
    act(() => void toast({ title: "notes.md is ready", action: save }));
    expect(region().closest("dialog")).toBe(above);
    act(() => closeModal(above));
    expect(region().closest("dialog")).toBe(below);
    act(() => closeModal(below));
    expect(region().closest("dialog")).toBeNull();
  });

  it("stays in the modal on top when the one below closes first", () => {
    render(<Toaster />);
    act(() => void toast({ title: "notes.md is ready", action: save }));

    const below = modal();
    const above = modal();

    act(() => closeModal(below));
    expect(region().closest("dialog")).toBe(above);
    act(() => closeModal(above));
    expect(region().closest("dialog")).toBeNull();
  });

  it("leaves a dialog the browser closed, but not one that is open again", () => {
    render(<Toaster />);
    act(() => void toast({ title: "notes.md is ready", action: save }));

    const dialog = modal();

    act(() => void fireEvent(dialog, new Event("close")));
    expect(region().closest("dialog")).toBe(dialog);
    dialog.close();
    act(() => void fireEvent(dialog, new Event("close")));
    expect(topModal()).toBeNull();
    expect(region().closest("dialog")).toBeNull();
  });

  it("keeps the dialog's Tab and Escape working from a toast in it", async () => {
    const user = userEvent.setup();
    const onOpenChange = vi.fn<(open: boolean) => void>();

    render(
      <>
        <Dialog open onOpenChange={onOpenChange} title="chart.png">
          <button type="button">Download</button>
        </Dialog>
        <Toaster />
      </>,
    );
    act(() => void toast({ title: "chart.png is ready", action: save }));

    const close = screen.getByRole("button", { name: "Close" });
    const dismiss = screen.getByRole("button", { name: "Dismiss" });

    close.focus();
    await user.tab({ shift: true });
    expect(document.activeElement).toBe(dismiss);
    await user.tab();
    expect(document.activeElement).toBe(close);

    dismiss.focus();
    expect(fireEvent.keyDown(dismiss, { key: "Escape" })).toBe(false);
    expect(onOpenChange).toHaveBeenCalledExactlyOnceWith(false);
  });

  it("lets later toasts leave after the focused one is gone, and keeps one that persists", () => {
    vi.useFakeTimers();
    render(<Toaster />);

    let ready = 0;

    act(() => {
      ready = toast({ title: "notes.md is ready", action: save });
    });
    act(() => screen.getByRole("button", { name: "Save" }).focus());
    expect(region().dataset["expanded"]).toBe("true");
    act(() => removeToast(ready));
    act(() => {
      toast({ title: "Getting big.zip", persist: true });
      toast({ title: "Link copied" });
    });
    act(() => void vi.advanceTimersByTime(60_000));
    expect(
      toastSnapshot()
        .filter(({ closing }) => !closing)
        .map(({ title }) => title),
    ).toEqual(["Getting big.zip"]);
  });
});
