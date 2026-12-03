import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import {
  BotChange as BotChangeSchema,
  BotKey as BotKeySchema,
  BotList as BotListSchema,
  Bot as BotSchema,
  CredentialCreated as CredentialCreatedSchema,
  GrantList as GrantListSchema,
} from "../../src/api/schema/bots.ts";
import type { AgentDirectory } from "../../src/gen/AgentDirectory.ts";
import type { AgentProfile } from "../../src/gen/AgentProfile.ts";
import type { AgentStatusChanged } from "../../src/gen/AgentStatusChanged.ts";
import type { Bot } from "../../src/gen/Bot.ts";
import type { BotChange } from "../../src/gen/BotChange.ts";
import type { BotKey } from "../../src/gen/BotKey.ts";
import type { BotList } from "../../src/gen/BotList.ts";
import type { CredentialCreated } from "../../src/gen/CredentialCreated.ts";
import type { CredentialList } from "../../src/gen/CredentialList.ts";
import type { GrantList } from "../../src/gen/GrantList.ts";
import type { PersonalAgent } from "../../src/gen/PersonalAgent.ts";
import type { PersonalAgentCreated } from "../../src/gen/PersonalAgentCreated.ts";
import type { PersonalAgentList } from "../../src/gen/PersonalAgentList.ts";
import type { PersonalCredentialCreated } from "../../src/gen/PersonalCredentialCreated.ts";
import type { RoomMutation } from "../../src/gen/RoomMutation.ts";
import type { WorkspaceAgentCreated } from "../../src/gen/WorkspaceAgentCreated.ts";
import type { WorkspaceAgentSetup } from "../../src/gen/WorkspaceAgentSetup.ts";
import { field, type Json } from "../json.ts";
import { AGENT_IDS } from "../s4/agents.ts";
import { BOT_ID, ROOM_IDS, USER_IDS, VIEWER_ID } from "../seed.ts";
import { errorOf, expectStatus, get, harness, send } from "./testing.ts";

describe("the mock's bot pages", () => {
  it("offers invite-only rooms only while the administrator belongs to them", async () => {
    const { server } = harness();
    await expectStatus<Json>(server, "POST", "/__mock/viewer-role", { role: "administrator" }, 200);
    const path = "/api/v1/admin/agents";

    for (const type of ["closed", "board", "voice", "stage"]) {
      const { room } = await expectStatus<RoomMutation>(
        server,
        "POST",
        "/api/v1/rooms",
        {
          type,
          clientRoomId: `private-${type}`,
          name: type,
          userIds: [VIEWER_ID, USER_IDS.maya],
        },
        201,
      );

      expect((await get<WorkspaceAgentSetup>(server, `${path}/new`)).rooms).toContainEqual({
        id: room.id,
        name: type,
        private: true,
        open: false,
      });
      await expectStatus<Json>(server, "DELETE", `/api/v1/rooms/${room.id}/membership`, null, 200);
      expect(
        (await get<WorkspaceAgentSetup>(server, `${path}/new`)).rooms.map((r) => r.id),
      ).not.toContain(room.id);

      const refusal = await expectStatus<Json>(
        server,
        "POST",
        path,
        { name: "Helper", roomIds: [room.id] },
        422,
      );

      expect(refusal).toMatchObject({
        error: { fields: { roomIds: ["select an available room"] } },
      });
    }
  });

  it("validates workspace setup before creating any bot and restricts admin pause", async () => {
    const { server } = harness();
    await expectStatus<Json>(server, "POST", "/__mock/viewer-role", { role: "administrator" }, 200);
    const before = await get<BotList>(server, "/api/v1/admin/bots");
    const path = "/api/v1/admin/agents";

    for (const change of [
      { grantScope: "unknown" },
      { grantScope: "rooms", roomIds: [ROOM_IDS.general], capabilities: [] },
      { grantScope: "rooms", roomIds: [ROOM_IDS.general], capabilities: ["fizzy"] },
      { webhookUrl: "https://user@example.test/hook" },
      { description: "x".repeat(501) },
      { expiresAt: "2020-01-01T00:00:00Z" },
      { expiresAt: "tomorrow" },
      { capabilities: [7] },
    ]) {
      await expectStatus<Json>(server, "POST", path, { name: "Helper", ...change }, 422);
    }

    expect(await get<BotList>(server, "/api/v1/admin/bots")).toEqual(before);

    const created = await expectStatus<WorkspaceAgentCreated>(
      server,
      "POST",
      path,
      {
        name: "Helper",
        grantScope: "rooms",
        roomIds: [ROOM_IDS.general],
        capabilities: ["read_messages"],
        description: "  A helper  ",
        provider: " Example ",
        runtime: "  ",
        expiresAt: "never",
      },
      201,
    );

    expect(created.credential?.expiresAt).toBeNull();
    const adminPath = `/api/v1/admin/bots/${created.botId}`;
    const bot = await get<Bot>(server, adminPath);
    expect(bot.agent).toMatchObject({
      provider: "Example",
      runtime: null,
      description: "A helper",
    });
    expect(await get<GrantList>(server, `${adminPath}/grants`)).toMatchObject({
      legacy: false,
      grants: [{ capability: "read_messages", roomName: "general", status: "active" }],
    });
    await expectStatus<Json>(server, "POST", "/__mock/viewer-role", { role: "member" }, 200);
    await expectStatus<Json>(server, "POST", `${adminPath}/pause`, {}, 403);
  });

  it("opens a classic bot's profile and preserves live status across admin settings edits", async () => {
    const { server } = harness();

    const key = await expectStatus<BotKey>(
      server,
      "POST",
      "/api/v1/admin/bots",
      { name: "Build bot", iconName: "rocket" },
      200,
    );

    const adminPath = `/api/v1/admin/bots/${key.id}`;
    const { agent } = await get<Bot>(server, adminPath);
    const profilePath = `/api/v1/agents/${agent?.id}`;
    const initial = await get<AgentProfile>(server, profilePath);
    expect(initial.rooms.length).toBeGreaterThan(0);
    expect(initial.users.find((u) => u.id === key.id)?.avatarIcon?.name).toBe("rocket");
    await expectStatus<Json>(
      server,
      "POST",
      "/__mock/agent-status",
      {
        agentId: initial.agent.agentId,
        status: "working",
        statusNote: "Running tests",
        paused: true,
        presence: "Building",
      },
      200,
    );
    await expectStatus<Json>(
      server,
      "PATCH",
      adminPath,
      {
        name: "Release bot",
        agent: {
          provider: "Smartfire",
          runtime: "CI",
          description: "Builds releases",
          dailyMessageCap: "20",
        },
      },
      200,
    );
    expect((await get<Bot>(server, adminPath)).agent?.paused).toBe(true);
    const updated = await get<AgentProfile>(server, profilePath);
    expect(updated).toMatchObject({
      provider: "Smartfire",
      runtime: "CI",
      description: "Builds releases",
      agent: {
        status: "working",
        statusNote: "Running tests",
        ownerId: initial.agent.ownerId,
        createdAt: initial.agent.createdAt,
      },
    });
    expect(updated.management?.budgetUsage).toContainEqual({ cap: "messages", limit: 20, used: 0 });
    expect(updated.users.find((u) => u.id === key.id)).toMatchObject({
      name: "Release bot",
      avatarIcon: { name: "rocket" },
    });

    const event = await expectStatus<AgentStatusChanged>(
      server,
      "POST",
      "/__mock/agent-status",
      { agentId: initial.agent.agentId },
      200,
    );

    expect(event.workingPresence).toBe("Building");
  });

  it("opens the management routes from every seeded profile, including after reset", async () => {
    const { server } = harness();

    const verify = async () => {
      const listed = (await get<BotList>(server, "/api/v1/admin/bots")).bots;

      for (const id of Object.values(AGENT_IDS)) {
        const profilePath = `/api/v1/agents/${id}`;
        const before = await get<AgentProfile>(server, profilePath);
        const { userId, agentId, kind, ownerId, suspended } = before.agent;
        const path = `/api/v1/admin/bots/${userId}`;
        const bot = await get<Bot>(server, path);
        const owner = before.users.find((u) => u.id === ownerId);
        const summary = listed.find((b) => b.id === userId);
        expect(summary?.ownership).toBe(
          owner
            ? `${kind === "personal" ? "Personal" : "Workspace"} agent · Owned by ${owner.name}`
            : "no owner recorded",
        );
        expect(bot).toMatchObject({
          id: userId,
          supportsBotKey: kind === "workspace",
          agent: {
            id: agentId,
            provider: before.provider,
            runtime: before.runtime,
            description: before.description,
            dailyMessageCap: before.management?.budgetUsage[0]?.limit,
            dailyBoardPostCap: before.management?.budgetUsage[1]?.limit,
            dailyExternalActionCap: before.management?.budgetUsage[2]?.limit,
          },
        });
        expect((await get<CredentialList>(server, `${path}/credentials`)).botId).toBe(userId);
        const grants = await get<GrantList>(server, `${path}/grants`);
        expect(grants.legacy).toBe(before.grants?.legacy);
        const active = grants.grants.filter((g) => g.status === "active");
        expect([...new Set(active.map((g) => g.capability))].sort()).toEqual(
          before.grants?.grants.map((g) => g.capability),
        );

        if (!suspended) {
          for (const action of ["pause", "resume"]) {
            await expectStatus<BotChange>(server, "POST", `${path}/${action}`, null, 200);
            expect((await get<AgentProfile>(server, profilePath)).agent.paused).toBe(
              action === "pause",
            );
          }
        }

        await expectStatus<BotChange>(server, "PATCH", path, { name: `${bot.name} Two` }, 200);
        const renamed = await get<AgentProfile>(server, profilePath);
        expect(renamed.users.find((u) => u.id === userId)?.name).toBe(`${bot.name} Two`);
        expect(renamed.rooms.map((r) => r.roomId).sort()).toEqual(
          before.rooms.map((r) => r.roomId).sort(),
        );
        expect(renamed).toMatchObject({
          provider: before.provider,
          runtime: before.runtime,
          description: before.description,
          grants: before.grants,
          management: before.management,
          agent: { ownerId, kind, suspended },
        });
      }
    };

    await verify();
    server.reset();
    await verify();

    await expectStatus<Json>(server, "POST", "/__mock/viewer-role", { role: "member" }, 200);

    for (const suffix of ["", "/credentials", "/grants"])
      await expectStatus<Json>(
        server,
        "GET",
        `/api/v1/admin/bots/${AGENT_IDS.scout}${suffix}`,
        null,
        403,
      );
    expect((await get<Bot>(server, `/api/v1/admin/bots/${BOT_ID}`)).canAdminister).toBe(false);
  });

  it("uses the same grant history for Ember's profile and admin Grants page", async () => {
    const { server } = harness();
    const path = `/api/v1/admin/bots/${BOT_ID}/grants`;

    const profile = async () =>
      (await get<AgentProfile>(server, `/api/v1/agents/${BOT_ID}`)).grants;

    const legacy = { legacy: true, grants: [] };
    expect(await get<GrantList>(server, path)).toMatchObject(legacy);
    expect(await profile()).toEqual(legacy);

    for (const capability of ["react", "manage_threads"])
      await expectStatus<GrantList>(server, "POST", path, { capability, roomId: null }, 200);

    const history = await get<GrantList>(server, path);
    expect(history.legacy).toBe(false);
    expect((await profile())?.grants.map((g) => g.capability)).toEqual(["manage_threads", "react"]);
    const added = history.grants.find((g) => g.capability === "manage_threads");
    await expectStatus<GrantList>(server, "DELETE", `${path}/${added?.id}`, null, 200);
    expect(await profile()).toEqual({
      legacy: false,
      grants: [{ capability: "react", workspaceWide: true, roomCount: 0 }],
    });
    server.reset();
    expect(await profile()).toEqual(legacy);
    expect(await get<GrantList>(server, path)).toMatchObject(legacy);
  });

  it.each(["suspend", "remove"])("revokes explicit workspace grants on %s", async (action) => {
    const { server } = harness();
    const path = `/api/v1/admin/bots/${AGENT_IDS.atlas}`;
    const profile = () => get<AgentProfile>(server, `/api/v1/agents/${AGENT_IDS.atlas}`);
    expect((await profile()).grants?.grants).toHaveLength(3);

    if (action === "remove") {
      await expectStatus<Json>(server, "DELETE", path, null, 200);
    } else {
      await expectStatus<BotChange>(server, "POST", `${path}/kill_switch`, null, 200);
      const history = await get<GrantList>(server, `${path}/grants`);
      expect(history.grants).toHaveLength(4);
      expect(history.grants.every((grant) => grant.status === "revoked")).toBe(true);
    }

    expect((await profile()).grants).toEqual({ legacy: false, grants: [] });
  });

  it("removes workspace memberships and keeps the direct conversation on the inactive profile", async () => {
    const { server } = harness();
    await expectStatus<Json>(server, "DELETE", `/api/v1/admin/bots/${BOT_ID}`, null, 200);
    const profile = await get<AgentProfile>(server, `/api/v1/agents/${BOT_ID}`);
    expect(profile.agent.suspended).toBe(true);
    expect(profile.rooms.map((room) => room.roomId)).toEqual([ROOM_IDS.dmEmber]);
    expect(profile.hiddenRoomCount).toBe(0);
  });

  it("keeps profile grants current across admin grant changes and owner removal", async () => {
    const { server } = harness();
    await expectStatus<Json>(server, "POST", "/__mock/viewer-role", { role: "administrator" }, 200);

    const created = await expectStatus<WorkspaceAgentCreated>(
      server,
      "POST",
      "/api/v1/admin/agents",
      { name: "Helper", capabilities: ["react"] },
      201,
    );

    const grants = `/api/v1/admin/bots/${created.botId}/grants`;
    const profile = () => get<AgentProfile>(server, `/api/v1/agents/${created.agentId}`);
    expect((await profile()).grants?.grants.map((g) => g.capability)).toEqual(["react"]);

    const updated = await expectStatus<GrantList>(
      server,
      "POST",
      grants,
      { capability: "read_messages", roomId: null },
      200,
    );

    expect((await profile()).grants?.grants.map((g) => g.capability).sort()).toEqual([
      "react",
      "read_messages",
    ]);
    const added = updated.grants.find((g) => g.capability === "read_messages");
    await expectStatus<Json>(server, "DELETE", `${grants}/${added?.id}`, null, 200);
    expect((await profile()).grants?.grants.map((g) => g.capability)).toEqual(["react"]);

    const personal = await expectStatus<PersonalAgentCreated>(
      server,
      "POST",
      "/api/v1/me/agents",
      { name: "Personal", roomIds: [], capabilities: [] },
      201,
    );

    const ownerPath = `/api/v1/me/agents/${personal.agent.id}`;
    const room = (await get<PersonalAgentList>(server, "/api/v1/me/agents")).rooms[0];
    expect(room).toBeDefined();
    await expectStatus<Json>(
      server,
      "PATCH",
      ownerPath,
      { name: "Private helper", description: "Updated by the owner" },
      200,
    );
    await expectStatus<Json>(
      server,
      "PUT",
      `${ownerPath}/access`,
      { roomIds: [room?.id ?? 0], capabilities: ["react"] },
      200,
    );
    const updatedProfile = await get<AgentProfile>(server, `/api/v1/agents/${personal.agent.id}`);
    expect(updatedProfile).toMatchObject({
      description: "Updated by the owner",
      rooms: [{ roomId: room?.id }],
      grants: { grants: [{ capability: "react", roomCount: 1 }] },
    });
    expect(updatedProfile.users.find((u) => u.id === personal.agent.userId)?.name).toBe(
      "Private helper",
    );
    await expectStatus<Json>(server, "DELETE", ownerPath, null, 200);
    const removed = await get<AgentProfile>(server, `/api/v1/agents/${personal.agent.id}`);
    expect(removed).toMatchObject({
      rooms: [],
      hiddenRoomCount: 0,
      grants: { legacy: false, grants: [] },
    });
    expect(removed.users.find((u) => u.id === personal.agent.userId)?.status).toBe("deactivated");
    expect(
      (await get<AgentDirectory>(server, "/api/v1/agents")).agents.some(
        (a) => a.agentId === personal.agent.id,
      ),
    ).toBe(false);
  });

  it("shares personal credentials, grants and lifecycle across admin and owner routes", async () => {
    const { server } = harness();
    const choices = await get<PersonalAgentList>(server, "/api/v1/me/agents");
    const roomId = choices.rooms[0]?.id;
    expect(roomId).toBeDefined();

    const created = await expectStatus<PersonalAgentCreated>(
      server,
      "POST",
      "/api/v1/me/agents",
      {
        name: "Personal helper",
        roomIds: [roomId ?? 0],
        capabilities: ["read_messages"],
      },
      201,
    );

    const ownerPath = `/api/v1/me/agents/${created.agent.id}`;
    const adminPath = `/api/v1/admin/bots/${created.agent.userId}`;
    const original = created.agent.credentials[0];
    expect(original).toBeDefined();
    const credentials = await get<CredentialList>(server, `${adminPath}/credentials`);
    expect(credentials.credentials).toMatchObject([{ id: original?.id, state: "active" }]);
    await expectStatus<CredentialList>(
      server,
      "DELETE",
      `${adminPath}/credentials/${original?.id}`,
      null,
      200,
    );
    expect((await get<PersonalAgent>(server, ownerPath)).credentials[0]?.state).toBe("revoked");
    expect(
      (await send(server, "POST", `${ownerPath}/credentials/${original?.id}/rotate`, {})).status,
    ).toBe(404);

    const issued = await expectStatus<CredentialCreated>(
      server,
      "POST",
      `${adminPath}/credentials`,
      {
        name: "Admin token",
        expiresAt: null,
      },
      200,
    );

    const credentialId = issued.credentials.credentials[0]?.id;
    const ownerIssued = await get<PersonalAgent>(server, ownerPath);
    expect(ownerIssued.credentials[0]).toMatchObject({
      id: credentialId,
      name: "Admin token",
      state: "active",
    });

    const rotated = await expectStatus<PersonalCredentialCreated>(
      server,
      "POST",
      `${ownerPath}/credentials/${credentialId}/rotate`,
      {},
      201,
    );

    const adminRotated = await get<CredentialList>(server, `${adminPath}/credentials`);
    expect(adminRotated.credentials.find((c) => c.id === credentialId)?.state).toBe("revoked");
    expect(adminRotated.credentials[0]?.id).toBe(rotated.credential.id);
    await expectStatus<CredentialList>(
      server,
      "DELETE",
      `${adminPath}/credentials/${rotated.credential.id}`,
      null,
      200,
    );
    expect((await get<PersonalAgent>(server, ownerPath)).credentials[0]?.state).toBe("revoked");
    expect(
      (await send(server, "POST", `${ownerPath}/credentials/${rotated.credential.id}/rotate`, {}))
        .status,
    ).toBe(404);

    const initialGrants = await get<GrantList>(server, `${adminPath}/grants`);
    expect(initialGrants).toMatchObject({
      legacy: false,
      grants: [{ capability: "read_messages", status: "active" }],
    });

    const granted = await expectStatus<GrantList>(
      server,
      "POST",
      `${adminPath}/grants`,
      { capability: "react", roomId: roomId ?? 0 },
      200,
    );

    const react = granted.grants.find((g) => g.capability === "react");
    expect((await get<PersonalAgent>(server, ownerPath)).capabilities).toEqual([
      "react",
      "read_messages",
    ]);

    const again = await expectStatus<GrantList>(
      server,
      "POST",
      `${adminPath}/grants`,
      { capability: "react", roomId: roomId ?? 0 },
      200,
    );

    expect(again.grants).toHaveLength(2);
    await expectStatus<GrantList>(server, "DELETE", `${adminPath}/grants/${react?.id}`, null, 200);
    expect((await get<PersonalAgent>(server, ownerPath)).capabilities).toEqual(["read_messages"]);
    await expectStatus<PersonalAgent>(
      server,
      "PUT",
      `${ownerPath}/access`,
      { roomIds: [roomId ?? 0], capabilities: ["post_messages"] },
      200,
    );
    const replaced = await get<GrantList>(server, `${adminPath}/grants`);
    expect(replaced.grants.filter((g) => !g.revoked).map((g) => g.capability)).toEqual([
      "post_messages",
    ]);
    expect(replaced.grants.find((g) => g.capability === "read_messages")?.status).toBe("revoked");

    const edited = await expectStatus<BotChange>(
      server,
      "PATCH",
      adminPath,
      {
        name: "Renamed",
        iconName: "claude",
        agent: {
          provider: "Provider",
          runtime: "Runtime",
          description: "Updated",
          dailyMessageCap: "23",
          dailyBoardPostCap: "4",
          dailyExternalActionCap: "2",
        },
      },
      200,
    );

    expect(edited.bot.agent).toMatchObject({
      dailyMessageCap: 23,
      dailyBoardPostCap: 4,
      dailyExternalActionCap: 2,
    });
    expect(await get<PersonalAgent>(server, ownerPath)).toMatchObject({
      name: "Renamed",
      iconName: "claude",
      provider: "Provider",
      runtime: "Runtime",
      description: "Updated",
      dailyMessageCap: 23,
    });
    await expectStatus<PersonalAgent>(
      server,
      "PATCH",
      ownerPath,
      { name: "Owner rename", provider: "Owner provider", dailyMessageCap: 31 },
      200,
    );
    expect(await get<Bot>(server, adminPath)).toMatchObject({
      name: "Owner rename",
      agent: { provider: "Owner provider", dailyMessageCap: 31, dailyBoardPostCap: 4 },
    });
    expect(
      (await get<BotList>(server, "/api/v1/admin/bots")).bots.find(
        (b) => b.id === created.agent.userId,
      )?.name,
    ).toBe("Owner rename");

    const profile = () => get<AgentProfile>(server, `/api/v1/agents/${created.agent.id}`);

    for (const enabled of [false, true]) {
      await expectStatus<Json>(
        server,
        "PATCH",
        "/api/v1/admin/workspace",
        { memberAgentsEnabled: enabled },
        200,
      );

      const active = (await get<GrantList>(server, `${adminPath}/grants`)).grants.filter(
        (g) => g.status === "active",
      );

      expect(active.map((g) => g.capability)).toEqual(enabled ? ["post_messages"] : []);
      expect((await profile()).grants?.grants.map((g) => g.capability)).toEqual(
        active.map((g) => g.capability),
      );
    }

    const suspended = await expectStatus<BotChange>(
      server,
      "POST",
      `${adminPath}/kill_switch`,
      null,
      200,
    );

    expect(suspended.bot.agent?.suspended).toBe(true);
    expect(await get<PersonalAgent>(server, ownerPath)).toMatchObject({
      suspended: true,
      capabilities: [],
    });
    expect(
      (await get<GrantList>(server, `${adminPath}/grants`)).grants.find((g) => !g.revoked)?.status,
    ).toBe("inactive");
    expect((await profile()).grants).toEqual({ legacy: false, grants: [] });
    await expectStatus<Json>(server, "DELETE", adminPath, null, 200);
    expect((await send(server, "GET", ownerPath)).status).toBe(404);
    expect((await get<PersonalAgentList>(server, "/api/v1/me/agents")).agents).toEqual([]);
    expect(
      (await get<BotList>(server, "/api/v1/admin/bots")).bots.some(
        (b) => b.id === created.agent.userId,
      ),
    ).toBe(false);
    expect((await send(server, "GET", adminPath)).status).toBe(404);
    server.reset();
    expect((await send(server, "GET", adminPath)).status).toBe(404);
    expect((await get<PersonalAgentList>(server, "/api/v1/me/agents")).agents).toEqual([]);
    expect((await get<Bot>(server, `/api/v1/admin/bots/${BOT_ID}`)).agent?.suspended).toBe(false);

    const fresh = await expectStatus<PersonalAgentCreated>(
      server,
      "POST",
      "/api/v1/me/agents",
      {
        name: "Fresh helper",
        roomIds: [],
        capabilities: [],
      },
      201,
    );

    expect(fresh.agent.credentials).toHaveLength(1);
    expect(fresh.agent.credentials[0]).toMatchObject({
      name: "Primary token",
      state: "active",
      connection: null,
    });
    expect(
      (await get<CredentialList>(server, `/api/v1/admin/bots/${fresh.agent.userId}/credentials`))
        .credentials,
    ).toHaveLength(1);
  });

  it("keeps personal policy and OAuth revocation in the shared admin record", async () => {
    const { server } = harness();

    const created = await expectStatus<PersonalAgentCreated>(
      server,
      "POST",
      "/api/v1/me/agents",
      {
        name: "Connected helper",
        roomIds: [],
        capabilities: [],
      },
      201,
    );

    const ownerPath = `/api/v1/me/agents/${created.agent.id}`;
    const adminPath = `/api/v1/admin/bots/${created.agent.userId}`;
    await expectStatus<Json>(
      server,
      "PATCH",
      adminPath,
      { name: "Must not save", webhookUrl: "https://agents.example/webhook" },
      422,
    );
    expect((await get<Bot>(server, adminPath)).name).toBe("Connected helper");

    for (const grant of [
      { capability: "react", roomId: null },
      { capability: "external_action", roomId: null },
      { capability: "react", roomId: 999999 },
    ]) {
      await expectStatus<Json>(server, "POST", `${adminPath}/grants`, grant, 422);
    }

    await expectStatus<Json>(
      server,
      "PUT",
      `${adminPath}/github_connection`,
      { accessToken: "" },
      422,
    );

    const linked = await expectStatus<BotChange>(
      server,
      "PUT",
      `${adminPath}/github_connection`,
      { accessToken: "mock-github-token" },
      200,
    );

    const signed = await expectStatus<BotChange>(
      server,
      "POST",
      `${adminPath}/webhook_secret`,
      null,
      200,
    );

    expect(signed.bot.signingSecret).toMatch(/^whsec_/);
    const reloaded = await get<Bot>(server, adminPath);
    expect(reloaded).toMatchObject({
      webhookUrl: null,
      github: linked.bot.github,
      signingSecret: signed.bot.signingSecret,
    });
    await expectStatus<BotChange>(server, "DELETE", `${adminPath}/github_connection`, null, 200);
    expect((await get<Bot>(server, adminPath)).github).toBeNull();
    await expectStatus<Json>(
      server,
      "POST",
      "/__mock/oauth-connection",
      { agentId: created.agent.id, clientName: "Connected app" },
      200,
    );
    const connected = (await get<PersonalAgent>(server, ownerPath)).credentials[0];
    expect(connected?.kind).toBe("oauth");
    await expectStatus<CredentialList>(
      server,
      "DELETE",
      `${adminPath}/credentials/${connected?.id}`,
      null,
      200,
    );
    await expectStatus<Json>(
      server,
      "POST",
      "/__mock/oauth-reuse",
      { credentialId: connected?.id ?? 0 },
      200,
    );
    expect((await get<PersonalAgent>(server, ownerPath)).credentials[0]).toMatchObject({
      state: "revoked",
      connection: { revokedReason: "tokenReused" },
    });
    expect(
      (await get<CredentialList>(server, `${adminPath}/credentials`)).credentials[0]?.state,
    ).toBe("revoked");
    await expectStatus<Json>(server, "DELETE", ownerPath, null, 200);
    expect((await send(server, "GET", adminPath)).status).toBe(404);
    expect((await send(server, "GET", `${adminPath}/credentials`)).status).toBe(404);
    server.reset();
    expect((await get<PersonalAgentList>(server, "/api/v1/me/agents")).agents).toEqual([]);
  });

  it("keeps revoked personal grant history and frees removed agents' creation slots", async () => {
    const { server } = harness();

    const room = await expectStatus<Json>(
      server,
      "POST",
      "/api/v1/rooms",
      {
        type: "closed",
        clientRoomId: "c248bb46-045a-440d-bd4a-876e8cbd1f16",
        name: "Agent room",
        iconName: null,
        userIds: [1, 2],
      },
      201,
    );

    const roomId = field(field(room, "room"), "id");
    await expectStatus<Json>(
      server,
      "PATCH",
      "/api/v1/admin/workspace",
      { memberAgentLimit: 1 },
      200,
    );
    await expectStatus<Json>(server, "POST", "/__mock/viewer-role", { role: "member" }, 200);

    const created = await expectStatus<PersonalAgentCreated>(
      server,
      "POST",
      "/api/v1/me/agents",
      {
        name: "Member helper",
        roomIds: [roomId ?? 0],
        capabilities: ["read_messages"],
      },
      201,
    );

    await expectStatus<Json>(server, "POST", "/__mock/viewer-role", { role: "administrator" }, 200);
    const adminPath = `/api/v1/admin/bots/${created.agent.userId}`;
    const ownerPath = `/api/v1/me/agents/${created.agent.id}`;

    for (const capability of ["external_action", "fizzy", "dm_anyone"]) {
      await expectStatus<Json>(
        server,
        "POST",
        `${adminPath}/grants`,
        { capability, roomId: roomId ?? 0 },
        422,
      );
    }

    await expectStatus<Json>(
      server,
      "PATCH",
      `/api/v1/rooms/${roomId}`,
      { type: "closed", userIds: [2] },
      200,
    );
    expect(await get<PersonalAgent>(server, ownerPath)).toMatchObject({
      roomIds: [],
      capabilities: [],
    });
    const history = await get<GrantList>(server, `${adminPath}/grants`);
    expect(history.grants).toMatchObject([
      { capability: "read_messages", revoked: true, status: "revoked" },
    ]);
    expect(history.rooms).toEqual([]);
    await expectStatus<Json>(
      server,
      "POST",
      `${adminPath}/grants`,
      { capability: "react", roomId: roomId ?? 0 },
      422,
    );
    await expectStatus<Json>(server, "DELETE", adminPath, null, 200);
    await expectStatus<Json>(server, "POST", "/__mock/viewer-role", { role: "member" }, 200);

    const replacement = await expectStatus<PersonalAgentCreated>(
      server,
      "POST",
      "/api/v1/me/agents",
      {
        name: "Replacement helper",
        roomIds: [],
        capabilities: [],
      },
      201,
    );

    expect(replacement.agent.credentials).toHaveLength(1);
    expect(replacement.agent.id).not.toBe(created.agent.id);
  });

  it("revokes personal grants when a room is deleted", async () => {
    const { server } = harness();
    const choices = await get<PersonalAgentList>(server, "/api/v1/me/agents");
    const roomId = choices.rooms[0]?.id;
    expect(roomId).toBeDefined();

    const created = await expectStatus<PersonalAgentCreated>(
      server,
      "POST",
      "/api/v1/me/agents",
      { name: "Room helper", roomIds: [roomId ?? 0], capabilities: ["read_messages"] },
      201,
    );

    await expectStatus<Json>(server, "DELETE", `/api/v1/rooms/${roomId}`, null, 200);
    expect(await get<PersonalAgent>(server, `/api/v1/me/agents/${created.agent.id}`)).toMatchObject(
      {
        roomIds: [],
        capabilities: [],
      },
    );

    const history = await get<GrantList>(
      server,
      `/api/v1/admin/bots/${created.agent.userId}/grants`,
    );

    expect(history.grants).toMatchObject([
      { capability: "read_messages", roomName: "Deleted room", revoked: true, status: "revoked" },
    ]);
  });

  it("keeps personal agents manageable while refusing bot keys", async () => {
    const { server } = harness();

    const created = await expectStatus<Json>(
      server,
      "POST",
      "/api/v1/me/agents",
      {
        name: "Personal helper",
        roomIds: [],
        capabilities: [],
      },
      201,
    );

    const userId = field(field(created, "agent"), "userId");
    const list = await get<BotList>(server, "/api/v1/admin/bots");
    const personal = list.bots.find((bot) => bot.id === userId);
    expect(personal).toMatchObject({ supportsBotKey: false });
    const detail = await get<Bot>(server, `/api/v1/admin/bots/${userId}`);
    Schema.decodeUnknownSync(BotSchema)(detail);
    expect(detail).toMatchObject({
      supportsBotKey: false,
      canAdminister: true,
      avatarAttached: false,
    });
    expect(detail.agent).not.toBeNull();

    const refused = await expectStatus<Json>(
      server,
      "PUT",
      `/api/v1/admin/bots/${userId}/key`,
      null,
      422,
    );

    expect(errorOf(refused).message).toBe("Bot key is not available to personal agents");
  });

  it("answer the contract's shapes", async () => {
    const { server } = harness();
    const list = await get<BotList>(server, "/api/v1/admin/bots");

    Schema.decodeUnknownSync(BotListSchema)(list);
    expect(list.bots.map((bot) => bot.id)).toContain(BOT_ID);

    Schema.decodeUnknownSync(BotSchema)(await get<Bot>(server, `/api/v1/admin/bots/${BOT_ID}`));
    Schema.decodeUnknownSync(GrantListSchema)(
      await get<GrantList>(server, `/api/v1/admin/bots/${BOT_ID}/grants`),
    );
  });

  it("make a bot and show its key", async () => {
    const { server } = harness();

    const key = await expectStatus<BotKey>(
      server,
      "POST",
      "/api/v1/admin/bots",
      { name: "Robo", iconName: null, webhookUrl: null, avatar: null },
      200,
    );

    Schema.decodeUnknownSync(BotKeySchema)(key);
    expect(key.key.startsWith(`${key.id}-`)).toBe(true);

    const refused = await expectStatus<Json>(
      server,
      "POST",
      "/api/v1/admin/bots",
      { name: " ", iconName: null, webhookUrl: null, avatar: null },
      422,
    );

    expect(Object.keys(field(field(refused, "error"), "fields") ?? {})).toEqual(["name"]);
  });

  it("refuse a bot avatar that comes without its rendered picture", async () => {
    const { server } = harness();
    const cat = { type: "cat", color: "#eaa06f", face: "eyes", accessory: null };

    const refused = await expectStatus<Json>(
      server,
      "PATCH",
      `/api/v1/admin/bots/${BOT_ID}`,
      { botAvatar: cat },
      422,
    );

    expect(field(field(field(refused, "error"), "fields"), "botAvatar")).toEqual([
      "needs the picture rendered from it",
    ]);

    const bot = await get<Bot>(server, `/api/v1/admin/bots/${BOT_ID}`);

    expect(bot.botAvatar).toBeNull();
  });

  it("refuse a bad budget by its field, as the classic form does", async () => {
    const { server } = harness();

    const refused = await expectStatus<Json>(
      server,
      "PATCH",
      `/api/v1/admin/bots/${BOT_ID}`,
      { agent: { dailyMessageCap: "lots" } },
      422,
    );

    expect(errorOf(refused).tag).toBe("Validation");

    const change = await expectStatus<BotChange>(
      server,
      "PATCH",
      `/api/v1/admin/bots/${BOT_ID}`,
      { name: "Helper", agent: { dailyMessageCap: "5", dailyBoardPostCap: "" } },
      200,
    );

    Schema.decodeUnknownSync(BotChangeSchema)(change);
    expect(change.bot.name).toBe("Helper");
    expect(change.bot.agent?.dailyMessageCap).toBe(5);
  });

  it("issue and revoke a credential, giving a legacy bot its agent", async () => {
    const { server } = harness();

    const legacy = (await get<BotList>(server, "/api/v1/admin/bots")).bots.find(
      (bot) => bot.name === "Deploy Bot",
    );

    expect(legacy).toBeDefined();

    const path = `/api/v1/admin/bots/${legacy?.id}`;

    expect((await get<Bot>(server, path)).agent).toBeNull();

    const created = await expectStatus<CredentialCreated>(
      server,
      "POST",
      `${path}/credentials`,
      { name: "ci", expiresAt: null },
      200,
    );

    Schema.decodeUnknownSync(CredentialCreatedSchema)(created);
    expect((await get<Bot>(server, path)).agent).not.toBeNull();

    const revoked = await expectStatus<CredentialList>(
      server,
      "DELETE",
      `${path}/credentials/${created.credentials.credentials[0]?.id}`,
      null,
      200,
    );

    expect(revoked.credentials[0]?.state).toBe("revoked");
  });

  it("grant once, and refuse a webhook secret to a bot with no webhook", async () => {
    const { server } = harness();
    const path = `/api/v1/admin/bots/${BOT_ID}/grants`;

    await send(server, "POST", path, { capability: "react", roomId: null });

    const again = await expectStatus<GrantList>(
      server,
      "POST",
      path,
      { capability: "react", roomId: null },
      200,
    );

    expect(again.grants).toHaveLength(1);
    expect(again.legacy).toBe(false);

    const legacy = (await get<BotList>(server, "/api/v1/admin/bots")).bots.find(
      (bot) => bot.name === "Deploy Bot",
    );

    const refused = await expectStatus<Json>(
      server,
      "POST",
      `/api/v1/admin/bots/${legacy?.id}/webhook_secret`,
      null,
      422,
    );

    expect(errorOf(refused).message).toBe("Set a webhook URL before generating a signing secret.");
  });
});
