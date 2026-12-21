import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { SEED_IDS } from "../../../mock/server.ts";
import { userFixture } from "../../api/testing.ts";
import type { MessagePage } from "../../gen/MessagePage.ts";
import type { ScheduledMessage } from "../../gen/ScheduledMessage.ts";
import { store } from "../../store/store.ts";
import { composerActions } from "../../sync/composer-actions.ts";
import { actions } from "../../sync/runtime.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { snippet } from "../messages/message-content.tsx";
import { EditScheduledDialog } from "./edit-scheduled-dialog.tsx";
import { ScheduledRow } from "./scheduled-row.tsx";

const ITEM: ScheduledMessage = {
  id: 1,
  roomId: 12,
  threadId: null,
  replyToMessageId: null,
  replyTarget: null,
  attachments: [],
  markdownSource: "Hello",
  excerpt: "Hello",
  sendAt: new Date(2030, 9, 7, 9, 0).toISOString(),
  state: "pending",
  sendable: true,
  sentAt: null,
  sentMessageId: null,
  droppedAt: null,
  dropReason: null,
  createdAt: new Date(2026, 9, 6, 8, 0).toISOString(),
};

let network: MockNetwork;

beforeAll(() => {
  network = installMockNetwork();
});

afterAll(() => network.restore());

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("the scheduled message editor", () => {
  it("saves a newly picked mention in the scheduled message's room", async () => {
    Element.prototype.scrollIntoView = () => undefined;
    const user = userEvent.setup();
    const save = vi.fn(async () => {});

    const suggest = vi
      .spyOn(composerActions, "suggestUsers")
      .mockResolvedValue([{ user: userFixture(14, "Jon Dixon"), mentionToken: "<@14>" }]);

    render(<EditScheduledDialog item={ITEM} onClose={() => {}} onSave={save} />);
    const input = screen.getByRole("textbox", { name: "Message" });

    await user.type(input, " @jon");
    await user.click(await screen.findByRole("option", { name: /Jon Dixon/ }));
    expect(suggest).toHaveBeenCalledWith(ITEM.roomId, "jon");
    await user.keyboard("please review");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(save).toHaveBeenCalledWith(expect.any(Object), {
      markdownSource: "Hello <@14> please review",
    });
  });

  it("shows mention names and saves stable tokens when scheduled text is edited", async () => {
    const user = userEvent.setup();
    const save = vi.fn(async () => {});

    store.setState({ users: { 14: userFixture(14, "Jon Dixon") } });

    const { container } = render(
      <EditScheduledDialog
        item={{ ...ITEM, markdownSource: "Hello <@14>" }}
        onClose={() => undefined}
        onSave={save}
      />,
    );

    const input = screen.getByRole("textbox", { name: "Message" });

    expect(input).toHaveProperty("value", "Hello @Jon Dixon");
    expect(
      [...container.querySelectorAll("mark.composer-mention-highlight")].map(
        (mark) => mark.textContent,
      ),
    ).toEqual(["@Jon Dixon"]);
    await user.type(input, " again");
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(save).toHaveBeenCalledWith(expect.any(Object), { markdownSource: "Hello <@14> again" });
  });

  it("hydrates late users until the first text edit", async () => {
    store.setState({ users: {} });
    render(
      <EditScheduledDialog
        item={{ ...ITEM, markdownSource: "Hi <@14>" }}
        onClose={() => {}}
        onSave={async () => {}}
      />,
    );
    const box = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    expect(box.value).toBe("Hi <@14>");
    act(() => store.setState({ users: { 14: userFixture(14, "Jon Dixon") } }));
    expect(box.value).toBe("Hi @Jon Dixon");
    await userEvent.setup().type(box, " again");
    act(() => store.setState({ users: { 14: userFixture(14, "Changed") } }));
    expect(box.value).toBe("Hi @Jon Dixon again");
  });

  it("shows a stored reply excerpt without loading the target's timeline", () => {
    render(
      <ScheduledRow
        item={{
          ...ITEM,
          replyToMessageId: 55,
          replyTarget: {
            messageId: 55,
            roomId: ITEM.roomId,
            threadId: null,
            creatorId: 7,
            authorName: "Maya",
            excerpt: "Can you review the draft?",
            roomLabel: "general",
            createdAt: ITEM.createdAt,
          },
        }}
        conversation={null}
        now={Date.now()}
        motion={undefined}
        sending={false}
        handlers={{
          onEdit: () => {},
          onReschedule: () => {},
          onSendNow: () => {},
          onCancel: () => {},
          onView: () => {},
          onMenu: () => {},
        }}
      />,
    );
    expect(screen.getByText("Replying to Maya: Can you review the draft?")).toBeDefined();
  });

  it.each([
    { roomId: SEED_IDS.rooms.general, threadId: null },
    { roomId: SEED_IDS.rooms.design, threadId: SEED_IDS.threads.design },
  ])("chooses a reply inside room $roomId and thread $threadId", async ({ roomId, threadId }) => {
    const user = userEvent.setup();

    const path =
      threadId === null
        ? `/api/v1/rooms/${roomId}/messages`
        : `/api/v1/threads/${threadId}/messages`;

    const page: MessagePage = await (await fetch(path)).json();
    const target = page.messages.find((message) => !message.systemNote);

    if (target === undefined) throw new Error("Expected a reply candidate");
    const saved: unknown[] = [];
    render(
      <EditScheduledDialog
        item={{ ...ITEM, roomId, threadId }}
        onClose={() => undefined}
        onSave={async (_item, edit) => {
          saved.push(edit);
        }}
      />,
    );
    await user.click(screen.getByRole("button", { name: "Choose reply target" }));
    await screen.findAllByRole("option", {
      name: `${page.users.find((person) => person.id === target.creatorId)?.name ?? "Someone"}: ${snippet(target)}`,
    });
    await user.selectOptions(screen.getByLabelText("Reply target"), String(target.id));
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(saved).toEqual([{ replyToMessageId: target.id }]);
  });

  it("clears a reply without changing the message or send time", async () => {
    const user = userEvent.setup();
    const saved: unknown[] = [];
    render(
      <EditScheduledDialog
        item={{ ...ITEM, sendAt: "2020-01-01T09:00:00.000Z", replyToMessageId: 55 }}
        onClose={() => undefined}
        onSave={async (_item, edit) => {
          saved.push(edit);
        }}
      />,
    );
    await user.click(screen.getByRole("button", { name: "Clear reply" }));
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(saved).toEqual([{ replyToMessageId: null }]);
  });

  it("keeps its earliest time current while it stays open", () => {
    vi.useFakeTimers({
      toFake: ["setInterval", "clearInterval", "Date"],
      now: new Date(2026, 9, 6, 12, 0, 10),
    });
    render(<EditScheduledDialog item={ITEM} onClose={() => undefined} onSave={async () => {}} />);

    const field = screen.getByLabelText("Send at");

    expect(field.getAttribute("min")).toBe("2026-10-06T12:00");

    act(() => vi.advanceTimersByTime(3 * 60_000));

    expect(field.getAttribute("min")).toBe("2026-10-06T12:03");
  });
});

it("shows scheduled file thumbnails and filenames", () => {
  render(
    <ScheduledRow
      item={{
        ...ITEM,
        attachments: [
          {
            signedId: "signed-one",
            attachment: {
              filename: "one.png",
              contentType: "image/png",
              byteSize: 5,
              width: 2,
              height: 2,
              preview: "image",
              url: "/one.png",
              downloadUrl: "/one.png?download",
              spoiler: false,
              thumbnailUrl: "/thumb.png",
            },
          },
        ],
      }}
      conversation={null}
      now={Date.now()}
      motion={undefined}
      sending={false}
      handlers={{
        onEdit: () => {},
        onReschedule: () => {},
        onSendNow: () => {},
        onCancel: () => {},
        onView: () => {},
        onMenu: () => {},
      }}
    />,
  );
  expect(screen.getByText("one.png")).toBeDefined();
  expect(screen.getByAltText("one.png").getAttribute("src")).toBe("/thumb.png");
});

it("retains the other file's spoiler flag and locks file controls while saving a removal", async () => {
  const user = userEvent.setup();
  const saved: unknown[] = [];
  const saving = Promise.withResolvers<void>();

  const attachment = {
    filename: "one.txt",
    contentType: "text/plain",
    byteSize: 5,
    width: null,
    height: null,
    preview: "file",
    url: "/one",
    downloadUrl: "/one?download",
    spoiler: false,
    thumbnailUrl: null,
  } as const;

  render(
    <EditScheduledDialog
      item={{
        ...ITEM,
        attachments: [
          { signedId: "signed-one", attachment },
          { signedId: "signed-two", attachment: { ...attachment, filename: "two.txt" } },
        ],
      }}
      onClose={() => undefined}
      onSave={(_item, edit) => {
        saved.push(edit);

        return saving.promise;
      }}
    />,
  );
  await user.click(screen.getByRole("button", { name: "Remove one.txt" }));
  await user.click(screen.getByRole("button", { name: "Mark two.txt as spoiler" }));
  expect(
    screen.getByRole("button", { name: "Mark two.txt as spoiler" }).getAttribute("aria-pressed"),
  ).toBe("true");
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  expect(saved).toEqual([{ attachmentSignedIds: ["signed-two"], attachmentSpoilers: [true] }]);
  expect(screen.queryByRole("button", { name: "Remove two.txt" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Mark two.txt as spoiler" })).toBeNull();
  await act(async () => saving.resolve());
});

it("adds an uploaded file after retained files and waits for its upload", async () => {
  const user = userEvent.setup();
  const saved: unknown[] = [];
  const upload = Promise.withResolvers<{ signedId: string; uploadUrl: string }>();
  const startUpload = actions.messages.startUpload;
  vi.spyOn(actions.messages, "startUpload").mockReturnValue(upload.promise);
  render(
    <EditScheduledDialog
      item={{
        ...ITEM,
        attachments: [
          {
            signedId: "retained",
            attachment: {
              filename: "kept.txt",
              contentType: "text/plain",
              byteSize: 5,
              width: null,
              height: null,
              preview: "file",
              url: "/kept",
              downloadUrl: "/kept?download",
              spoiler: false,
              thumbnailUrl: null,
            },
          },
        ],
      }}
      onClose={() => undefined}
      onSave={async (_item, edit) => {
        saved.push(edit);
      }}
    />,
  );
  fireEvent.change(screen.getByLabelText("Add files"), {
    target: { files: [new File(["hello"], "added.txt", { type: "text/plain" })] },
  });
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Save changes" }).hasAttribute("disabled")).toBe(
      true,
    ),
  );

  const meta = document.createElement("meta");
  meta.name = "csrf-token";
  meta.content = network.server.csrfToken();
  document.head.append(meta);

  const direct = await startUpload({
    filename: "added.txt",
    contentType: "text/plain",
    byteSize: 5,
    checksum: "XUFAKrxLKna5cZ2REBfFkg==",
  });

  meta.remove();
  await act(async () => upload.resolve(direct));
  await waitFor(() =>
    expect(screen.getByRole("button", { name: "Save changes" }).hasAttribute("disabled")).toBe(
      false,
    ),
  );
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  expect(saved).toEqual([
    { attachmentSignedIds: ["retained", direct.signedId], attachmentSpoilers: [false, false] },
  ]);
});
