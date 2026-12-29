import { describe, expect, it } from "vitest";
import type { OAuthConsent } from "../../gen/OAuthConsent.ts";
import type { PersonalAgent } from "../../gen/PersonalAgent.ts";
import {
  accessDiff,
  type ConsentForm,
  formFor,
  parseConsent,
  serializeConsent,
  unchanged,
} from "./oauth-format.ts";

const HELPER: PersonalAgent = {
  id: 7,
  userId: 70,
  name: "Helper",
  iconName: "owl",
  iconUrl: null,
  botAvatar: null,
  avatarUrl: null,
  provider: null,
  runtime: null,
  description: null,
  dailyMessageCap: 200,
  suspended: false,
  wakePolicy: "owner",
  listenToEveryone: false,
  pausedAt: null,
  pausedBy: null,
  roomIds: [2],
  capabilities: ["read_messages"],
  chosenCapabilities: ["read_messages"],
  lastUsedAt: null,
  createdAt: "2026-10-13T12:00:00.000Z",
  credentials: [],
};

const CONSENT: OAuthConsent = {
  clientName: "Example Assistant",
  redirectHostname: "client.example",
  badge: "unverifiedApp",
  agents: [HELPER],
  selectedAgentId: null,
  rooms: [
    { id: 1, name: "General", private: false },
    { id: 2, name: "Design", private: false },
  ],
  capabilities: ["read_messages", "post_messages"],
  enabled: true,
  limit: 3,
  accessAppliesToAllConnections: true,
  roomAccess: [],
  hiddenRooms: [],
};

describe("consent drafts", () => {
  it("round-trips a new agent's choices", () => {
    const form: ConsentForm = {
      ...formFor(CONSENT, { kind: "new" }, "Scout"),
      roomIds: [1],
      capabilities: ["post_messages"],
    };

    expect(parseConsent(CONSENT, serializeConsent(form))).toEqual(form);
  });

  it("round-trips an existing agent, keeping its own picture", () => {
    const form: ConsentForm = { ...formFor(CONSENT, { kind: "existing", id: 7 }), roomIds: [1, 2] };
    const parsed = parseConsent(CONSENT, serializeConsent(form));

    expect(parsed?.pick).toEqual({ kind: "existing", id: 7 });
    expect(parsed?.avatar).toEqual({ kind: "keep" });
    expect(parsed?.roomIds).toEqual([1, 2]);
  });

  it("drops rooms and abilities the request no longer offers", () => {
    const text = new URLSearchParams({
      agent: "new",
      name: "Scout",
      roomIds: "1,99",
      capabilities: "post_messages,admin",
    }).toString();

    expect(parseConsent(CONSENT, text)).toMatchObject({
      roomIds: [1],
      capabilities: ["post_messages"],
    });
  });

  it("gives up on a pick that isn't available any more", () => {
    expect(parseConsent(CONSENT, "agent=8")).toBeNull();
    expect(parseConsent({ ...CONSENT, limit: 1 }, "agent=new")).toBeNull();
    expect(parseConsent(CONSENT, "")).toBeNull();
    expect(parseConsent({ ...CONSENT, agents: [{ ...HELPER, id: 0 }] }, "agent=")).toBeNull();
  });

  it("keeps the upload choice without substituting a random bot avatar", () => {
    const form: ConsentForm = {
      ...formFor(CONSENT, { kind: "new" }, "Scout"),
      avatar: { kind: "upload", file: new File(["png"], "pic.png", { type: "image/png" }) },
    };

    const parsed = parseConsent(CONSENT, serializeConsent(form));

    expect(parsed?.avatar).toEqual({ kind: "upload", file: null });
  });
});

describe("accessDiff in the owner's DMs", () => {
  const form = formFor(CONSENT, { kind: "existing", id: 7 });

  it("shows what a choice adds there, even while it leaves its rooms", () => {
    const diff = accessDiff(CONSENT, HELPER, {
      ...form,
      roomIds: [],
      capabilities: ["read_messages", "post_messages"],
    });

    expect(diff.directs).toEqual({ change: "abilities", gains: ["post messages"], loses: [] });
    expect(unchanged(diff)).toBe(false);
  });

  it("says nothing while the choice stands", () => {
    expect(accessDiff(CONSENT, HELPER, form).directs).toBeNull();
  });
});
