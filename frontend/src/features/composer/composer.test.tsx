import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { messageFixture, userFixture } from "../../api/testing.ts";
import type { GroupMentionCheck } from "../../gen/GroupMentionCheck.ts";
import type { ScheduledMessage } from "../../gen/ScheduledMessage.ts";
import type { Thread } from "../../gen/Thread.ts";
import { showAccountPreferences } from "../../lib/appearance.ts";
import { autoReloadBlockers } from "../../service-worker/auto-update.ts";
import { emptyTimeline, initialState } from "../../store/state.ts";
import { store } from "../../store/store.ts";
import { composerActions } from "../../sync/composer-actions.ts";
import { actions } from "../../sync/runtime.ts";
import { toastSnapshot } from "../../ui/toast-store.ts";
import { clearCommandCache } from "./autocomplete/suggestions.ts";
import { Composer } from "./composer.tsx";
import { draftKey, readDraft, writeDraft } from "./draft.ts";
import { cancelReply, snapshotReply, startReply } from "./reply-store.ts";
import { resetStickers } from "./sticker-store.ts";

const ROOM = 12;

function pollThread(status: Thread["status"]): Thread {
  return {
    id: 7,
    roomId: ROOM,
    parentMessageId: null,
    creatorId: 1,
    name: "Lunch",
    status,
    replyCount: 0,
    lastActivityAt: "2026-10-09T12:00:00Z",
    autoArchiveAfterMinutes: 1440,
    visibility: "public",
    createdAt: "2026-10-09T12:00:00Z",
  };
}

function serveDrive() {
  vi.spyOn(actions.drive, "preparePicker").mockResolvedValue({
    choose: async () => null,
    dispose: () => {},
  });
  vi.spyOn(actions.drive, "search").mockResolvedValue({
    files: ["Roadmap", "Budget"].map((name) => ({
      id: name.toLowerCase(),
      name,
      kind: "document",
      modifiedAt: null,
      owner: null,
      url: null,
    })),
  });
  vi.spyOn(actions.drive, "recipients").mockResolvedValue({ recipients: [] });
}

async function attachDrive(name: string) {
  fireEvent.click(screen.getByRole("button", { name: "Attach and more" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "From Google Drive" }));
  fireEvent.click(await screen.findByRole("option", { name: new RegExp(name) }));
  fireEvent.click(await screen.findByRole("button", { name: "Attach only" }));
  await screen.findByRole("button", { name: `Remove ${name}` });
}

beforeEach(() => {
  sessionStorage.clear();
  clearCommandCache();
  store.setState(
    {
      ...initialState,
      timelines: { [ROOM]: { ...emptyTimeline, status: "ready", after: 9 } },
    },
    true,
  );
  vi.stubGlobal("matchMedia", (query: string) =>
    Object.assign(new EventTarget(), {
      matches: query.includes("prefers-reduced-motion") || query.includes("pointer: fine"),
      media: query,
      onchange: null,
    }),
  );
  vi.spyOn(actions, "noteActivity").mockImplementation(() => undefined);
  vi.spyOn(actions, "setTyping").mockImplementation(() => undefined);
  vi.spyOn(actions.scheduled, "load").mockResolvedValue(undefined);
  vi.spyOn(composerActions, "slashCommands").mockResolvedValue([]);
});

afterEach(() => {
  cleanup();
  cancelReply(draftKey(ROOM, null));
  showAccountPreferences(null, false);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  store.setState(initialState, true);
});

it("refuses files above the workspace limit before adding them to the attachment tray", () => {
  store.setState({
    boot: {
      user: { id: 1, name: "David", avatarUrl: "/avatar" },
      account: {
        name: "Smartfire",
        logoUrl: null,
        logoStillUrl: null,
        bannerUrl: null,
        bannerStillUrl: null,
        uploadLimitBytes: 1024 * 1024,
      },
      customStyles: null,
      theme: "system",
      textSize: "default",
      cableUrl: "/cable",
      serviceWorkerUrl: null,
      version: "test",
      revision: null,
      appearancePreferences: null,
    },
  });
  const start = vi.spyOn(actions.messages, "startUpload");
  const large = new File(["bytes"], "large.bin");
  Object.defineProperty(large, "size", { value: 1024 * 1024 + 1 });
  const { container } = render(<Composer roomId={ROOM} />);
  const picker = container.querySelector<HTMLInputElement>('input[type="file"]');

  if (picker === null) throw new Error("no file input");
  fireEvent.change(picker, { target: { files: [large] } });
  expect(start).not.toHaveBeenCalled();
  expect(screen.queryByText("large.bin")).toBeNull();
  expect(toastSnapshot().at(-1)?.description).toBe('"large.bin" exceeds the 1 MB upload limit.');
});

it("re-measures the textarea's height when its text changes, not on unrelated renders", () => {
  render(<Composer roomId={ROOM} placeholder="Message" />);
  const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
  const height = vi.spyOn(input.style, "height", "set");

  fireEvent.focus(input);
  fireEvent.blur(input);
  expect(height).not.toHaveBeenCalled();

  fireEvent.change(input, { target: { value: "Grow" } });
  expect(height).toHaveBeenCalledWith("auto");
});

it("re-measures the textarea's height when its width changes, not when only its height does", () => {
  const observed: { callback: () => void; target: Element; width: number }[] = [];
  vi.stubGlobal(
    "ResizeObserver",
    class implements ResizeObserver {
      readonly callback: ResizeObserverCallback;

      constructor(callback: ResizeObserverCallback) {
        this.callback = callback;
      }

      observe(target: Element) {
        const watch = {
          target,
          width: 0,
          callback: () => {
            const { width } = watch;

            const contentRect = {
              x: 0,
              y: 0,
              width,
              height: 0,
              top: 0,
              left: 0,
              right: width,
              bottom: 0,
              toJSON: () => ({}),
            };

            this.callback(
              [
                {
                  target,
                  contentRect,
                  borderBoxSize: [],
                  contentBoxSize: [],
                  devicePixelContentBoxSize: [],
                },
              ],
              this,
            );
          },
        };

        observed.push(watch);
      }

      unobserve() {}

      disconnect() {}
    },
  );

  render(<Composer roomId={ROOM} placeholder="Message" />);
  const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
  const watch = observed.find((entry) => entry.target === input);
  expect(watch).toBeDefined();

  const resize = (width: number) =>
    act(() => {
      if (watch === undefined) return;

      watch.width = width;
      watch.callback();
    });

  let scrollHeight = 88;
  Object.defineProperty(input, "scrollHeight", { configurable: true, get: () => scrollHeight });
  fireEvent.change(input, { target: { value: "A line long enough to wrap when narrowed" } });
  expect(input.style.height).toBe("88px");

  resize(400);
  const height = vi.spyOn(input.style, "height", "set");

  // The height it set resizes the textarea at the same width: nothing to measure.
  resize(400);
  expect(height).not.toHaveBeenCalled();

  // Narrowed: the text wraps onto more lines.
  scrollHeight = 136;
  resize(240);
  expect(input.style.height).toBe("136px");
});

describe("polls in the composer", () => {
  it("posts a poll to the active thread and preserves its draft on refusal", async () => {
    store.setState({ threads: { 7: pollThread("active") } });

    const create = vi
      .spyOn(actions.cards, "createPoll")
      .mockRejectedValue(new Error("Thread closed"));

    render(<Composer roomId={ROOM} threadId={7} placeholder="Message" />);
    fireEvent.click(screen.getByRole("button", { name: "Attach and more" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Create a poll" }));
    await screen.findByRole("dialog", { name: "Create a poll" });
    fireEvent.change(screen.getByRole("textbox", { name: "Question" }), {
      target: { value: "Lunch?" },
    });
    fireEvent.change(screen.getByRole("textbox", { name: "Option 1" }), {
      target: { value: "Pizza" },
    });
    fireEvent.change(screen.getByRole("textbox", { name: "Option 2" }), {
      target: { value: "Tacos" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Post poll" }));
    await screen.findByText("Thread closed");
    expect(create).toHaveBeenCalledExactlyOnceWith(ROOM, {
      clientMessageId: expect.any(String),
      question: "Lunch?",
      options: ["Pizza", "Tacos"],
      multiple: false,
      anonymous: false,
      closesAt: null,
      threadId: 7,
    });
    expect(screen.getByRole("textbox", { name: "Question" })).toHaveProperty("value", "Lunch?");
  });

  it.each(["closed", "locked"] as const)("hides poll creation in a %s thread", async (status) => {
    store.setState({ threads: { 7: pollThread(status) } });
    render(<Composer roomId={ROOM} threadId={7} />);
    fireEvent.click(screen.getByRole("button", { name: "Attach and more" }));
    await screen.findByRole("menuitem", { name: "Upload a file" });
    expect(screen.queryByRole("menuitem", { name: "Create a poll" })).toBeNull();
  });

  it("keeps poll creation out of a new thread's first reply", async () => {
    render(<Composer roomId={ROOM} onSubmit={async () => {}} />);
    fireEvent.click(screen.getByRole("button", { name: "Attach and more" }));
    await screen.findByRole("menuitem", { name: "Upload a file" });
    expect(screen.queryByRole("menuitem", { name: "Create a poll" })).toBeNull();
  });
});

describe("sending from history", () => {
  it("posts an ordinary message immediately while the latest-page fetch is pending", async () => {
    const latest = Promise.withResolvers<void>();
    const jump = vi.spyOn(actions, "jumpToPresent").mockReturnValue(latest.promise);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });

    fireEvent.change(input, { target: { value: "First message" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(jump).toHaveBeenCalledWith(ROOM);
    expect(send).toHaveBeenCalledExactlyOnceWith(ROOM, "First message", {
      threadId: null,
      attachmentSignedId: null,
      attachment: null,
      reply: null,
      clientMessageId: expect.any(String),
    });
    expect(input).toHaveProperty("value", "");
    fireEvent.change(input, { target: { value: "My next message" } });
    expect(screen.getByRole("button", { name: "Send message" })).toHaveProperty("disabled", false);

    await act(async () => latest.resolve());

    expect(input).toHaveProperty("value", "My next message");
    expect(readDraft(draftKey(ROOM, null))).toBe("My next message");
  });

  it.each(["/play bell"])(
    "preserves a new draft typed while %s awaits the latest page",
    async (submitted) => {
      const latest = Promise.withResolvers<void>();
      const jump = vi.spyOn(actions, "jumpToPresent").mockReturnValue(latest.promise);
      const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

      render(<Composer roomId={ROOM} placeholder="Message" />);
      const input = screen.getByRole("textbox", { name: "Message" });

      fireEvent.change(input, { target: { value: submitted } });
      fireEvent.keyDown(input, { key: "Enter" });
      expect(jump).toHaveBeenCalledWith(ROOM);
      expect(send).not.toHaveBeenCalled();
      fireEvent.change(input, { target: { value: "My next message" } });

      await act(async () => latest.resolve());

      expect(send).toHaveBeenCalledExactlyOnceWith(ROOM, submitted.trimEnd(), {
        threadId: null,
        attachmentSignedId: null,
        attachment: null,
        reply: null,
        clientMessageId: expect.any(String),
      });
      expect(input).toHaveProperty("value", "My next message");
      expect(readDraft(draftKey(ROOM, null))).toBe("My next message");
    },
  );

  it("clears the captured draft when the reader has not edited it", async () => {
    const latest = Promise.withResolvers<void>();

    vi.spyOn(actions, "jumpToPresent").mockReturnValue(latest.promise);
    vi.spyOn(actions, "send").mockImplementation(() => undefined);
    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });

    fireEvent.change(input, { target: { value: "First message  " } });
    fireEvent.keyDown(input, { key: "Enter" });
    await act(async () => latest.resolve());
    expect(input).toHaveProperty("value", "");
    expect(readDraft(draftKey(ROOM, null))).toBe("");
  });
});

describe("mention autocomplete", () => {
  it("keeps only matching people selectable while the refined search is pending", async () => {
    Element.prototype.scrollIntoView = () => undefined;
    const pending = Promise.withResolvers<[]>();
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    const suggest = vi
      .spyOn(composerActions, "suggestUsers")
      .mockResolvedValueOnce([
        { user: userFixture(10, "Mark"), mentionToken: "<@10>" },
        { user: { ...userFixture(11, "MJ"), accountName: "Maya Jones" }, mentionToken: "<@11>" },
        { user: userFixture(12, "Maya Lee"), mentionToken: "<@12>" },
      ])
      .mockReturnValue(pending.promise);

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });

    fireEvent.focus(input);
    fireEvent.change(input, { target: { value: "Hello @ma" } });
    await screen.findByRole("option", { name: "Mark" });
    fireEvent.change(input, { target: { value: "Hello @maY" } });
    await waitFor(() => expect(suggest).toHaveBeenCalledWith(ROOM, "maY"));
    fireEvent.keyDown(input, { key: "Enter" });
    expect(input).toHaveProperty("value", "Hello @MJ ");
    expect(send).not.toHaveBeenCalled();
    await act(async () => pending.resolve([]));
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(send).toHaveBeenCalledWith(ROOM, "Hello <@11>", expect.any(Object)));
  });

  it("inserts and sends the selected ID when two people have the same name", async () => {
    Element.prototype.scrollIntoView = () => undefined;
    vi.spyOn(composerActions, "suggestUsers").mockResolvedValue([
      { user: userFixture(123, "Twin"), mentionToken: "<@123>" },
      { user: userFixture(456, "Twin"), mentionToken: "<@456>" },
    ]);
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });

    fireEvent.focus(input);
    fireEvent.change(input, { target: { value: "Hello @tw" } });
    const options = await screen.findAllByRole("option", { name: "Twin" });
    const second = options[1];

    expect(options).toHaveLength(2);

    if (second === undefined) {
      throw new Error("the second Twin is missing");
    }

    expect(second.getAttribute("aria-disabled")).not.toBe("true");
    fireEvent.click(second);
    expect(input).toHaveProperty("value", "Hello @Twin ");
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(send).toHaveBeenCalledWith(ROOM, "Hello <@456>", expect.any(Object)),
    );
  });

  it("restores a picked mention with its id and display name even without directory data", async () => {
    Element.prototype.scrollIntoView = () => undefined;
    vi.spyOn(composerActions, "suggestUsers").mockResolvedValue([
      { user: userFixture(456, "Twin"), mentionToken: "<@456>" },
    ]);
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);
    const first = render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });

    fireEvent.focus(input);
    fireEvent.change(input, { target: { value: "Hello @tw" } });
    fireEvent.click(await screen.findByRole("option", { name: "Twin" }));
    first.unmount();
    render(<Composer roomId={ROOM} placeholder="Message" />);
    const restored = screen.getByRole("textbox", { name: "Message" });

    expect(restored).toHaveProperty("value", "Hello @Twin ");
    fireEvent.keyDown(restored, { key: "Enter" });
    await waitFor(() =>
      expect(send).toHaveBeenCalledWith(ROOM, "Hello <@456>", expect.any(Object)),
    );
  });

  it("keeps the surviving twin's id when a selected mention is deleted", async () => {
    store.setState({ users: { 123: userFixture(123, "Twin"), 456: userFixture(456, "Twin") } });
    writeDraft(draftKey(ROOM, null), "<@123> <@456>");
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    input.setSelectionRange(0, 6);
    fireEvent(
      input,
      new InputEvent("beforeinput", { bubbles: true, inputType: "deleteContentBackward" }),
    );
    fireEvent.change(input, { target: { value: "@Twin", selectionStart: 0, selectionEnd: 0 } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(send).toHaveBeenCalledWith(ROOM, "<@456>", expect.any(Object)));
  });

  it.each([
    { key: "b", shiftKey: false, expected: "**<@14>**" },
    { key: "i", shiftKey: false, expected: "_<@14>_" },
    { key: "x", shiftKey: true, expected: "~~<@14>~~" },
    { key: "e", shiftKey: false, expected: "`@Jon Dixon`" },
    { key: "u", shiftKey: true, expected: "[@Jon Dixon](url)" },
  ])("formats a selected mention with Ctrl+$key", async ({ key, shiftKey, expected }) => {
    store.setState({ users: { 14: userFixture(14, "Jon Dixon") } });
    writeDraft(draftKey(ROOM, null), "<@14>");
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);
    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    input.setSelectionRange(0, input.value.length);
    fireEvent.keyDown(input, { key, ctrlKey: true, shiftKey });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(send).toHaveBeenCalledWith(ROOM, expected, expect.any(Object)));
  });

  it("picks two mentions in one session and shifts them for an emoji pick before them", async () => {
    Element.prototype.scrollIntoView = () => undefined;
    vi.spyOn(composerActions, "suggestUsers").mockResolvedValue([
      { user: userFixture(14, "A*_B[team]"), mentionToken: "<@14>" },
    ]);
    vi.spyOn(composerActions, "suggestIcons").mockResolvedValue([
      {
        name: "wave",
        title: "Wave",
        kind: "emoji",
        character: "👋",
        imageUrl: null,
        animated: false,
        stillUrl: null,
      },
    ]);
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);
    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    fireEvent.focus(input);
    fireEvent.change(input, { target: { value: "@a" } });
    fireEvent.click(await screen.findByRole("option", { name: "A*_B[team]" }));
    fireEvent.change(input, {
      target: {
        value: "@A*_B[team] @a",
        selectionStart: "@A*_B[team] @a".length,
        selectionEnd: "@A*_B[team] @a".length,
      },
    });
    await waitFor(() => expect(input.getAttribute("aria-controls")).not.toBeNull());
    fireEvent.click(await screen.findByRole("option", { name: "A*_B[team]" }));
    expect(input.value).toBe("@A*_B[team] @A*_B[team] ");
    input.setSelectionRange(0, 0);
    fireEvent(input, new InputEvent("beforeinput", { bubbles: true, inputType: "insertText" }));
    fireEvent.change(input, {
      target: { value: ":wa @A*_B[team] @A*_B[team] ", selectionStart: 3, selectionEnd: 3 },
    });
    fireEvent.click(await screen.findByRole("option", { name: /Wave/ }));
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(send).toHaveBeenCalledWith(ROOM, ":wave: <@14> <@14>", expect.any(Object)),
    );
  });

  it("hydrates legacy token drafts and sends mention tokens when scheduling", async () => {
    store.setState({ users: { 14: userFixture(14, "Jon Dixon") } });
    writeDraft(draftKey(ROOM, null), "Hello <@14>, typed @Jon");
    const create = vi.spyOn(actions.scheduled, "create").mockRejectedValue(new Error("Keep draft"));

    render(<Composer roomId={ROOM} placeholder="Message" />);
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveProperty(
      "value",
      "Hello @Jon Dixon, typed @Jon",
    );
    fireEvent.click(screen.getByRole("button", { name: "Schedule message" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: /In 1 hour/ }));
    await waitFor(() =>
      expect(create).toHaveBeenCalledWith(
        ROOM,
        expect.objectContaining({ markdownSource: "Hello <@14>, typed @Jon" }),
      ),
    );
  });
});

describe("a send waiting on uploads", () => {
  it("sends only what was submitted, keeping text and files added while it waited", async () => {
    const firstUpload = Promise.withResolvers<{ signedId: string; uploadUrl: string }>();

    serveDrive();

    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);

    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    vi.spyOn(actions.messages, "startUpload").mockImplementation((body) =>
      body.filename === "first.txt"
        ? firstUpload.promise
        : Promise.resolve({ signedId: `signed-${body.filename}`, uploadUrl: "/put" }),
    );
    vi.stubGlobal(
      "XMLHttpRequest",
      class {
        status = 204;
        upload = { onprogress: null };
        onload: (() => void) | null = null;
        onerror = null;
        onabort = null;
        open() {}
        setRequestHeader() {}
        abort() {}
        send() {
          queueMicrotask(() => this.onload?.());
        }
      },
    );

    const { container } = render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });
    const picker = container.querySelector<HTMLInputElement>('input[type="file"]');

    if (picker === null) {
      throw new Error("no file input");
    }

    const attach = (name: string) =>
      act(async () => {
        fireEvent.change(picker, { target: { files: [new File(["bytes"], name)] } });
      });

    fireEvent.change(input, { target: { value: "With the file" } });
    await attach("first.txt");
    await attachDrive("Roadmap");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(send).not.toHaveBeenCalled();

    fireEvent.change(input, { target: { value: "Typed while waiting" } });
    await attach("second.txt");
    await attachDrive("Budget");
    await waitFor(() => expect(screen.getByText("second.txt")).toBeTruthy());
    expect(send).not.toHaveBeenCalled();

    await act(async () => firstUpload.resolve({ signedId: "signed-first", uploadUrl: "/put" }));

    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(send).toHaveBeenCalledWith(
      ROOM,
      "With the file",
      expect.objectContaining({ attachmentSignedId: "signed-first", driveFileIds: ["roadmap"] }),
    );
    expect(input).toHaveProperty("value", "Typed while waiting");
    expect(screen.queryByText("first.txt")).toBeNull();
    expect(screen.getByText("second.txt")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Remove Roadmap" })).toBeNull();
    expect(screen.getByRole("button", { name: "Remove Budget" })).toBeTruthy();
  });
});

describe("a Drive grant finishing after send", () => {
  it("adds only the new file to the next draft after the submitted upload finishes", async () => {
    const upload = Promise.withResolvers<{ signedId: string; uploadUrl: string }>();
    const granted = Promise.withResolvers<Awaited<ReturnType<typeof actions.drive.share>>>();
    serveDrive();
    vi.spyOn(actions.drive, "recipients").mockResolvedValue({
      recipients: [{ id: 2, name: "Maya", email: "maya@example.com" }],
    });
    vi.spyOn(actions.drive, "share").mockReturnValue(granted.promise);
    vi.spyOn(actions.messages, "startUpload").mockReturnValue(upload.promise);
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);
    vi.stubGlobal(
      "XMLHttpRequest",
      class {
        status = 204;
        upload = { onprogress: null };
        onload: (() => void) | null = null;
        onerror = null;
        onabort = null;
        open() {}
        setRequestHeader() {}
        abort() {}
        send() {
          queueMicrotask(() => this.onload?.());
        }
      },
    );
    const { container } = render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });
    const picker = container.querySelector<HTMLInputElement>('input[type="file"]');

    if (picker === null) throw new Error("no file input");
    fireEvent.change(picker, { target: { files: [new File(["bytes"], "pending.txt")] } });
    await attachDrive("Roadmap");
    fireEvent.change(input, { target: { value: "Submitted with A" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(send).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Attach and more" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "From Google Drive" }));
    fireEvent.click(await screen.findByRole("option", { name: /Budget/ }));
    fireEvent.click(await screen.findByRole("checkbox", { name: /Maya/ }));
    fireEvent.click(screen.getByRole("button", { name: "Grant view access and attach" }));
    await act(async () => upload.resolve({ signedId: "signed-pending", uploadUrl: "/put" }));
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(send).toHaveBeenCalledWith(
      ROOM,
      "Submitted with A",
      expect.objectContaining({ driveFileIds: ["roadmap"] }),
    );
    expect(screen.queryByRole("button", { name: "Remove Roadmap" })).toBeNull();
    await act(async () =>
      granted.resolve({
        outcome: "shared",
        fileId: "budget",
        blocked: null,
        changedIds: [],
        recipients: [],
        results: [],
      }),
    );
    expect(await screen.findByRole("button", { name: "Remove Budget" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Remove Roadmap" })).toBeNull();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(send).toHaveBeenLastCalledWith(
      ROOM,
      "",
      expect.objectContaining({ driveFileIds: ["budget"] }),
    );
  });
});

describe("what an automatic reload would drop", () => {
  it("holds reloads off while the composer has Drive files, until the last is removed", async () => {
    serveDrive();
    render(<Composer roomId={ROOM} placeholder="Message" />);

    expect(autoReloadBlockers()).toBe(0);

    await attachDrive("Roadmap");
    await attachDrive("Budget");

    expect(autoReloadBlockers()).toBe(1);

    fireEvent.click(screen.getByRole("button", { name: "Remove Roadmap" }));

    expect(autoReloadBlockers()).toBe(1);

    fireEvent.click(screen.getByRole("button", { name: "Remove Budget" }));

    expect(autoReloadBlockers()).toBe(0);
  });

  it("holds reloads off while it replies to a message, and lets go when it closes", () => {
    const quoted = messageFixture(9, ROOM);

    store.setState({ messages: { [quoted.id]: quoted } });
    render(<Composer roomId={ROOM} placeholder="Message" />);

    expect(autoReloadBlockers()).toBe(0);

    act(() => startReply(quoted));

    expect(autoReloadBlockers()).toBe(1);

    act(() => cancelReply(draftKey(ROOM, null)));

    expect(autoReloadBlockers()).toBe(0);

    act(() => startReply(quoted));
    cleanup();

    expect(autoReloadBlockers()).toBe(0);
  });

  it("holds reloads off while a new thread's first message has a sticker picked", async () => {
    resetStickers();
    vi.spyOn(composerActions, "stickerCatalog").mockResolvedValue({
      stickers: [
        {
          id: 1,
          name: "Wave",
          description: "Wave sticker",
          tags: "hello",
          imageUrl: "/stickers/1",
          stillUrl: "/stickers/1",
          animated: false,
          uploaderId: 1,
          createdAt: "2026-10-12T12:00:00Z",
          updatedAt: "2026-10-12T12:00:00Z",
        },
      ],
      capacity: 60,
    });
    render(<Composer roomId={ROOM} placeholder="Message" onSubmit={() => Promise.resolve()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sticker" }));

    const picker = await screen.findByRole("dialog", { name: "Send a sticker" });

    expect(autoReloadBlockers()).toBe(0);

    fireEvent.click(within(picker).getByRole("option", { name: "Wave" }));

    expect(await screen.findByRole("button", { name: "Remove Wave sticker" })).toBeTruthy();
    expect(autoReloadBlockers()).toBe(1);

    fireEvent.click(screen.getByRole("button", { name: "Remove Wave sticker" }));

    expect(autoReloadBlockers()).toBe(0);
  });

  it("holds nothing for text alone, which the draft keeps", () => {
    render(<Composer roomId={ROOM} placeholder="Message" />);
    fireEvent.change(screen.getByRole("textbox", { name: "Message" }), {
      target: { value: "Half a message" },
    });

    expect(autoReloadBlockers()).toBe(0);
  });
});

describe("Drive submissions", () => {
  it("sends a Drive file without text while the latest page is loading", async () => {
    const latest = Promise.withResolvers<void>();

    serveDrive();
    vi.spyOn(actions, "jumpToPresent").mockReturnValue(latest.promise);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    render(<Composer roomId={ROOM} placeholder="Message" />);
    await attachDrive("Roadmap");
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Message" }), { key: "Enter" });

    expect(send).toHaveBeenCalledExactlyOnceWith(
      ROOM,
      "",
      expect.objectContaining({ driveFileIds: ["roadmap"], reply: null }),
    );
    expect(screen.queryByRole("button", { name: "Remove Roadmap" })).toBeNull();
    await act(async () => latest.resolve());
  });

  it("keeps a Drive file added while a new thread's first send is in flight", async () => {
    const sent = Promise.withResolvers<void>();
    const submit = vi.fn(() => sent.promise);

    serveDrive();
    render(<Composer roomId={ROOM} placeholder="Message" onSubmit={submit} />);
    const input = screen.getByRole("textbox", { name: "Message" });

    fireEvent.change(input, { target: { value: "First reply" } });
    await attachDrive("Roadmap");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(submit).toHaveBeenCalledExactlyOnceWith({
      markdown: "First reply",
      attachmentSignedId: null,
      attachmentSignedIds: [],
      attachmentSpoilers: [],
      driveFileIds: ["roadmap"],
      stickerId: null,
    });
    await attachDrive("Budget");
    await act(async () => sent.resolve());

    expect(input).toHaveProperty("value", "");
    expect(screen.queryByRole("button", { name: "Remove Roadmap" })).toBeNull();
    expect(screen.getByRole("button", { name: "Remove Budget" })).toBeTruthy();
  });
});

const remind = {
  name: "remind",
  description: "Set a reminder",
  argHint: "<when> <text>",
  takesArguments: true,
  agentName: null,
  optionSchema: null,
};

describe("a slash command that fails", () => {
  it.each([
    ["errors", () => Promise.resolve({ status: "error" as const, message: "Bad time" })],
    ["can't run", () => Promise.reject(new Error("Offline"))],
  ])("keeps a draft typed while it ran when it %s", async (_label, outcome) => {
    const gate = Promise.withResolvers<void>();

    vi.spyOn(composerActions, "slashCommands").mockResolvedValue([remind]);

    const run = vi
      .spyOn(composerActions, "runSlashCommand")
      .mockImplementation(() => gate.promise.then(outcome));

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });

    fireEvent.change(input, { target: { value: "/remind tomorrow lunch" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(run).toHaveBeenCalledTimes(1));
    expect(input).toHaveProperty("value", "");

    fireEvent.change(input, { target: { value: "Something newer" } });
    await act(async () => gate.resolve());

    expect(input).toHaveProperty("value", "Something newer");
    expect(readDraft(draftKey(ROOM, null))).toBe("Something newer");
  });

  it("puts the command back when nothing was typed while it ran", async () => {
    vi.spyOn(composerActions, "slashCommands").mockResolvedValue([remind]);
    vi.spyOn(composerActions, "runSlashCommand").mockResolvedValue({
      status: "error",
      message: "Bad time",
    });

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });

    fireEvent.change(input, { target: { value: "/remind tomorrow lunch" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => expect(input).toHaveProperty("value", "/remind tomorrow lunch"));
  });
});

describe("several files in one send", () => {
  function landUploads() {
    vi.spyOn(actions.messages, "startUpload").mockImplementation((body) =>
      Promise.resolve({ signedId: `signed-${body.filename}`, uploadUrl: "/put" }),
    );
    vi.stubGlobal(
      "XMLHttpRequest",
      class {
        status = 204;
        upload = { onprogress: null };
        onload: (() => void) | null = null;
        onerror = null;
        onabort = null;
        open() {}
        setRequestHeader() {}
        abort() {}
        send() {
          queueMicrotask(() => this.onload?.());
        }
      },
    );
  }

  function picker(container: HTMLElement): HTMLInputElement {
    const input = container.querySelector<HTMLInputElement>('input[type="file"]');

    if (input === null) throw new Error("no file input");

    return input;
  }

  it("hands every uploaded file to a thread-start submission", async () => {
    landUploads();
    const submit = vi.fn(async () => {});
    const { container } = render(<Composer roomId={ROOM} onSubmit={submit} placeholder="Reply…" />);

    fireEvent.change(picker(container), {
      target: {
        files: [
          new File(["one"], "one.txt"),
          new File(["two"], "two.txt"),
          new File(["three"], "three.txt"),
        ],
      },
    });
    await waitFor(() => expect(container.querySelectorAll('[data-phase="done"]')).toHaveLength(3));
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Reply…" }), { key: "Enter" });
    await waitFor(() =>
      expect(submit).toHaveBeenCalledExactlyOnceWith({
        markdown: "",
        attachmentSignedId: null,
        attachmentSignedIds: ["signed-one.txt", "signed-two.txt", "signed-three.txt"],
        attachmentSpoilers: [false, false, false],
        driveFileIds: [],
        stickerId: null,
      }),
    );
  });

  it("posts the text and every file as one message", async () => {
    landUploads();
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);
    const { container } = render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });

    await act(async () => {
      fireEvent.change(picker(container), {
        target: { files: ["a.txt", "b.txt", "c.txt"].map((name) => new File(["bytes"], name)) },
      });
    });
    fireEvent.change(input, { target: { value: "Three files" } });
    await waitFor(() => expect(screen.getAllByText(/TXT · 5 bytes/)).toHaveLength(3));
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(send).toHaveBeenCalledWith(
      ROOM,
      "Three files",
      expect.objectContaining({
        attachmentSignedId: null,
        attachmentSignedIds: ["signed-a.txt", "signed-b.txt", "signed-c.txt"],
        attachments: [
          expect.objectContaining({ filename: "a.txt" }),
          expect.objectContaining({ filename: "b.txt" }),
          expect.objectContaining({ filename: "c.txt" }),
        ],
      }),
    );
    expect(screen.queryByRole("list", { name: "Attachments" })).toBeNull();
  });

  it("holds the send while a file has failed, until it's removed", async () => {
    landUploads();
    vi.spyOn(actions.messages, "startUpload").mockImplementation((body) =>
      body.filename === "bad.txt"
        ? Promise.reject(new Error("Network down"))
        : Promise.resolve({ signedId: `signed-${body.filename}`, uploadUrl: "/put" }),
    );
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);
    const { container } = render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });

    await act(async () => {
      fireEvent.change(picker(container), {
        target: { files: ["good.txt", "bad.txt"].map((name) => new File(["bytes"], name)) },
      });
    });
    await screen.findByRole("button", { name: "Retry bad.txt" });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(send).not.toHaveBeenCalled();
    expect(toastSnapshot().at(-1)?.title).toBe("A file didn't upload");

    fireEvent.click(screen.getByRole("button", { name: "Remove bad.txt" }));
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(send).toHaveBeenCalledWith(
      ROOM,
      "",
      expect.objectContaining({ attachmentSignedId: "signed-good.txt" }),
    );
  });

  it("says how many files didn't fit under the cap", async () => {
    landUploads();
    const { container } = render(<Composer roomId={ROOM} placeholder="Message" />);

    await act(async () => {
      fireEvent.change(picker(container), {
        target: {
          files: Array.from({ length: 12 }, (_, index) => new File(["bytes"], `f${index}.txt`)),
        },
      });
    });

    expect(screen.getAllByRole("listitem")).toHaveLength(10);
    expect(toastSnapshot().at(-1)).toMatchObject({
      title: "A message holds up to 10 files",
      description: "2 files weren't added. Send these, then add the rest.",
    });
  });
});

it("schedules two uploaded files in tray order without requiring text", async () => {
  vi.spyOn(actions.messages, "startUpload").mockImplementation(async (body) => ({
    signedId: `signed-${body.filename}`,
    uploadUrl: "/put",
  }));
  vi.stubGlobal(
    "XMLHttpRequest",
    class {
      status = 204;
      upload = { onprogress: null };
      onload: (() => void) | null = null;
      onerror = null;
      onabort = null;
      open() {}
      setRequestHeader() {}
      abort() {}
      send() {
        queueMicrotask(() => this.onload?.());
      }
    },
  );
  const create = vi.spyOn(actions.scheduled, "create").mockRejectedValue(new Error("Keep draft"));
  const { container } = render(<Composer roomId={ROOM} />);
  const picker = container.querySelector<HTMLInputElement>('input[type="file"]');

  if (picker === null) throw new Error("no file input");
  fireEvent.change(picker, {
    target: { files: [new File(["one"], "one.txt"), new File(["two"], "two.txt")] },
  });
  await waitFor(() => expect(container.querySelectorAll('[data-phase="done"]')).toHaveLength(2));
  fireEvent.click(screen.getByRole("button", { name: "Schedule message" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: /In 1 hour/ }));
  await waitFor(() =>
    expect(create).toHaveBeenCalledWith(
      ROOM,
      expect.objectContaining({
        markdownSource: "",
        attachmentSignedIds: ["signed-one.txt", "signed-two.txt"],
      }),
    ),
  );
  expect(screen.getByRole("button", { name: "Remove one.txt" })).toBeDefined();
});

describe("mention highlighting in the composer", () => {
  it("highlights picked mentions in the mirror backdrop while keeping typed @names plain", async () => {
    Element.prototype.scrollIntoView = () => undefined;
    vi.spyOn(composerActions, "suggestUsers").mockResolvedValue([
      { user: userFixture(14, "Jordan Chanski"), mentionToken: "<@14>" },
    ]);

    const { container } = render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    fireEvent.focus(input);
    fireEvent.change(input, {
      target: { value: "Hi @Manual and @jo", selectionStart: 18, selectionEnd: 18 },
    });
    expect(container.querySelectorAll("mark.composer-mention-highlight")).toHaveLength(0);

    fireEvent.click(await screen.findByRole("option", { name: "Jordan Chanski" }));
    expect(input.value).toBe("Hi @Manual and @Jordan Chanski ");
    const marks = [...container.querySelectorAll("mark.composer-mention-highlight")];

    expect(marks.map((mark) => mark.textContent)).toEqual(["@Jordan Chanski"]);
  });
});

describe("Enter-to-send preference in the composer", () => {
  it("leaves plain Enter for newlines and sends on Ctrl/Cmd+Enter when enterToSend is false", async () => {
    showAccountPreferences({ version: 1, enterToSend: false }, false);
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    const { container } = render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    fireEvent.change(input, { target: { value: "Line one" } });
    expect(container.querySelector(".composer-hint")?.textContent).toContain("send");

    fireEvent.keyDown(input, { key: "Enter" });
    expect(send).not.toHaveBeenCalled();

    fireEvent.keyDown(input, { key: "Enter", ctrlKey: true });
    await waitFor(() =>
      expect(send).toHaveBeenCalledExactlyOnceWith(ROOM, "Line one", expect.any(Object)),
    );

    fireEvent.change(input, { target: { value: "Line two" } });
    fireEvent.keyDown(input, { key: "Enter", metaKey: true });
    await waitFor(() => expect(send).toHaveBeenCalledTimes(2));
    expect(send).toHaveBeenLastCalledWith(ROOM, "Line two", expect.any(Object));
  });
});

function emitTextInput(
  input: HTMLTextAreaElement,
  value: string,
  inputType: string,
  selectionStart = value.length,
) {
  fireEvent(input, new InputEvent("beforeinput", { bubbles: true, inputType }));
  fireEvent.change(input, {
    target: { value, selectionStart, selectionEnd: selectionStart },
  });
}

describe("emoticon conversion in the composer", () => {
  it("converts live on trailing space, undoes on immediate Backspace, and converts trailing emoticons on submit", async () => {
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    emitTextInput(input, "hi :)", "insertText");
    emitTextInput(input, "hi :) ", "insertText");
    expect(input.value).toBe("hi 🙂 ");

    input.setSelectionRange(input.value.length, input.value.length);
    fireEvent.keyDown(input, { key: "Backspace" });
    expect(input.value).toBe("hi :) ");

    // Pressing Enter keeps the undone emoticon literal.
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(send).toHaveBeenCalledWith(ROOM, "hi :)", expect.any(Object)));

    // Typing a trailing emoticon without space converts on submit.
    emitTextInput(input, "thanks :)", "insertText");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(send).toHaveBeenLastCalledWith(ROOM, "thanks 🙂", expect.any(Object)),
    );
  });

  it("ignores pasted, composed, and redone spaces for live emoticon conversion", () => {
    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    emitTextInput(input, "thanks :)", "insertText");
    emitTextInput(input, "thanks :) ", "insertFromPaste");
    expect(input.value).toBe("thanks :) ");

    emitTextInput(input, "thanks :)", "deleteContentBackward");
    fireEvent.compositionStart(input);
    emitTextInput(input, "thanks :) ", "insertCompositionText");
    fireEvent.compositionEnd(input);
    expect(input.value).toBe("thanks :) ");

    emitTextInput(input, "thanks :)", "historyUndo");
    emitTextInput(input, "thanks :) ", "historyRedo");
    expect(input.value).toBe("thanks :) ");
  });

  it("reverts a live emoticon on soft-keyboard deleteContentBackward without Backspace keydown", async () => {
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    emitTextInput(input, "hi :)", "insertText");
    emitTextInput(input, "hi :) ", "insertText");
    expect(input.value).toBe("hi 🙂 ");

    emitTextInput(input, "hi 🙂", "deleteContentBackward", "hi 🙂".length);
    expect(input.value).toBe("hi :) ");

    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(send).toHaveBeenCalledWith(ROOM, "hi :)", expect.any(Object)));
  });

  it("keeps Backspace-undone emoticons literal across composer remounts", async () => {
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    const first = render(<Composer roomId={ROOM} placeholder="Message" />);
    const firstInput = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    emitTextInput(firstInput, "other :D", "insertText");
    emitTextInput(firstInput, "other :D ", "insertText");
    expect(firstInput.value).toBe("other 😄 ");

    firstInput.setSelectionRange(firstInput.value.length, firstInput.value.length);
    fireEvent.keyDown(firstInput, { key: "Backspace" });
    expect(firstInput.value).toBe("other :D ");
    first.unmount();

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const remounted = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    expect(remounted.value).toBe("other :D ");
    fireEvent.keyDown(remounted, { key: "Enter" });
    await waitFor(() => expect(send).toHaveBeenCalledWith(ROOM, "other :D", expect.any(Object)));
  });

  it("sends the same emoticon conversion to preview as it sends on submit", async () => {
    const preview = vi.spyOn(composerActions, "preview").mockResolvedValue("<p>thanks 🙂</p>");

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    emitTextInput(input, "thanks :)", "insertText");
    fireEvent.click(screen.getByRole("button", { name: "Attach and more" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Preview message" }));

    await waitFor(() => expect(preview).toHaveBeenCalledWith(ROOM, "thanks 🙂"));

    emitTextInput(input, "thanks :) ", "insertText");
    expect(input.value).toBe("thanks 🙂 ");
    input.setSelectionRange(input.value.length, input.value.length);
    fireEvent.keyDown(input, { key: "Backspace" });
    expect(input.value).toBe("thanks :) ");

    await waitFor(() => expect(preview).toHaveBeenLastCalledWith(ROOM, "thanks :)"));
  });

  it("preserves leading indentation in preview to match send", async () => {
    const preview = vi
      .spyOn(composerActions, "preview")
      .mockResolvedValue("<pre><code>:)</code></pre>");

    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    emitTextInput(input, "    :)", "insertText");
    fireEvent.click(screen.getByRole("button", { name: "Attach and more" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Preview message" }));

    await waitFor(() => expect(preview).toHaveBeenCalledWith(ROOM, "    :)"));

    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(send).toHaveBeenCalledWith(ROOM, "    :)", expect.any(Object)));
  });

  it("respects autoConvertEmoticons: false", async () => {
    showAccountPreferences({ version: 1, autoConvertEmoticons: false }, false);
    vi.spyOn(actions, "jumpToPresent").mockResolvedValue(undefined);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);

    render(<Composer roomId={ROOM} placeholder="Message" />);
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });

    emitTextInput(input, "hi :)", "insertText");
    emitTextInput(input, "hi :) ", "insertText");
    expect(input.value).toBe("hi :) ");

    emitTextInput(input, "thanks :)", "insertText");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(send).toHaveBeenCalledWith(ROOM, "thanks :)", expect.any(Object)));
  });
});

describe("group mention confirmation", () => {
  function compose() {
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);
    render(<Composer roomId={ROOM} />);
    const input = screen.getByRole("textbox");
    fireEvent.change(input, { target: { value: "Heads up @channel now" } });

    return { input, send };
  }

  it.each(["Heads up", "mail a@here.com", String.raw`\@here`])(
    "sends %s without asking for an audience",
    (source) => {
      const check = vi.spyOn(composerActions, "checkGroupMentions");
      const { input, send } = compose();
      fireEvent.change(input, { target: { value: source } });
      fireEvent.keyDown(input, { key: "Enter" });
      expect(send).toHaveBeenCalledOnce();
      expect(check).not.toHaveBeenCalled();
    },
  );
  it.each([
    { kinds: ["agents"], audience: "agents" },
    { kinds: ["myagents", "agents"], audience: "agents" },
    { kinds: ["humans"], audience: "people" },
    { kinds: ["agents", "channel"], audience: "recipients" },
  ])("names the audience for $kinds", async ({ kinds, audience }) => {
    vi.spyOn(composerActions, "checkGroupMentions").mockResolvedValue({
      kinds,
      count: 6,
      confirm: true,
    });
    const { input } = compose();
    fireEvent.change(input, { target: { value: kinds.map((kind) => `@${kind}`).join(" ") } });
    fireEvent.keyDown(input, { key: "Enter" });
    await screen.findByRole("alertdialog", { name: `Notify 6 ${audience}?` });
  });

  it("uses the server decision for five people", async () => {
    vi.spyOn(composerActions, "checkGroupMentions").mockResolvedValue({
      kinds: ["channel"],
      count: null,
      confirm: false,
    });
    const { input, send } = compose();
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(send).toHaveBeenCalledOnce());
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });
  it("keeps the draft, attachment and reply on cancel and sends once after confirmation", async () => {
    const check = vi.spyOn(composerActions, "checkGroupMentions").mockResolvedValue({
      kinds: ["channel"],
      count: 6,
      confirm: true,
    });

    const { send } = compose();
    serveDrive();
    await attachDrive("Roadmap");
    act(() => {
      store.setState((state) => ({
        messages: { ...state.messages, 99: messageFixture(99, ROOM) },
      }));
      startReply({ id: 99, roomId: ROOM, threadId: null });
    });
    const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    input.setSelectionRange(input.value.length, input.value.length);
    fireEvent.select(input);
    const reply = snapshotReply(draftKey(ROOM, null));
    fireEvent.keyDown(input, { key: "Enter" });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(check).toHaveBeenCalledOnce();
    await screen.findByRole("alertdialog", { name: "Notify 6 people?" });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(send).not.toHaveBeenCalled();
    expect(input).toHaveProperty("value", "Heads up @channel now");
    expect(screen.getByRole("button", { name: "Remove Roadmap" })).toBeTruthy();
    expect(snapshotReply(draftKey(ROOM, null))).toEqual(reply);
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    const dialog = await screen.findByRole("alertdialog", { name: "Notify 6 people?" });
    const confirm = dialog.querySelector<HTMLButtonElement>("[data-autofocus]");

    if (confirm === null) throw new Error("missing confirmation");
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    await waitFor(() => expect(send).toHaveBeenCalled());
    await act(async () => {});
    expect(send).toHaveBeenCalledOnce();
  });
  it("asks again for a new send when a successful submit kept a newer draft", async () => {
    const check = vi
      .spyOn(composerActions, "checkGroupMentions")
      .mockResolvedValue({ kinds: ["channel"], count: 6, confirm: true });

    const sent = Promise.withResolvers<void>();
    const submit = vi.fn(() => sent.promise);
    render(<Composer roomId={ROOM} onSubmit={submit} placeholder="Message" />);
    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "First @channel message" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    const dialog = await screen.findByRole("alertdialog", { name: "Notify 6 people?" });
    const confirm = dialog.querySelector<HTMLButtonElement>("[data-autofocus]");

    if (confirm === null) throw new Error("missing confirmation");
    fireEvent.click(confirm);
    await waitFor(() => expect(submit).toHaveBeenCalledOnce());
    fireEvent.change(input, { target: { value: "A newer draft" } });
    await act(async () => sent.resolve());
    expect(input).toHaveProperty("value", "A newer draft");
    fireEvent.change(input, { target: { value: "First @channel message" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => expect(check).toHaveBeenCalledTimes(2));
    await screen.findByRole("alertdialog", { name: "Notify 6 people?" });
    expect(submit).toHaveBeenCalledOnce();
  });
  it("asks about what a slash command posts, and not about one that posts nothing", async () => {
    vi.spyOn(composerActions, "slashCommands").mockResolvedValue([
      { ...remind, name: "me" },
      { ...remind, name: "remind" },
      { ...remind, name: "status" },
    ]);

    const run = vi
      .spyOn(composerActions, "runSlashCommand")
      .mockResolvedValue({ status: "ephemeral", message: "Done" });

    const check = vi
      .spyOn(composerActions, "checkGroupMentions")
      .mockResolvedValue({ kinds: ["everyone"], count: 6, confirm: true });

    const { input } = compose();
    fireEvent.change(input, { target: { value: "    /me @everyone now" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await screen.findByRole("alertdialog", { name: "Notify 6 people?" });
    expect(check).toHaveBeenCalledWith(ROOM, null, "@everyone now", null, null, "me");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(run).not.toHaveBeenCalled();
    fireEvent.change(input, { target: { value: "/remind in 5 minutes @everyone" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await screen.findByRole("alertdialog", { name: "Notify 6 people?" });
    expect(check).toHaveBeenLastCalledWith(
      ROOM,
      null,
      "in 5 minutes @everyone",
      null,
      null,
      "remind",
    );
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(run).not.toHaveBeenCalled();
    // The time ends at the @, so what's posted starts with it.
    fireEvent.change(input, { target: { value: "/remind tomorrow@everyone" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await screen.findByRole("alertdialog", { name: "Notify 6 people?" });
    expect(check).toHaveBeenLastCalledWith(ROOM, null, "tomorrow@everyone", null, null, "remind");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(run).not.toHaveBeenCalled();
    // A status posts nothing.
    fireEvent.change(input, { target: { value: "/status 🚂 off to see @everyone" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => expect(run).toHaveBeenCalledOnce());
    expect(check).toHaveBeenCalledTimes(3);
  });
  it("schedules once however often a time is picked while the first request is out", async () => {
    vi.spyOn(composerActions, "checkGroupMentions").mockResolvedValue({
      kinds: ["channel"],
      count: 6,
      confirm: true,
    });
    const created = Promise.withResolvers<ScheduledMessage>();
    const create = vi.spyOn(actions.scheduled, "create").mockReturnValue(created.promise);
    compose();
    const openMenu = () => screen.getByRole("button", { name: "Schedule message" });
    fireEvent.click(openMenu());
    fireEvent.click(await screen.findByRole("menuitem", { name: /Tomorrow/ }));
    const dialog = await screen.findByRole("alertdialog", { name: "Notify 6 people?" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Schedule" }));
    await waitFor(() => expect(create).toHaveBeenCalledOnce());
    fireEvent.click(openMenu());
    fireEvent.click(await screen.findByRole("menuitem", { name: /Tomorrow/ }));
    await act(async () => {});
    expect(create).toHaveBeenCalledOnce();
    // A failed one can be tried again, without asking again.
    await act(async () => created.reject(new Error("Keep the draft")));
    fireEvent.click(screen.queryByRole("menuitem", { name: /Tomorrow/ }) ?? openMenu());
    await waitFor(() => expect(create).toHaveBeenCalledTimes(2));
  });
  it("picks the group on a quick Enter after its last letter, not who was highlighted", async () => {
    vi.spyOn(composerActions, "suggestUsers").mockResolvedValue([
      { user: userFixture(14, "Theresa"), mentionToken: "<@14>" },
    ]);
    Element.prototype.scrollIntoView = () => undefined;
    const { input } = compose();
    fireEvent.focus(input);
    fireEvent.change(input, { target: { value: "@her" } });
    await screen.findByRole("option", { name: /Theresa/ });
    fireEvent.change(input, { target: { value: "@here" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(input).toHaveProperty("value", "@here ");
  });
  it("says the message wasn't sent when its author left before the check came back", async () => {
    const answer = Promise.withResolvers<GroupMentionCheck>();
    vi.spyOn(composerActions, "checkGroupMentions").mockReturnValue(answer.promise);
    const send = vi.spyOn(actions, "send").mockImplementation(() => undefined);
    const view = render(<Composer roomId={ROOM} />);
    const input = screen.getByRole("textbox");
    fireEvent.change(input, { target: { value: "Heads up @channel now" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(input).toHaveProperty("readOnly", true);
    expect(view.container.querySelector(".composer-held")?.hasAttribute("inert")).toBe(true);
    view.unmount();
    await act(async () => answer.resolve({ kinds: ["channel"], count: 6, confirm: true }));
    expect(send).not.toHaveBeenCalled();
    expect(toastSnapshot().map((entry) => entry.title)).toContain("Your message wasn't sent");
  });
  it("keeps the draft and its reply as they were submitted while they're checked", async () => {
    const answer = Promise.withResolvers<GroupMentionCheck>();
    vi.spyOn(composerActions, "checkGroupMentions").mockReturnValue(answer.promise);
    const { input, send } = compose();
    act(() => {
      store.setState((state) => ({
        messages: { ...state.messages, 99: messageFixture(99, ROOM) },
      }));
      startReply({ id: 99, roomId: ROOM, threadId: null });
    });
    fireEvent.keyDown(input, { key: "Enter" });
    fireEvent.keyDown(input, { key: "b", ctrlKey: true });
    fireEvent.keyDown(input, { key: "Escape" });
    fireEvent.click(screen.getByRole("button", { name: "Bold" }));
    fireEvent.paste(input, {
      clipboardData: { files: [new File(["late"], "late.txt")], getData: () => "" },
    });
    expect(input).toHaveProperty("value", "Heads up @channel now");
    expect(snapshotReply(draftKey(ROOM, null)).target?.messageId).toBe(99);
    expect(screen.queryByText("late.txt")).toBeNull();
    await act(async () => answer.resolve({ kinds: ["channel"], count: null, confirm: false }));
    await waitFor(() => expect(send).toHaveBeenCalledOnce());
    expect(input).toHaveProperty("value", "");
  });
  it("schedules nothing when the time picker is closed during the check", async () => {
    const answer = Promise.withResolvers<GroupMentionCheck>();
    const check = vi.spyOn(composerActions, "checkGroupMentions").mockReturnValue(answer.promise);
    const create = vi.spyOn(actions.scheduled, "create");
    await import("./schedule/custom-time-dialog.tsx");
    compose();
    fireEvent.click(screen.getByRole("button", { name: "Schedule message" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: /Custom time/ }));
    const picker = await screen.findByRole("dialog", { name: "Schedule message" });
    fireEvent.click(within(picker).getByRole("button", { name: "Schedule" }));
    fireEvent.click(within(picker).getByRole("button", { name: "Cancel" }));
    // Closing gives the check up at once: scheduling again asks again, whatever it answers.
    await act(async () => {});
    fireEvent.click(screen.getByRole("button", { name: "Schedule message" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: /Tomorrow/ }));
    expect(check).toHaveBeenCalledTimes(2);
    await act(async () => answer.resolve({ kinds: ["channel"], count: 6, confirm: true }));
    await screen.findByRole("alertdialog", { name: "Notify 6 people?" });
    expect(create).not.toHaveBeenCalled();
  });
  it("asks without a number when the check fails", async () => {
    vi.spyOn(composerActions, "checkGroupMentions").mockRejectedValue(new Error("offline"));
    const { input, send } = compose();
    fireEvent.keyDown(input, { key: "Enter" });
    await screen.findByRole("alertdialog", { name: "Notify people?" });
    expect(send).not.toHaveBeenCalled();
  });
  it("names agents when the check fails on an agent-only mention", async () => {
    vi.spyOn(composerActions, "checkGroupMentions").mockRejectedValue(new Error("offline"));
    const { input, send } = compose();
    fireEvent.change(input, { target: { value: "Heads up @agents now" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await screen.findByRole("alertdialog", { name: "Notify agents?" });
    expect(send).not.toHaveBeenCalled();
  });
});
