import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { BodyHtml } from "../messages/body-html.tsx";
import { closeStorage, useStorageLocation } from "./pane-store.ts";

const IMAGE = `<img class="storage-image" src="/api/v1/storage/4/charts/week%201.png" alt="Signups" loading="lazy">`;

function Shown() {
  return <output>{JSON.stringify(useStorageLocation())}</output>;
}

function show(html: string) {
  render(
    <>
      <BodyHtml html={html} className="message-body" />
      <Shown />
    </>,
  );
}

const shown = () => screen.getByRole("status").textContent;

afterEach(() => {
  act(closeStorage);
  vi.restoreAllMocks();
});

describe("stored files in message HTML", () => {
  it("opens an image in the pane on a click or a key", () => {
    show(`<p>${IMAGE}</p>`);

    const image = screen.getByRole("button", { name: "Signups" });
    const file = '{"kind":"file","agentId":4,"path":"charts/week 1.png"}';

    expect(image.tabIndex).toBe(0);
    fireEvent.click(image);
    expect(shown()).toBe(file);

    act(closeStorage);
    fireEvent.keyDown(image, { key: "Enter" });
    expect(shown()).toBe(file);
  });

  it("opens a link to a file or to a folder", () => {
    show(
      `<a href="/api/v1/storage/4/reports/q4.md">Report</a> <a href="/api/v1/storage/4">Everything</a>`,
    );

    // `fireEvent` answers false for a click whose navigation was prevented.
    expect(fireEvent.click(screen.getByRole("link", { name: "Report" }))).toBe(false);
    expect(shown()).toBe('{"kind":"file","agentId":4,"path":"reports/q4.md"}');

    fireEvent.click(screen.getByRole("link", { name: "Everything" }));
    expect(shown()).toBe('{"kind":"folder","agentId":4,"path":""}');
  });

  it.each([{ ctrlKey: true }, { metaKey: true }, { shiftKey: true }])(
    "leaves a click with %o to a new tab",
    (modifier) => {
      const open = vi.spyOn(window, "open").mockReturnValue(null);

      show(`${IMAGE}<a href="/api/v1/storage/4/a.md">File</a>`);

      expect(fireEvent.click(screen.getByRole("link", { name: "File" }), modifier)).toBe(true);
      expect(open).not.toHaveBeenCalled();

      fireEvent.click(screen.getByRole("button", { name: "Signups" }), modifier);
      expect(open).toHaveBeenCalledWith(
        "/api/v1/storage/4/charts/week%201.png",
        "_blank",
        "noopener",
      );
      expect(shown()).toBe("null");
    },
  );

  it("leaves other links alone, even around a stored image", () => {
    show(
      `<a href="/api/v1/storage/4/a.md?download=1">Download</a><a href="https://example.com/">${IMAGE}</a>`,
    );

    expect(fireEvent.click(screen.getByRole("link", { name: "Download" }))).toBe(true);
    expect(fireEvent.click(screen.getByRole("img", { name: "Signups" }))).toBe(true);
    expect(shown()).toBe("null");
  });

  it("doesn't open an image under a spoiler until it is revealed", () => {
    show(`<span class="spoiler" data-spoiler>${IMAGE}</span>`);

    const image = document.querySelector("img.storage-image");

    if (image === null) throw new Error("No image");

    fireEvent.click(image);
    expect(shown()).toBe("null");

    fireEvent.click(image);
    expect(shown()).toBe('{"kind":"file","agentId":4,"path":"charts/week 1.png"}');
  });
});
