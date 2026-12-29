import { describe, expect, it } from "vitest";
import type { RoomForm } from "../../gen/RoomForm.ts";
import { buildEmojiData } from "../../lib/emoji/data.ts";
import {
  availableChannels,
  channelOf,
  createBody,
  hasVoiceBitrate,
  iconNameFor,
  isDirty,
  kbps,
  kindOf,
  privacyChoice,
  reconcileMembers,
  roomIconLook,
  updateBody,
} from "./room-forms.ts";

const EMOJI = buildEmojiData({
  groups: [
    {
      id: "activities",
      emoji: [
        ["🎉", "tada party", "party popper", "celebrate"],
        ["🚀", "rocket", "rocket", "launch"],
      ],
    },
  ],
});

function form(patch: Partial<RoomForm> = {}): RoomForm {
  return {
    type: "closed",
    roomId: 5,
    name: "Design",
    iconName: "tada",
    displayName: "Design",
    userIds: [1, 2],
    memberIds: [1, 2],
    candidateIds: [1, 2, 3],
    displayMemberIds: [],
    users: [],
    allowedTypes: ["open", "closed", "direct", "voice", "stage"],
    conversionTypes: ["open", "closed"],
    canSubmit: true,
    canDelete: true,
    canLeave: false,
    groupCapable: false,
    defaultInvolvement: "mentions",
    stageRoles: [],
    topic: null,
    voiceBitrate: null,
    voiceUserLimit: null,
    postingMode: "normal",
    ...patch,
  };
}

describe("channel kinds", () => {
  it("folds open and closed into one text channel with a private switch", () => {
    expect(kindOf("text", false)).toBe("open");
    expect(kindOf("text", true)).toBe("closed");
    expect(kindOf("voice", true)).toBe("voice");
    expect(channelOf("closed")).toBe("text");
    expect(channelOf("stage")).toBe("stage");
  });

  it("offers only what the workspace allows, in display order", () => {
    expect(availableChannels(["closed", "direct"])).toEqual(["text"]);
    expect(availableChannels(["direct"])).toEqual([]);
    expect(privacyChoice(["open", "closed"])).toBe("both");
    expect(privacyChoice(["closed", "voice"])).toBe("closed");
    expect(privacyChoice(["open"])).toBe("open");
  });
});

describe("createBody", () => {
  it("takes the kind's default for a blank name and encodes open options cleanly", () => {
    const draft = { name: "  ", iconName: null, userIds: [1, 4, 1] };

    expect(createBody("open", { ...draft, userIds: [] }, "New room", "key-1")).toEqual({
      type: "open",
      clientRoomId: "key-1",
      name: "New room",
      iconName: null,
    });

    expect(createBody("open", draft, "New room", "key-1b")).toEqual({
      type: "open",
      clientRoomId: "key-1b",
      name: "New room",
      iconName: null,
      userIds: [1, 4],
    });

    expect(createBody("open", { ...draft, addEveryone: true }, "New room", "key-1c")).toEqual({
      type: "open",
      clientRoomId: "key-1c",
      name: "New room",
      iconName: null,
      addEveryone: true,
    });

    expect(
      createBody("voice", { ...draft, name: " Standup " }, "New voice channel", "key-2"),
    ).toEqual({
      type: "voice",
      clientRoomId: "key-2",
      name: "Standup",
      iconName: null,
      userIds: [1, 4],
    });
  });
});

describe("updateBody", () => {
  it("leaves unchanged attributes out, so a legacy icon stays writable", () => {
    expect(
      updateBody(form(), "closed", { name: "Design", iconName: "tada", userIds: [1] }),
    ).toEqual({ type: "closed", userIds: [1] });
  });

  it("sends changed attributes, null for a cleared name or icon", () => {
    expect(updateBody(form(), "open", { name: "", iconName: null, userIds: [1, 2] })).toEqual({
      type: "open",
      name: null,
      iconName: null,
    });

    expect(
      updateBody(form(), "closed", { name: "Design crit", iconName: "rocket", userIds: [1, 2] }),
    ).toEqual({ type: "closed", name: "Design crit", iconName: "rocket" });
  });

  it("sends members only when the set changed or the room changes type", () => {
    const loaded = form({ topic: null });
    const same = { name: "Design", iconName: "tada", userIds: [2, 1, 2] };

    // A metadata-only save leaves membership alone, so it can't re-add someone who left.
    expect(updateBody(loaded, "closed", { ...same, topic: "Launch" })).toEqual({
      type: "closed",
      topic: "Launch",
    });
    expect(updateBody(loaded, "closed", { ...same, userIds: [1, 2, 3] })).toEqual({
      type: "closed",
      userIds: [1, 2, 3],
    });
    // Making a public channel private names its members, unchanged or not.
    expect(updateBody(form({ type: "open" }), "closed", same)).toEqual({
      type: "closed",
      userIds: [2, 1],
    });
  });
});

describe("posting mode", () => {
  const draft = { name: "news", iconName: null, userIds: [1] };

  it("asks for a new room's mode only when it isn't everyone", () => {
    expect(createBody("open", { ...draft, postingMode: "normal" }, null, "key")).not.toHaveProperty(
      "postingMode",
    );
    expect(
      createBody("closed", { ...draft, postingMode: "admin_only" }, null, "key"),
    ).toMatchObject({ postingMode: "admin_only" });
  });

  it("sends a changed mode and nothing for an unchanged one", () => {
    const saved = form({ postingMode: "human_only" });

    expect(updateBody(saved, "closed", { ...draft, postingMode: "human_only" })).not.toHaveProperty(
      "postingMode",
    );
    expect(updateBody(saved, "closed", { ...draft, postingMode: "agent_only" })).toMatchObject({
      postingMode: "agent_only",
    });
    expect(isDirty(saved, saved.type, { ...draft, postingMode: "normal" })).toBe(true);
  });
});

describe("isDirty", () => {
  it("notices a conversion, a rename, a new icon and a different member set", () => {
    const loaded = form();
    const same = { name: "Design", iconName: "tada", userIds: [2, 1] };

    expect(isDirty(loaded, "closed", same)).toBe(false);
    expect(isDirty(loaded, "open", same)).toBe(true);
    expect(isDirty(loaded, "closed", { ...same, name: "Design " })).toBe(false);
    expect(isDirty(loaded, "closed", { ...same, name: "Ops" })).toBe(true);
    expect(isDirty(loaded, "closed", { ...same, iconName: null })).toBe(true);
    expect(isDirty(loaded, "closed", { ...same, userIds: [1, 3] })).toBe(true);
  });

  it("ignores members for an open room, which everyone is in", () => {
    const loaded = form({ type: "open" });

    expect(isDirty(loaded, "open", { name: "Design", iconName: "tada", userIds: [] })).toBe(false);
  });
});

describe("icons", () => {
  it("turns a picked emoji into its first shortcode and an icon into its name", () => {
    expect(iconNameFor("🎉", EMOJI)).toBe("tada");
    expect(iconNameFor(":octocat:", EMOJI)).toBe("octocat");
    expect(iconNameFor("🦄", EMOJI)).toBeNull();
  });

  it("applies the server's membership delta and keeps unsaved member edits", () => {
    expect(reconcileMembers([1, 2], [1, 2], [1, 2, 9])).toEqual([1, 2, 9]);
    expect(reconcileMembers([1, 2, 9], [1, 2, 9], [1, 2])).toEqual([1, 2]);
    expect(reconcileMembers([1], [1, 2], [1, 2, 9])).toEqual([1, 9]);
    expect(reconcileMembers([1, 2, 5], [1, 2], [1, 2])).toEqual([1, 2, 5]);
  });

  it("draws a workspace icon before the emoji of the same name", () => {
    const custom = [{ content: ":rocket:", title: "Rocket", imageUrl: "/icons/rocket" }];

    expect(roomIconLook("rocket", EMOJI, custom)).toEqual({
      kind: "image",
      url: "/icons/rocket",
      title: "Rocket",
    });

    expect(roomIconLook("party", EMOJI, custom)).toEqual({
      kind: "emoji",
      char: "🎉",
      title: "party popper",
    });

    expect(roomIconLook("gone", EMOJI, custom)).toEqual({ kind: "none" });
    expect(roomIconLook(null, EMOJI, custom)).toEqual({ kind: "none" });
  });
});

describe("topic patches", () => {
  it("trims, clears and omits topics without treating an untouched topic as dirty", () => {
    const loaded = form({ topic: "Planning" });

    const draft = {
      name: loaded.name ?? "",
      iconName: loaded.iconName,
      userIds: loaded.userIds,
      topic: " Planning ",
    };

    expect(isDirty(loaded, loaded.type, draft)).toBe(false);
    expect(updateBody(loaded, "closed", draft)).toEqual({ type: "closed" });
    expect(isDirty(loaded, loaded.type, { ...draft, topic: "" })).toBe(true);
    expect(updateBody(loaded, "closed", { ...draft, topic: "  " })).toEqual({
      type: "closed",
      topic: null,
    });
  });
});

describe("voice bitrate patches", () => {
  const loaded = form({ voiceBitrate: 128_000 });

  const draft = {
    name: loaded.name ?? "",
    iconName: loaded.iconName,
    userIds: loaded.userIds,
    voiceBitrate: loaded.voiceBitrate,
  };

  it("sends a new target, sends null to reset, and omits an untouched one", () => {
    expect(isDirty(loaded, loaded.type, draft)).toBe(false);
    expect(updateBody(loaded, "closed", draft)).toEqual({ type: "closed" });
    expect(isDirty(loaded, loaded.type, { ...draft, voiceBitrate: 384_000 })).toBe(true);
    expect(updateBody(loaded, "closed", { ...draft, voiceBitrate: 384_000 })).toEqual({
      type: "closed",
      voiceBitrate: 384_000,
    });
    expect(updateBody(loaded, "closed", { ...draft, voiceBitrate: null })).toEqual({
      type: "closed",
      voiceBitrate: null,
    });
    // A draft that never held a bitrate (the create dialog's) leaves it alone.
    expect(
      isDirty(loaded, loaded.type, {
        name: draft.name,
        iconName: draft.iconName,
        userIds: draft.userIds,
      }),
    ).toBe(false);
  });

  it("treats an explicit 48 kbps as a change from the default", () => {
    const unset = form();

    expect(isDirty(unset, unset.type, { ...draft, voiceBitrate: 48_000 })).toBe(true);
    expect(updateBody(unset, "closed", { ...draft, voiceBitrate: 48_000 })).toEqual({
      type: "closed",
      voiceBitrate: 48_000,
    });
  });

  it("is offered wherever calls happen, and reads in kbps", () => {
    for (const kind of ["open", "closed", "voice", "stage"] as const) {
      expect(hasVoiceBitrate(kind)).toBe(true);
    }

    expect(hasVoiceBitrate("direct")).toBe(false);
    expect(kbps(48_000)).toBe("48 kbps");
    expect(kbps(384_000)).toBe("384 kbps");
  });
});
