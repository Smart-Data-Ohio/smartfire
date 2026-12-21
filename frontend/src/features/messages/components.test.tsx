import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterContextProvider,
} from "@tanstack/react-router";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { SEED_IDS } from "../../../mock/server.ts";
import { messageFixture, pageFixture, userFixture } from "../../api/testing.ts";
import type { Me } from "../../gen/Me.ts";
import { showAccountPreferences } from "../../lib/appearance.ts";
import { loadEmojiData } from "../../lib/emoji/data.ts";
import { recordRecentEmoji, resetRecentEmoji } from "../../lib/emoji/recent.ts";
import type { MessageDTO } from "../../store/model.ts";
import { mutations, store } from "../../store/store.ts";
import { composerActions } from "../../sync/composer-actions.ts";
import { actions } from "../../sync/runtime.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { MessageRow } from "../room/message-row.tsx";
import { editLastOwnMessage, lastEditableMessage } from "./edit-last.ts";
import { editingId, stopEditing } from "./editing-store.ts";
import { ReplyQuote } from "./message-content.tsx";
import { editorKeyAction, MessageEditor } from "./message-editor.tsx";
import { ReactionsRow } from "./reactions.tsx";

// The real actions run against the in-memory mock backend through stubbed fetch.
let network: MockNetwork;

const ROOM = SEED_IDS.rooms.quiet;

const VIEWER = SEED_IDS.viewer;

let posted = 0;

function headers() {
  return { "Content-Type": "application/json", "X-CSRF-Token": network.server.csrfToken() };
}

/** Posts a message as the viewer and puts it in the store, as the timeline would have it. */
async function post(markdown: string): Promise<MessageDTO> {
  posted += 1;

  const response = await fetch(`/api/v1/rooms/${ROOM}/messages`, {
    method: "POST",
    headers: headers(),
    body: JSON.stringify({
      clientMessageId: `components-${posted}`,
      markdownSource: markdown,
      replyToMessageId: null,
      replyNotifyAuthor: null,
    }),
  });

  const message: MessageDTO = await response.json();

  mutations.applyPage(ROOM, pageFixture([message]), "replace");

  return message;
}

function current(id: number): MessageDTO | undefined {
  return store.getState().messages[id];
}

beforeAll(() => {
  network = installMockNetwork();

  const meta = document.createElement("meta");

  meta.name = "csrf-token";
  meta.content = network.server.csrfToken();
  document.head.append(meta);

  // jsdom doesn't lay out, so it has no scrollIntoView; an opened editor scrolls itself into view.
  Element.prototype.scrollIntoView = () => undefined;
});

afterAll(() => network.restore());

beforeEach(async () => {
  // jsdom has no matchMedia; the motion helpers ask it about reduced motion.
  window.matchMedia = (query: string) => {
    const list = new EventTarget();

    return Object.assign(list, {
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
    });
  };

  const me: Me = await (await fetch("/api/v1/me")).json();

  mutations.reset();
  mutations.setMe(me);
  mutations.mergeUsers([userFixture(2, "Maya Okafor"), userFixture(3, "Theo Brandt")]);
  localStorage.removeItem("smartfire:emoji-recent");
  resetRecentEmoji();
  stopEditing();
});

it("offers the five latest distinct reactions on hover and posts the fifth", async () => {
  const user = userEvent.setup();
  const sent = await post("Ready to launch");

  const router = createRouter({
    routeTree: createRootRoute(),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  for (const content of ["✨", "🚀", "🍕", "👀", "🌈", "🌵", "👀"]) {
    recordRecentEmoji({ content, title: content, imageUrl: null });
  }

  render(
    <RouterContextProvider router={router}>
      <MessageRow message={sent} groupStart mentionsMe={false} focused={false} live={false} />
    </RouterContextProvider>,
  );
  await user.hover(screen.getByRole("article"));
  const quick = await screen.findAllByRole("button", { name: /^React with / });

  expect(quick.map((button) => button.textContent)).toEqual(["👀", "🌵", "🌈", "🍕", "🚀"]);
  fireEvent.click(screen.getByRole("button", { name: "React with 🚀" }));
  await waitFor(() =>
    expect(
      current(sent.id)?.reactions.find((entry) => entry.content === "🚀")?.reactorIds,
    ).toContain(VIEWER),
  );
});

describe("reaction pills", () => {
  const message = messageFixture(10, ROOM, {
    reactions: [
      { content: "🎉", title: "Party popper", imageUrl: null, reactorIds: [2, VIEWER] },
      { content: "🔥", title: "Fire", imageUrl: null, reactorIds: [3] },
    ],
    boosts: [
      { id: 1, boosterId: 2, content: "nice work", createdAt: "2026-10-06T00:00:00.000Z" },
      { id: 2, boosterId: VIEWER, content: "ship it", createdAt: "2026-10-06T00:00:01.000Z" },
    ],
  });

  it("shows counts, highlights the viewer's, and lists who reacted", () => {
    render(<ReactionsRow message={message} viewerId={VIEWER} canReact onAddReaction={() => {}} />);

    const party = screen.getByRole("button", {
      name: "Party popper: 2 reactions, including yours",
    });

    const fire = screen.getByRole("button", { name: "Fire: 1 reaction" });

    expect(party.getAttribute("aria-pressed")).toBe("true");
    expect(fire.getAttribute("aria-pressed")).toBe("false");
    expect(party.textContent).toContain("2");
  });

  it("plays an animated workspace icon, and shows its first frame under reduced motion", async () => {
    const icon = messageFixture(11, ROOM, {
      reactions: [
        { content: ":dance:", title: "Dance", imageUrl: "/icons/dance", reactorIds: [2] },
      ],
    });

    const { container } = render(
      <ReactionsRow message={icon} viewerId={VIEWER} canReact onAddReaction={() => {}} />,
    );

    const image = () => container.querySelector(".reaction-image")?.getAttribute("src");

    expect(image()).toBe("/icons/dance");

    document.documentElement.dataset.motion = "reduce";

    try {
      await waitFor(() => expect(image()).toBe("/icons/dance?still=1"));
    } finally {
      delete document.documentElement.dataset.motion;
    }
  });

  it("toggles a reaction on click", async () => {
    const user = userEvent.setup();
    const sent = await post("Launch is on");
    const shown = { ...sent, reactions: message.reactions };

    render(<ReactionsRow message={shown} viewerId={VIEWER} canReact onAddReaction={() => {}} />);
    await user.click(screen.getByRole("button", { name: "Fire: 1 reaction" }));

    await waitFor(() =>
      expect(
        current(sent.id)?.reactions.find((entry) => entry.content === "🔥")?.reactorIds,
      ).toContain(VIEWER),
    );
  });

  it("opens the picker from the add pill", async () => {
    const user = userEvent.setup();
    const added: HTMLElement[] = [];

    render(
      <ReactionsRow
        message={message}
        viewerId={VIEWER}
        canReact
        onAddReaction={(anchor) => added.push(anchor)}
      />,
    );
    await user.click(screen.getByRole("button", { name: "Add reaction" }));

    expect(added).toHaveLength(1);
    // Hovering the pill preloads the emoji catalogue; let that import land before teardown.
    await loadEmojiData();
  });

  it("lets the viewer take back their own boost, and only theirs", async () => {
    const user = userEvent.setup();
    const sent = await post("Beta is out");

    await fetch(`/api/v1/messages/${sent.id}/boosts`, {
      method: "POST",
      headers: headers(),
      body: JSON.stringify({ content: "ship it" }),
    });

    const boosted = await post("Beta is out, again");

    await fetch(`/api/v1/messages/${boosted.id}/boosts`, {
      method: "POST",
      headers: headers(),
      body: JSON.stringify({ content: "ship it" }),
    });

    const page = await (await fetch(`/api/v1/rooms/${ROOM}/messages`)).json();

    mutations.applyPage(ROOM, page, "replace");

    const withBoost = current(boosted.id);

    expect(withBoost?.boosts).toHaveLength(1);
    render(
      <ReactionsRow
        message={{
          ...(withBoost ?? boosted),
          boosts: [...message.boosts.slice(0, 1), ...(withBoost?.boosts ?? [])],
        }}
        viewerId={VIEWER}
        canReact
        onAddReaction={() => {}}
      />,
    );

    expect(screen.queryByRole("button", { name: /nice work/ })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Remove your boost “ship it”" }));
    await waitFor(() => expect(current(boosted.id)?.boosts).toHaveLength(0));
  });

  it("renders nothing without reactions or boosts, and no add pill when reacting isn't allowed", () => {
    const { container, rerender } = render(
      <ReactionsRow
        message={messageFixture(11, ROOM)}
        viewerId={VIEWER}
        canReact
        onAddReaction={() => {}}
      />,
    );

    expect(container.childElementCount).toBe(0);

    rerender(
      <ReactionsRow
        message={message}
        viewerId={VIEWER}
        canReact={false}
        onAddReaction={() => {}}
      />,
    );
    expect(screen.queryByRole("button", { name: "Add reaction" })).toBeNull();
  });
});

describe("editing in place", () => {
  it("keeps Enter and Escape in the mention search while the results refresh", async () => {
    const user = userEvent.setup();
    const message = await post("Hi");
    const close = vi.fn();

    const pending =
      Promise.withResolvers<Awaited<ReturnType<typeof composerActions.suggestUsers>>>();

    const suggest = vi
      .spyOn(composerActions, "suggestUsers")
      .mockResolvedValueOnce([{ user: userFixture(14, "Maya Okafor"), mentionToken: "<@14>" }])
      .mockReturnValue(pending.promise);

    try {
      render(<MessageEditor message={message} onClose={close} onRequestDelete={() => {}} />);
      const box = screen.getByRole("textbox", { name: "Edit message" });

      await user.type(box, " @ma");
      await screen.findByRole("option", { name: "Maya Okafor" });
      await user.keyboard("y{Enter}");
      expect(box).toHaveProperty("value", "Hi @Maya Okafor ");
      await user.keyboard("@da");
      await waitFor(() => expect(suggest).toHaveBeenCalledWith(ROOM, "da"));
      await user.keyboard("{Enter}{Escape}");
      await act(async () =>
        pending.resolve([{ user: userFixture(15, "Dawn"), mentionToken: "<@15>" }]),
      );
      expect(close).not.toHaveBeenCalled();
      expect(box).toHaveProperty("value", "Hi @Maya Okafor @da");
      expect(screen.queryByRole("option", { name: "Dawn" })).toBeNull();
      await user.keyboard("{Escape}");
      expect(close).toHaveBeenCalledOnce();
    } finally {
      suggest.mockRestore();
    }
  });

  it("adds the selected person's id alongside an existing mention before saving", async () => {
    const user = userEvent.setup();
    const message = await post(`Hello <@${SEED_IDS.users.maya}>`);
    const close = vi.fn();

    const suggest = vi.spyOn(composerActions, "suggestUsers").mockResolvedValue([
      { user: userFixture(123, "Twin"), mentionToken: "<@123>" },
      { user: userFixture(456, "Twin"), mentionToken: "<@456>" },
    ]);

    try {
      render(<MessageEditor message={message} onClose={close} onRequestDelete={() => {}} />);
      const box = screen.getByRole("textbox", { name: "Edit message" });

      await user.type(box, " @tw");
      expect(await screen.findAllByRole("option", { name: /Twin/ })).toHaveLength(2);
      expect(suggest).toHaveBeenCalledWith(ROOM, "tw");
      await user.keyboard("{ArrowDown}{Enter}");
      expect(box).toHaveProperty("value", "Hello @Maya Okafor @Twin ");
      expect(close).not.toHaveBeenCalled();
      await user.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(close).toHaveBeenCalledOnce());
      expect(current(message.id)?.markdownSource).toBe(`Hello <@${SEED_IDS.users.maya}> <@456>`);
    } finally {
      suggest.mockRestore();
    }
  });

  it("keeps stable mention tokens when the author edits surrounding text", async () => {
    const user = userEvent.setup();
    let closed = 0;
    const message = await post(`Hello <@${SEED_IDS.users.maya}>`);

    render(
      <MessageEditor message={message} onClose={() => (closed += 1)} onRequestDelete={() => {}} />,
    );
    const box = screen.getByRole("textbox", { name: "Edit message" });

    expect(box).toHaveProperty("value", "Hello @Maya Okafor");
    await user.type(box, " again{Enter}");
    await waitFor(() => expect(closed).toBe(1));
    expect(current(message.id)?.markdownSource).toBe(`Hello <@${SEED_IDS.users.maya}> again`);
    expect(current(message.id)?.bodyHtml).toContain(`data-user-id="${SEED_IDS.users.maya}"`);
  });

  it.each([
    { key: "b", shiftKey: false, source: "**<@14>**" },
    { key: "i", shiftKey: false, source: "_<@14>_" },
    { key: "x", shiftKey: true, source: "~~<@14>~~" },
    { key: "e", shiftKey: false, source: "`@Jon Dixon`" },
    { key: "u", shiftKey: true, source: "[@Jon Dixon](url)" },
  ])("formats a selected mention with Ctrl+$key", async ({ key, shiftKey, source }) => {
    const message = await post("<@14>");
    store.setState({ users: { 14: userFixture(14, "Jon Dixon") } });
    let closed = false;
    render(
      <MessageEditor
        message={message}
        onClose={() => {
          closed = true;
        }}
        onRequestDelete={() => {}}
      />,
    );
    const box = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Edit message" });
    box.setSelectionRange(0, box.value.length);
    fireEvent.keyDown(box, { key, ctrlKey: true, shiftKey });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(closed).toBe(true));
    expect(current(message.id)?.markdownSource).toBe(source);
  });

  it("keeps the second twin's id when the first mention is deleted in the message editor", async () => {
    const message = await post("<@123> <@456>");
    store.setState({ users: { 123: userFixture(123, "Twin"), 456: userFixture(456, "Twin") } });
    let closed = false;
    render(
      <MessageEditor
        message={message}
        onClose={() => {
          closed = true;
        }}
        onRequestDelete={() => {}}
      />,
    );
    const box = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Edit message" });
    box.setSelectionRange(0, 6);
    fireEvent(
      box,
      new InputEvent("beforeinput", { bubbles: true, inputType: "deleteContentBackward" }),
    );
    fireEvent.change(box, { target: { value: "@Twin", selectionStart: 0 } });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(closed).toBe(true));
    expect(current(message.id)?.markdownSource).toBe("<@456>");
  });

  it("hydrates users arriving before the first edit and preserves edits after that", async () => {
    const message = await post("Hi <@14>");
    store.setState({ users: {} });
    render(<MessageEditor message={message} onClose={() => {}} onRequestDelete={() => {}} />);
    const box = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Edit message" });
    expect(box.value).toBe("Hi <@14>");
    act(() => store.setState({ users: { 14: userFixture(14, "Jon Dixon") } }));
    expect(box.value).toBe("Hi @Jon Dixon");
    await userEvent.setup().type(box, " again");
    act(() => store.setState({ users: { 14: userFixture(14, "Changed") } }));
    expect(box.value).toBe("Hi @Jon Dixon again");
  });

  it("decides Enter, Shift+Enter and Esc like the composer", () => {
    const key = (name: string, change = {}) => ({
      key: name,
      shiftKey: false,
      altKey: false,
      metaKey: false,
      ctrlKey: false,
      ...change,
    });

    expect(editorKeyAction(key("Enter"))).toBe("save");
    expect(editorKeyAction(key("Enter", { shiftKey: true }))).toBeNull();
    expect(editorKeyAction(key("Enter", { altKey: true }))).toBeNull();
    expect(editorKeyAction(key("Enter", { metaKey: true }))).toBe("save");
    expect(editorKeyAction(key("Escape"))).toBe("cancel");
    expect(editorKeyAction(key("a"))).toBeNull();

    expect(editorKeyAction(key("Enter"), "modified")).toBeNull();
    expect(editorKeyAction(key("Enter", { shiftKey: true }), "modified")).toBeNull();
    expect(editorKeyAction(key("Enter", { ctrlKey: true }), "modified")).toBe("save");
    expect(editorKeyAction(key("Enter", { metaKey: true }), "modified")).toBe("save");
    expect(editorKeyAction(key("Escape"), "modified")).toBe("cancel");
  });

  it("highlights hydrated mentions, honors enterToSend: false, and converts emoticons on edit", async () => {
    try {
      showAccountPreferences({ version: 1, enterToSend: false }, false);
      let closed = 0;
      const message = await post(`Hello <@${SEED_IDS.users.maya}>`);

      const { container } = render(
        <MessageEditor
          message={message}
          onClose={() => (closed += 1)}
          onRequestDelete={() => {}}
        />,
      );

      const box = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Edit message" });
      const marks = [...container.querySelectorAll("mark.composer-mention-highlight")];

      expect(marks.map((mark) => mark.textContent)).toEqual(["@Maya Okafor"]);

      fireEvent.change(box, {
        target: {
          value: "Hello @Maya Okafor :)",
          selectionStart: "Hello @Maya Okafor :)".length,
        },
      });
      fireEvent.keyDown(box, { key: "Enter" });
      expect(closed).toBe(0);

      fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
      await waitFor(() => expect(closed).toBe(1));
      expect(current(message.id)?.markdownSource).toBe(`Hello <@${SEED_IDS.users.maya}> 🙂`);
    } finally {
      showAccountPreferences(null, false);
    }
  });

  it("does not convert an unchanged message's trailing emoticon after typing and reverting", async () => {
    const user = userEvent.setup();
    let closed = 0;
    const message = await post("original :)");
    const editSpy = vi.spyOn(actions.messages, "edit");

    try {
      render(
        <MessageEditor
          message={message}
          onClose={() => (closed += 1)}
          onRequestDelete={() => {}}
        />,
      );

      const box = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Edit message" });

      await user.type(box, "x{Backspace}");
      expect(box.value).toBe("original :)");

      await user.click(screen.getByRole("button", { name: "Save" }));
      expect(closed).toBe(1);
      expect(editSpy).not.toHaveBeenCalled();
      expect(current(message.id)?.markdownSource).toBe("original :)");
    } finally {
      editSpy.mockRestore();
    }
  });

  it("gates live emoticon conversion on typed input and undoes on soft-keyboard deleteContentBackward", async () => {
    let closed = 0;
    const message = await post("thanks :)");

    render(
      <MessageEditor message={message} onClose={() => (closed += 1)} onRequestDelete={() => {}} />,
    );

    const box = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Edit message" });

    // Paste, IME composition, and redo must not trigger live conversion.
    fireEvent(box, new InputEvent("beforeinput", { bubbles: true, inputType: "insertFromPaste" }));
    fireEvent.change(box, { target: { value: "thanks :) ", selectionStart: 10 } });
    expect(box.value).toBe("thanks :) ");

    fireEvent(
      box,
      new InputEvent("beforeinput", { bubbles: true, inputType: "deleteContentBackward" }),
    );
    fireEvent.change(box, { target: { value: "thanks :)", selectionStart: 9 } });

    fireEvent.compositionStart(box);
    fireEvent(
      box,
      new InputEvent("beforeinput", { bubbles: true, inputType: "insertCompositionText" }),
    );
    fireEvent.change(box, { target: { value: "thanks :) ", selectionStart: 10 } });
    fireEvent.compositionEnd(box);
    expect(box.value).toBe("thanks :) ");

    fireEvent(box, new InputEvent("beforeinput", { bubbles: true, inputType: "historyUndo" }));
    fireEvent.change(box, { target: { value: "thanks :)", selectionStart: 9 } });
    fireEvent(box, new InputEvent("beforeinput", { bubbles: true, inputType: "historyRedo" }));
    fireEvent.change(box, { target: { value: "thanks :) ", selectionStart: 10 } });
    expect(box.value).toBe("thanks :) ");

    // Typed space converts live, and soft-keyboard deleteContentBackward reverts it.
    fireEvent(
      box,
      new InputEvent("beforeinput", { bubbles: true, inputType: "deleteContentBackward" }),
    );
    fireEvent.change(box, { target: { value: "thanks :)", selectionStart: 9 } });
    fireEvent(box, new InputEvent("beforeinput", { bubbles: true, inputType: "insertText" }));
    fireEvent.change(box, { target: { value: "thanks :) ", selectionStart: 10 } });
    expect(box.value).toBe("thanks 🙂 ");

    fireEvent(
      box,
      new InputEvent("beforeinput", { bubbles: true, inputType: "deleteContentBackward" }),
    );
    fireEvent.change(box, { target: { value: "thanks 🙂", selectionStart: "thanks 🙂".length } });
    expect(box.value).toBe("thanks :) ");

    fireEvent(box, new InputEvent("beforeinput", { bubbles: true, inputType: "insertText" }));
    fireEvent.change(box, { target: { value: "thanks :) !", selectionStart: 11 } });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(closed).toBe(1));
    expect(current(message.id)?.markdownSource).toBe("thanks :) !");
  });

  it("saves the edited Markdown with Enter", async () => {
    const user = userEvent.setup();
    let closed = 0;
    const message = await post("Hello");

    render(
      <MessageEditor message={message} onClose={() => (closed += 1)} onRequestDelete={() => {}} />,
    );

    const box = screen.getByRole("textbox", { name: "Edit message" });

    expect(document.activeElement).toBe(box);
    await user.type(box, " there{Enter}");

    await waitFor(() => expect(closed).toBe(1));
    expect(current(message.id)?.markdownSource).toBe("Hello there");
    expect(current(message.id)?.editedAt).not.toBeNull();
  });

  it("closes without saving on Esc or on unchanged text, and asks before blanking", async () => {
    const user = userEvent.setup();
    let closed = 0;
    let deleteAsked = 0;
    const message = messageFixture(21, ROOM, { creatorId: VIEWER, markdownSource: "Keep" });

    render(
      <MessageEditor
        message={message}
        onClose={() => (closed += 1)}
        onRequestDelete={() => (deleteAsked += 1)}
      />,
    );

    const box = screen.getByRole("textbox", { name: "Edit message" });

    await user.type(box, "{Enter}");
    expect(closed).toBe(1);

    await user.type(box, "{Escape}");
    expect(closed).toBe(2);

    await user.clear(box);
    await user.type(box, "{Enter}");
    expect(deleteAsked).toBe(1);
    expect(closed).toBe(2);
  });

  it("loads the source of a rich-text-only message first", async () => {
    const sent = await post("From the server");
    const message = { ...sent, markdownSource: null };

    render(<MessageEditor message={message} onClose={() => {}} onRequestDelete={() => {}} />);

    expect(screen.getByRole("img", { name: "Loading the message" })).toBeTruthy();
    const box = await screen.findByRole("textbox", { name: "Edit message" });

    expect(box instanceof HTMLTextAreaElement ? box.value : null).toBe("From the server");
  });

  it("finds the viewer's newest editable message and opens it for the composer", () => {
    mutations.applyPage(
      ROOM,
      pageFixture([
        messageFixture(30, ROOM, { creatorId: VIEWER }),
        messageFixture(31, ROOM, { creatorId: VIEWER, systemNote: true }),
        messageFixture(32, ROOM, { creatorId: 2 }),
      ]),
      "replace",
    );

    const composer = document.createElement("textarea");

    document.body.append(composer);
    composer.focus();

    expect(lastEditableMessage(store.getState(), ROOM, null)?.id).toBe(30);
    act(() => {
      expect(editLastOwnMessage(ROOM)).toBe(true);
    });
    expect(editingId()).toBe(30);
    expect(stopEditing()).toBe(composer);
    expect(editLastOwnMessage(999)).toBe(false);
    composer.remove();
  });
});

describe("reply tombstones", () => {
  it("keeps the deleted-source label after the source id becomes null", () => {
    render(
      <ReplyQuote
        message={messageFixture(10, ROOM, {
          replyToMessageId: null,
          replyTargetDeletedAt: "2026-03-02T16:00:00.000Z",
        })}
      />,
    );
    expect(screen.getByText("Replying to a deleted message").textContent).toBe(
      "Replying to a deleted message",
    );
    expect(screen.queryByRole("link")).toBeNull();
  });

  it("leaves original messages without a reply header", () => {
    const { container } = render(<ReplyQuote message={messageFixture(10, ROOM)} />);
    expect(container.textContent).toBe("");
  });
});
