import { describe, expect, it } from "vitest";
import type { PersonalAgent } from "../../gen/PersonalAgent.ts";
import type { PersonalAgentCredential } from "../../gen/PersonalAgentCredential.ts";
import type { PersonalAgentList } from "../../gen/PersonalAgentList.ts";
import { ActionError } from "../../sync/run.ts";
import {
  dmAccessText,
  abilityLabel,
  agentIcon,
  assistantOf,
  baseProblem,
  canConnect,
  canCreate,
  canReconnect,
  clientChoices,
  connectChoices,
  connectedProduct,
  connectionBadge,
  connectionMeta,
  connectionProblem,
  connectsBySignIn,
  emptyDraft,
  expiresAtOf,
  iconOf,
  isPaused,
  parseDraft,
  pausedLine,
  REUSED_REASON,
  roomNames,
  serializeDraft,
  sortedTokens,
  stepProblem,
  stepsFor,
  tokenMeta,
  turnedOff,
  usage,
  WAKE_CHOICES,
  wakeText,
  withClient,
} from "./agents-format.ts";

const CAPABILITIES = ["read_messages", "post_messages", "react", "manage_threads"];

function list(change: Partial<PersonalAgentList> = {}): PersonalAgentList {
  return {
    agents: [],
    enabled: true,
    limit: 3,
    capabilities: CAPABILITIES,
    rooms: [
      { id: 1, name: "General", private: false },
      { id: 2, name: "Design", private: false },
    ],
    mcpUrl: "https://chat.example.com/agents/mcp",
    oauthAvailable: false,
    ...change,
  };
}

const AGENT: PersonalAgent = {
  id: 1,
  userId: 50,
  name: "Helper",
  iconName: null,
  iconUrl: null,
  botAvatar: null,
  avatarUrl: null,
  provider: null,
  runtime: "codex",
  description: null,
  dailyMessageCap: 200,
  suspended: false,
  wakePolicy: "owner",
  pausedAt: null,
  pausedBy: null,
  roomIds: [],
  capabilities: [],
  chosenCapabilities: [],
  lastUsedAt: null,
  createdAt: "2026-10-13T12:00:00.000Z",
  credentials: [],
};

function token(change: Partial<PersonalAgentCredential>): PersonalAgentCredential {
  return {
    id: 1,
    kind: "token",
    name: "Primary token",
    lastFour: "abcd",
    createdAt: "2026-10-13T12:00:00.000Z",
    expiresAt: "2027-01-11T12:00:00.000Z",
    lastUsedAt: null,
    lastUsedIp: null,
    state: "active",
    connection: null,
    ...change,
  };
}

describe("clients", () => {
  it("offers the token clients, and the web apps only with OAuth", () => {
    expect(clientChoices(false).map((c) => c.label)).toEqual([
      "Claude Code",
      "Codex CLI",
      "Cursor",
      "Other MCP or API client",
    ]);
    expect(clientChoices(true).map((c) => c.value)).toEqual([
      "chatgpt",
      "claude-ai",
      "grok",
      "claude-code",
      "codex",
      "cursor",
      "other",
    ]);
  });

  it("keeps the picked avatar when the client changes", () => {
    const [claude, codex] = clientChoices(false);

    if (claude === undefined || codex === undefined) throw new Error("no clients");

    const draft = emptyDraft(CAPABILITIES);
    const picked = withClient(draft, claude);

    expect(picked.client).toBe("claude-code");
    expect(withClient(picked, codex).avatar).toBe(draft.avatar);
  });
});

describe("the wizard's steps", () => {
  const draft = emptyDraft(CAPABILITIES);

  it("starts with a bot avatar, every ability and no rooms, for 90 days", () => {
    expect(draft.avatar.kind).toBe("bot");
    expect(draft).toEqual({
      client: null,
      name: "",
      avatar: draft.avatar,
      roomIds: [],
      capabilities: CAPABILITIES,
      expiry: "90d",
      signIn: false,
    });
    expect(emptyDraft(CAPABILITIES, true).signIn).toBe(true);
    expect(expiresAtOf("90d")).toBeNull();
    expect(expiresAtOf("never")).toBe("never");
  });

  it("asks for a client, then a name, then an ability for any rooms", () => {
    expect(stepProblem("client", draft)).toBe("Choose where you'll use the agent.");
    expect(stepProblem("client", { ...draft, client: "codex" })).toBeNull();
    expect(stepProblem("identity", { ...draft, name: "  " })).toBe("Give the agent a name.");
    expect(stepProblem("identity", { ...draft, name: "Helper" })).toBeNull();
    expect(stepProblem("access", { ...draft, capabilities: [] })).toBeNull();
    expect(stepProblem("access", { ...draft, roomIds: [1], capabilities: [] })).toBe(
      "Choose at least one ability for its rooms.",
    );
    expect(stepProblem("connect", draft)).toBeNull();
  });

  it("keeps a draft across a Google confirmation, and refuses one it doesn't know", () => {
    const kept = {
      ...draft,
      client: "cursor" as const,
      name: "Helper, the second",
      avatar: {
        kind: "bot" as const,
        spec: { type: "cat" as const, color: "#eb7575", face: "mouth" as const, accessory: null },
      },
      roomIds: [2, 1],
      capabilities: ["react"],
      expiry: "never" as const,
    };

    expect(parseDraft(serializeDraft(kept))).toEqual(kept);
    expect(parseDraft(serializeDraft({ ...kept, client: "codex", signIn: true }))?.signIn).toBe(
      true,
    );
    expect(parseDraft(serializeDraft({ ...kept, roomIds: [] }))).toEqual({
      ...kept,
      roomIds: [],
    });
    // An image isn't kept: the form comes back with a bot avatar to pick from.
    expect(
      parseDraft(serializeDraft({ ...kept, avatar: { kind: "upload", file: null } }))?.avatar.kind,
    ).toBe("bot");
    expect(parseDraft("client=nope&expiry=90d")).toBeNull();
    expect(parseDraft("client=codex&expiry=forever")).toBeNull();
    expect(parseDraft("client=codex&expiry=90d&roomIds=1,x,-2")?.roomIds).toEqual([1]);
  });
});

describe("the cards", () => {
  it("counts agents against the limit; administrators have none", () => {
    const full = list({ limit: 1, agents: [AGENT] });

    expect(usage(list())).toBe("0 of 3 agents");
    expect(canCreate(list())).toBe(true);
    expect(canCreate(full)).toBe(false);
    expect(usage(list({ limit: null }))).toBeNull();
    expect(canCreate(list({ limit: null, agents: [AGENT] }))).toBe(true);
    expect(canCreate(list({ enabled: false }))).toBe(false);
  });

  it("still connects an app that signs in at the limit, as an agent the person has", () => {
    const full = list({ limit: 1, agents: [AGENT] });
    const signing = { ...full, oauthAvailable: true };

    expect(canConnect(full)).toBe(false);
    expect(canConnect(signing)).toBe(true);
    // With no agent to connect as, there's nothing an app could sign in to.
    expect(canConnect(list({ limit: 0, oauthAvailable: true }))).toBe(false);
    expect(canConnect(list({ ...signing, enabled: false }))).toBe(false);
    expect(connectChoices(signing).map((choice) => choice.value)).toEqual([
      "chatgpt",
      "claude-ai",
      "grok",
      "claude-code",
      "codex",
    ]);
    expect(connectChoices(list({ oauthAvailable: true }))).toEqual(clientChoices(true));
  });

  it("names an agent's rooms, dropping any it can no longer reach", () => {
    expect(roomNames(list(), [2, 1, 99])).toEqual(["General", "Design"]);
  });

  it("names abilities, spelling out one it doesn't know", () => {
    expect(abilityLabel("manage_threads")).toBe("Manage threads");
    expect(abilityLabel("future_power")).toBe("future power");
  });

  it("draws a known icon as its emoji, and anything else as the drawn bot", () => {
    expect(iconOf("owl")).toMatchObject({ kind: "emoji", character: "🦉" });
    expect(iconOf("claude")).toBeNull();
    expect(iconOf(null)).toBeNull();
  });

  it("shows the bot's icon image when the server resolved one, else its emoji", () => {
    expect(agentIcon({ ...AGENT, iconName: "claude", iconUrl: "/icons/claude" })).toMatchObject({
      character: null,
      imageUrl: "/icons/claude",
    });
    expect(agentIcon({ ...AGENT, iconName: "owl" })).toMatchObject({ character: "🦉" });
    expect(agentIcon(AGENT)).toBeNull();
  });

  it("drops the icon once the agent has a picture, uploaded or a picked avatar's render", () => {
    expect(agentIcon({ ...AGENT, iconName: "robot", avatarUrl: "/users/50/avatar" })).toBeNull();
    expect(
      agentIcon({ ...AGENT, iconName: "claude", iconUrl: "/icons/claude", avatarUrl: "/a" }),
    ).toBeNull();
  });

  it("lists tokens newest first, revoked ones last", () => {
    const sorted = sortedTokens([
      token({ id: 1 }),
      token({ id: 3, state: "revoked" }),
      token({ id: 2 }),
    ]);

    expect(sorted.map((t) => t.id)).toEqual([2, 1, 3]);
  });

  it("says when a token was made, when it expires and when it was used", () => {
    const ago = () => "5 minutes ago";

    expect(tokenMeta(token({}), ago)).toMatch(/^Created .+2026 · expires .+2027 · never used$/);
    expect(tokenMeta(token({ expiresAt: null, lastUsedAt: "2026-10-13T12:05:00Z" }), ago)).toMatch(
      / · never expires · last used 5 minutes ago$/,
    );
    expect(tokenMeta(token({ state: "expired" }), ago)).toContain(" · expired ");
    expect(tokenMeta(token({ state: "revoked" }), ago)).not.toContain("expire");
  });
});

describe("refusals", () => {
  it("reads the agent limit as a form-level sentence", () => {
    const limit = new ActionError("Validation", "Personal agent limit reached", {
      base: ["personal agent limit reached"],
    });

    expect(baseProblem(limit)).toBe("Personal agent limit reached.");
    expect(
      baseProblem(new ActionError("Validation", "Invalid", { name: ["can't be blank"] })),
    ).toBeNull();
    expect(baseProblem(new Error("boom"))).toBeNull();
  });

  it("knows a 403 means personal agents are turned off", () => {
    expect(
      turnedOff(new ActionError("Forbidden", "Personal agents are turned off for this workspace.")),
    ).toBe(true);
    expect(turnedOff(new ActionError("NotFound", "Not found"))).toBe(false);
  });
});

describe("signing in", () => {
  const draft = emptyDraft(CAPABILITIES, true);

  it("skips naming and access for the web apps and for Claude Code or Codex set to sign in", () => {
    const claudeAi = { ...draft, client: "claude-ai" as const };
    const codex = { ...draft, client: "codex" as const };
    const cursor = { ...draft, client: "cursor" as const };

    expect(connectsBySignIn(claudeAi, true)).toBe(true);
    expect(stepsFor(claudeAi, true)).toEqual(["client", "connect"]);
    expect(connectsBySignIn(codex, true)).toBe(true);
    expect(connectsBySignIn({ ...codex, signIn: false }, true)).toBe(false);
    expect(connectsBySignIn(cursor, true)).toBe(false);
    expect(connectsBySignIn(codex, false)).toBe(false);
    expect(stepsFor(codex, false)).toEqual(["client", "identity", "access", "connect"]);
  });
});

describe("connections", () => {
  const connection = (change: Partial<PersonalAgentCredential> = {}) =>
    token({
      kind: "oauth",
      name: "Claude",
      lastFour: "oauth",
      expiresAt: "2027-04-11T12:00:00.000Z",
      connection: {
        clientName: "Claude",
        clientHost: "claude.ai",
        clientId: "https://claude.ai/oauth/claude-code-client-metadata",
        clientBlocked: false,
        revokedReason: null,
      },
      ...change,
    });

  const ago = () => "2 hours ago";

  it("says when it connected, when it expires and when it was last used", () => {
    expect(connectionMeta(connection(), ago)).toMatch(
      /^Connected .+2026 · expires .+2027 · never used$/,
    );
    expect(connectionMeta(connection({ lastUsedAt: "2026-10-13T10:00:00Z" }), ago)).toMatch(
      / · last used 2 hours ago$/,
    );
    expect(connectionMeta(connection({ state: "revoked" }), ago)).not.toContain("expire");
  });

  it("explains a reuse revocation in the exact words, and a block or an expiry", () => {
    const reused = connection({
      state: "revoked",
      connection: {
        clientName: "Claude",
        clientHost: "claude.ai",
        clientId: "https://claude.ai/oauth/claude-code-client-metadata",
        clientBlocked: false,
        revokedReason: "tokenReused",
      },
    });

    expect(REUSED_REASON).toBe(
      "Disconnected because an old sign-in token was reused. Reconnect to continue.",
    );
    expect(connectionProblem(reused)).toBe(REUSED_REASON);
    expect(connectionBadge(reused)).toBe("Disconnected");
    expect(connectionProblem(connection({ state: "revoked" }))).toBeNull();
    expect(connectionBadge(connection({ state: "revoked" }))).toBe("Revoked");
    expect(connectionProblem(connection({ state: "expired" }))).toMatch(/180 days/);
    expect(connectionBadge(connection())).toBeNull();
    expect(connectionProblem(connection())).toBeNull();

    const blocked = connection({
      connection: {
        clientName: "Claude",
        clientHost: "claude.ai",
        clientId: "https://claude.ai/oauth/claude-code-client-metadata",
        clientBlocked: true,
        revokedReason: null,
      },
    });

    expect(connectionBadge(blocked)).toBe("Blocked");
    expect(connectionProblem(blocked)).toMatch(/administrator blocked/);
    expect(canReconnect(blocked, true)).toBe(false);
  });

  it("offers Reconnect once a connection ended, while OAuth is on", () => {
    expect(canReconnect(connection(), true)).toBe(false);
    expect(canReconnect(connection({ state: "revoked" }), true)).toBe(true);
    expect(canReconnect(connection({ state: "expired" }), true)).toBe(true);
    expect(canReconnect(connection({ state: "revoked" }), false)).toBe(false);
  });

  it("knows a product only by its exact client id, never by its host", () => {
    expect(connectedProduct(connection())).toBe("claude-code");

    const by = (clientId: string) =>
      connectedProduct(
        connection({
          connection: {
            clientName: "x",
            clientHost: new URL(clientId).hostname,
            clientId,
            clientBlocked: false,
            revokedReason: null,
          },
        }),
      );

    expect(by("https://chatgpt.com/oauth/client.json")).toBe("chatgpt");
    // Another client from the same host isn't that product.
    expect(by("https://claude.ai/oauth/some-other-client")).toBeNull();
    expect(by("https://chatgpt.com/oauth/other.json")).toBeNull();
    expect(by("https://grok.com/oauth/client.json")).toBeNull();
    expect(connectedProduct(token({}))).toBeNull();
  });
});

describe("assistants", () => {
  it("offers the dots and Duet presets first, each named for the assistant it sets up", () => {
    const [dots, duet] = clientChoices(true);

    expect(dots).toMatchObject({ value: "chatgpt", label: "ChatGPT (dots)", provider: "openai" });
    expect(duet).toMatchObject({
      value: "claude-ai",
      label: "Claude (Duet)",
      provider: "anthropic",
    });
    expect(assistantOf("chatgpt")).toBe("dots");
    expect(assistantOf("claude-ai")).toBe("Duet");
    expect(assistantOf("grok")).toBeNull();
    expect(assistantOf("other")).toBeNull();
    expect(assistantOf(null)).toBeNull();
  });

  it("says who can wake it, owner-only first", () => {
    expect(WAKE_CHOICES.map((choice) => choice.label)).toEqual(["Only me", "Anyone in its rooms"]);
    expect(wakeText("owner")).toBe("Only you");
    expect(wakeText("anyone")).toBe("Anyone in its rooms");
  });

  it("calls an agent paused only while it isn't suspended", () => {
    const at = "2026-11-09T12:00:00.000Z";

    expect(isPaused({ pausedAt: at, suspended: false })).toBe(true);
    expect(isPaused({ pausedAt: at, suspended: true })).toBe(false);
    expect(isPaused({ pausedAt: null, suspended: false })).toBe(false);
  });

  it("says who paused it and when, or only when without a name", () => {
    const ago = () => "2 hours ago";
    const at = "2026-11-09T12:00:00.000Z";

    expect(pausedLine({ pausedAt: at, pausedBy: "Riel" }, ago)).toBe("Paused by Riel 2 hours ago.");
    expect(pausedLine({ pausedAt: at, pausedBy: null }, ago)).toBe("Paused 2 hours ago.");
  });
});

describe("dmAccessText", () => {
  it.each([
    [
      ["react", "read_messages", "post_messages", "manage_threads"],
      "Can read, post and react in your DMs",
    ],
    [["react"], "Can react in your DMs"],
    [["manage_threads"], "Only its DM with you"],
    [[], "Only its DM with you"],
  ])("%j", (chosen, text) => {
    expect(dmAccessText(chosen)).toBe(text);
  });
});
