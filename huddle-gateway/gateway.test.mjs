import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import { once } from "node:events";
import test from "node:test";
import { WebSocket, WebSocketServer } from "ws";
import { createGateway } from "./gateway.mjs";

const TOKEN = "header.payload.signature";
const GRANT = Object.freeze({ grant_id: 17, room_name: "opaque-room", identity: "opaque-identity" });
const SECRET = "gateway-secret-for-tests";
const API_KEY = "livekit-api-key-for-tests";
const API_SECRET = "livekit-api-secret-for-tests-which-is-long";

function json(response, status, body) {
  const encoded = JSON.stringify(body);
  response.writeHead(status, { "content-type": "application/json", "content-length": Buffer.byteLength(encoded) });
  response.end(encoded);
}

async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
}

async function closeServer(server) {
  server.closeAllConnections?.();
  await new Promise((resolve) => server.close(() => resolve()));
}

async function readJson(request) {
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  return JSON.parse(Buffer.concat(chunks).toString("utf8"));
}

async function waitFor(predicate, timeoutMs = 1_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  assert.fail("condition was not met before timeout");
}

async function websocketAttempt(url, options = {}) {
  return new Promise((resolve) => {
    const socket = new WebSocket(url, options);
    const messages = [];
    socket.on("message", (data, isBinary) => messages.push({ data, isBinary }));
    let settled = false;
    socket.once("open", () => {
      settled = true;
      resolve({ socket, status: 101, messages });
    });
    socket.once("unexpected-response", (_request, response) => {
      response.resume();
      settled = true;
      resolve({ socket, status: response.statusCode, messages });
    });
    socket.once("error", () => {
      if (!settled) resolve({ socket, status: 0 });
    });
  });
}

async function rawRequest(port, target) {
  return new Promise((resolve, reject) => {
    const socket = net.connect(port, "127.0.0.1");
    const chunks = [];
    socket.once("connect", () => {
      socket.write(`GET ${target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n`);
    });
    socket.on("data", (chunk) => chunks.push(chunk));
    socket.once("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    socket.once("error", reject);
  });
}

async function createHarness(overrides = {}) {
  const state = {
    authorizeCalls: 0,
    authorizeStatus: 200,
    authorizeHook: null,
    active: true,
    grantCheckStatus: null,
    stallAuthorizeBody: false,
    seenAuthorization: [],
    grantChecks: 0,
    grantCheckUrls: [],
    leftPosts: [],
    leftStatus: 200,
    upstreamConnections: 0,
    upstreamUrls: [],
    sendFirstSignal: (upstream) => upstream.send(Buffer.from("first-signal")),
    upstreamSockets: new Set(),
    removals: [],
    removalHook: null,
    decisions: [],
    fatals: [],
  };

  const campfire = http.createServer(async (request, response) => {
    if (request.method === "POST" && request.url === "/internal/huddle/authorize") {
      state.authorizeCalls += 1;
      state.seenAuthorization.push(request.headers.authorization);
      await readJson(request);
      if (state.authorizeHook) {
        const result = await state.authorizeHook(state.authorizeCalls);
        if (result) return json(response, result.status, result.body ?? {});
      }
      if (state.stallAuthorizeBody) {
        response.writeHead(200, { "content-type": "application/json" });
        response.flushHeaders();
        return;
      }
      return json(response, state.authorizeStatus, state.authorizeStatus === 200 ? GRANT : {});
    }

    const match = request.url?.match(/^\/internal\/huddle\/grants\/([^/?]+)(\?.*)?$/);
    if (request.method === "GET" && match) {
      state.grantChecks += 1;
      state.grantCheckUrls.push(request.url);
      assert.equal(request.headers["x-huddle-gateway-secret"], SECRET);
      const status = state.grantCheckStatus ?? (state.active ? 200 : 403);
      return json(response, status, status === 200 ? GRANT : {});
    }
    const leftMatch = request.url?.match(/^\/internal\/huddle\/grants\/([^/?]+)\/left$/);
    if (request.method === "POST" && leftMatch) {
      const body = await readJson(request);
      state.leftPosts.push({
        grantId: leftMatch[1],
        body,
        secret: request.headers["x-huddle-gateway-secret"],
      });
      return json(response, state.leftStatus, {});
    }
    response.writeHead(404).end();
  });
  const campfirePort = await listen(campfire);

  const upstreamWss = new WebSocketServer({ noServer: true });
  const livekit = http.createServer(async (request, response) => {
    if (request.method === "GET" && ["/rtc/validate", "/rtc/v1/validate"].includes(new URL(request.url, "http://local").pathname)) {
      state.upstreamUrls.push(request.url);
      response.writeHead(200, { "content-type": "text/plain" }).end("OK");
      return;
    }
    if (request.method === "POST" && request.url === "/twirp/livekit.RoomService/RemoveParticipant") {
      const removal = { body: await readJson(request), authorization: request.headers.authorization };
      state.removals.push(removal);
      const status = state.removalHook ? await state.removalHook(state.removals.length, removal) : 200;
      return json(response, status ?? 200, {});
    }
    response.writeHead(404).end();
  });
  livekit.on("upgrade", (request, socket, head) => {
    const parsed = new URL(request.url, "http://local");
    if (!["/rtc", "/rtc/v1"].includes(parsed.pathname)) return socket.destroy();
    upstreamWss.handleUpgrade(request, socket, head, (upstream) => {
      state.upstreamConnections += 1;
      state.upstreamUrls.push(request.url);
      state.upstreamSockets.add(upstream);
      upstream.once("close", () => state.upstreamSockets.delete(upstream));
      state.sendFirstSignal?.(upstream);
    });
  });
  const livekitPort = await listen(livekit);

  const gateway = createGateway({
    listenPort: 0,
    campfireUrl: `http://127.0.0.1:${campfirePort}`,
    internalUrl: `http://127.0.0.1:${livekitPort}`,
    gatewaySecret: SECRET,
    livekitApiKey: API_KEY,
    livekitApiSecret: API_SECRET,
    checkIntervalMs: overrides.checkIntervalMs ?? 30,
    requestTimeoutMs: overrides.requestTimeoutMs ?? 1_000,
    reconnectGraceMs: overrides.reconnectGraceMs ?? 80,
    removalDeadlineMs: overrides.removalDeadlineMs ?? 500,
    onDecision: (decision) => state.decisions.push(decision),
    onFatal: (fatal) => state.fatals.push(fatal),
  });
  const gatewayAddress = await gateway.start();

  return {
    state,
    gateway,
    gatewayPort: gatewayAddress.port,
    async close() {
      await gateway.close();
      for (const socket of state.upstreamSockets) socket.terminate();
      upstreamWss.close();
      await closeServer(campfire);
      await closeServer(livekit);
    },
  };
}

test("rejects a saved token before opening an upstream socket", async (t) => {
  const harness = await createHarness();
  t.after(() => harness.close());
  harness.state.authorizeStatus = 403;

  const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);

  assert.equal(result.status, 403);
  assert.equal(harness.state.upstreamConnections, 0);
  assert.deepEqual(harness.state.seenAuthorization, [`Bearer ${TOKEN}`]);
});

for (const path of ["/rtc", "/rtc/v1"]) {
  test(`reports a full room through ${path}'s SDK validation path`, async (t) => {
    const harness = await createHarness();
    t.after(() => harness.close());
    harness.state.authorizeStatus = 409;

    const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}${path}?access_token=${TOKEN}`);
    assert.equal(result.status, 403);
    const validation = await fetch(`http://127.0.0.1:${harness.gatewayPort}${path}/validate?access_token=${TOKEN}`);
    assert.equal(validation.status, 403);
    assert.equal(await validation.text(), "This voice room is full\n");
    assert.equal(validation.headers.get("cache-control"), "no-store");
    assert.equal(harness.state.upstreamConnections, 0);
  });
}

// The queries livekit-client 2.22.3 builds: /rtc joining and reconnecting, then /rtc/v1.
const CLIENT_QUERIES = [
  ["/rtc", {
    access_token: TOKEN, auto_subscribe: "1", sdk: "js", version: "2.22.3", protocol: "17", client_protocol: "1",
    device_model: "Pixel 9", os: "Android", os_version: "16", browser: "Chrome", browser_version: "143.0",
    adaptive_stream: "1", network: "wifi",
  }],
  ["/rtc", {
    access_token: TOKEN, reconnect: "1", sid: "PA_abc123", auto_subscribe: "0", sdk: "js", version: "2.22.3",
    protocol: "17", client_protocol: "1", reconnect_reason: "2",
  }],
  ["/rtc/v1", { access_token: TOKEN, join_request: "CAESBh-LCAAA_w==" }],
];

for (const [path, query] of CLIENT_QUERIES) {
  test(`forwards the client's own ${path} parameters and no others (${Object.keys(query).length})`, async (t) => {
    const harness = await createHarness();
    t.after(() => harness.close());
    const others = "publish=x&%70ublish=y&attributes=e30%3D&metadata=m&auto_subscribe_data_track=1&PUBLISH=z&publish";
    const search = `${others}&${new URLSearchParams(query)}&${others}`;

    const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}${path}?${search}`);
    assert.equal(result.status, 101);
    result.socket.terminate();
    const validation = await fetch(`http://127.0.0.1:${harness.gatewayPort}${path}/validate?${search}`);
    assert.equal(validation.status, 200);

    assert.equal(harness.state.upstreamUrls.length, 2);
    for (const [index, url] of harness.state.upstreamUrls.entries()) {
      const forwarded = new URL(url, "http://local");
      assert.equal(forwarded.pathname, index === 0 ? path : `${path}/validate`);
      assert.deepEqual([...forwarded.searchParams], Object.entries(query));
    }
  });
}

test("removes a participant if capacity is refused after the upstream signal", async (t) => {
  const harness = await createHarness();
  t.after(() => harness.close());
  harness.state.authorizeHook = async (call) => ({ status: call === 1 ? 200 : 409, body: GRANT });

  const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(result.status, 403);
  assert.equal(harness.state.upstreamConnections, 1);
  await waitFor(() => harness.state.removals.length === 1);
  const validation = await fetch(`http://127.0.0.1:${harness.gatewayPort}/rtc/validate?access_token=${TOKEN}`);
  assert.equal(validation.status, 403);
  assert.equal(await validation.text(), "This voice room is full\n");
});

for (const path of ["/rtc", "/rtc/v1"]) {
  for (const delayed of [false, true]) {
    test(`reports a full stage through ${path}, delayed admission ${delayed}`, async (t) => {
      const harness = await createHarness();
      t.after(() => harness.close());
      harness.state.authorizeHook = async (call) => ({
        status: delayed && call === 1 ? 200 : 409,
        body: delayed && call === 1 ? GRANT : { error: "StageAudienceFull", message: "This stage is full" },
      });
      const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}${path}?access_token=${TOKEN}`);
      assert.equal(result.status, 403);
      const validation = await fetch(`http://127.0.0.1:${harness.gatewayPort}${path}/validate?access_token=${TOKEN}`);
      assert.equal(validation.status, 403);
      assert.equal(await validation.text(), "This stage is full\n");
      assert.equal(validation.headers.get("cache-control"), "no-store");
      assert.equal(harness.state.upstreamConnections, delayed ? 1 : 0);
      if (delayed) await waitFor(() => harness.state.removals.length === 1);
    });
  }
}

test("reauthorizes after the first upstream signal and removes a revoked participant before upgrade", async (t) => {
  const harness = await createHarness({ requestTimeoutMs: 500 });
  t.after(() => harness.close());
  let releaseSecond;
  let secondStarted;
  const secondStartedPromise = new Promise((resolve) => { secondStarted = resolve; });
  const releaseSecondPromise = new Promise((resolve) => { releaseSecond = resolve; });
  harness.state.authorizeHook = async (call) => {
    if (call !== 2) return null;
    secondStarted();
    await releaseSecondPromise;
    return { status: 403 };
  };

  const attempt = websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc/v1?access_token=${TOKEN}&reconnect=1`);
  await secondStartedPromise;
  releaseSecond();
  const result = await attempt;

  assert.equal(result.status, 403);
  assert.equal(harness.state.authorizeCalls, 2);
  await waitFor(() => harness.state.removals.length === 1);
  assert.deepEqual(harness.state.removals[0].body, { room: GRANT.room_name, identity: GRANT.identity });
  assert.match(harness.state.removals[0].authorization, /^Bearer [^.]+\.[^.]+\.[^.]+$/);
});

test("cleans up a fresh join when the client aborts during post-authorization", async (t) => {
  const harness = await createHarness();
  t.after(() => harness.close());
  const { state, gatewayPort } = harness;
  state.authorizeHook = (call) => {
    if (call === 2) state.stallAuthorizeBody = true;
  };

  const client = net.connect(gatewayPort, "127.0.0.1");
  client.write(
    `GET /rtc?access_token=${TOKEN} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\n` +
    "Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
  );
  await waitFor(() => state.authorizeCalls === 2);
  client.resetAndDestroy();

  await waitFor(() => state.leftPosts.length === 1 && state.removals.length === 1);
  assert.equal(state.leftPosts[0].grantId, String(GRANT.grant_id));
  assert.deepEqual(state.removals[0].body, { room: GRANT.room_name, identity: GRANT.identity });
  assert.ok(state.decisions.some(({ type }) => type === "reconnect_grace_expired"));
});

test("rejects an abnormal upstream close after the first signal and cleans up after grace", async (t) => {
  const harness = await createHarness();
  t.after(() => harness.close());
  const { state, gatewayPort } = harness;
  state.sendFirstSignal = (upstream) => {
    upstream.send(Buffer.from("JoinResponse"), () => upstream.terminate());
  };
  state.authorizeHook = async (call) => {
    if (call === 2) await waitFor(() => state.upstreamSockets.size === 0);
    return null;
  };

  const result = await websocketAttempt(`ws://127.0.0.1:${gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(state.authorizeCalls, 2);
  assert.equal(result.status, 503);
  assert.deepEqual(result.messages, []);
  assert.ok(!state.decisions.some(({ type }) => type === "connection_terminal_signal_forwarded"));
  await waitFor(() => state.leftPosts.length === 1 && state.removals.length === 1);
  assert.equal(state.leftPosts[0].grantId, String(GRANT.grant_id));
  assert.deepEqual(state.removals[0].body, { room: GRANT.room_name, identity: GRANT.identity });
});

const leaveSignal = Buffer.from("Leave{RECONNECT}");

function terminalResume({ state, gatewayPort }, status = 200, code = 4001) {
  const postAuth = state.authorizeCalls + 2;
  state.sendFirstSignal = (upstream) => {
    upstream.send(leaveSignal);
    upstream.send("last signal");
    if (code === null) upstream.close();
    else upstream.close(code, "reconnect");
  };
  state.authorizeHook = async (call) => {
    if (call !== postAuth) return null;
    // Hold post-authorization until LiveKit has completed the close handshake.
    await waitFor(() => state.upstreamSockets.size === 0);
    return { status, body: GRANT };
  };
  return websocketAttempt(`ws://127.0.0.1:${gatewayPort}/rtc?access_token=${TOKEN}&reconnect=1`);
}

test("forwards final signals after post-authorization without cleaning up a never-owned lease", async (t) => {
  const harness = await createHarness();
  t.after(() => harness.close());
  const { state } = harness;
  const result = await terminalResume(harness);
  assert.equal(state.authorizeCalls, 2);
  assert.equal(result.status, 101);
  const [code, reason] = await once(result.socket, "close");
  assert.equal(code, 4001);
  assert.equal(reason.toString(), "reconnect");
  assert.deepEqual(result.messages, [
    { data: leaveSignal, isBinary: true },
    { data: Buffer.from("last signal"), isBinary: false },
  ]);
  assert.ok(state.decisions.some(({ type }) => type === "connection_terminal_signal_forwarded"));
  const checks = state.grantChecks;
  await new Promise((resolve) => setTimeout(resolve, 160));
  assert.equal(state.grantChecks, checks);
  assert.deepEqual(state.leftPosts, []);
  assert.deepEqual(state.removals, []);
});

test("rejects a revoked terminal resume and enforces removal without forwarding signals", async (t) => {
  const harness = await createHarness();
  t.after(() => harness.close());
  const result = await terminalResume(harness, 403);
  assert.equal(harness.state.authorizeCalls, 2);
  assert.equal(result.status, 403);
  assert.deepEqual(result.messages, []);
  assert.equal(harness.state.removals.length, 1);
  assert.deepEqual(harness.state.removals[0].body, { room: GRANT.room_name, identity: GRANT.identity });
});

test("a terminal resume during grace still cleans up the previous owner once", async (t) => {
  const harness = await createHarness({ reconnectGraceMs: 180 });
  t.after(() => harness.close());
  const { state } = harness;
  const first = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(first.status, 101);
  first.socket.close();
  await once(first.socket, "close");
  await waitFor(() => state.upstreamSockets.size === 0);
  const result = await terminalResume(harness, 200, null);
  assert.equal(state.authorizeCalls, 4);
  assert.equal(result.status, 101);
  const [code] = await once(result.socket, "close");
  assert.equal(code, 1000);
  assert.deepEqual(result.messages[0], { data: leaveSignal, isBinary: true });
  assert.deepEqual(state.removals, []);
  await waitFor(() => state.leftPosts.length === 1 && state.removals.length === 1);
  assert.equal(state.decisions.filter(({ type }) => type === "reconnect_grace_expired").length, 1);
});

test("periodic denial closes both sockets and triggers participant removal", async (t) => {
  const harness = await createHarness();
  t.after(() => harness.close());
  const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(result.status, 101);
  harness.state.active = false;
  await once(result.socket, "close");

  await waitFor(() => harness.state.removals.length === 1);
  assert.ok(harness.state.grantChecks >= 1);
  assert.equal(harness.state.upstreamSockets.size, 0);
  assert.ok(harness.state.decisions.some(({ type }) => type === "active_grant_denied"));
});

for (const [name, status] of [["revocation", 403], ["backend outage", 503]]) {
  test(`continues grant checks after signaling closes and removes on ${name}`, async (t) => {
    const harness = await createHarness({ reconnectGraceMs: 250 });
    t.after(() => harness.close());
    const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
    assert.equal(result.status, 101);
    result.socket.close();
    await once(result.socket, "close");

    harness.state.grantCheckStatus = status;
    await waitFor(() => harness.state.removals.length === 1);

    assert.ok(harness.state.grantChecks >= 1);
    assert.ok(harness.state.decisions.some(({ type }) => type === "active_grant_denied"));
  });
}

test("reports the participant as left after the reconnect grace expires", async (t) => {
  const harness = await createHarness({ reconnectGraceMs: 60 });
  t.after(() => harness.close());
  const before = Date.now();
  const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(result.status, 101);
  result.socket.close();
  await once(result.socket, "close");

  await waitFor(() => harness.state.leftPosts.length === 1);
  await waitFor(() => harness.state.removals.length === 1);
  // The left report runs unawaited beside the removal, so the POST
  // landing does not mean its emit has run yet.
  await waitFor(() => harness.state.decisions.some(({ type }) => type === "participant_left_reported"));

  const [report] = harness.state.leftPosts;
  assert.equal(report.grantId, "17");
  assert.equal(report.secret, SECRET);
  const disconnectedAt = Date.parse(report.body.disconnected_at);
  assert.ok(Number.isFinite(disconnectedAt));
  assert.ok(disconnectedAt >= before && disconnectedAt <= Date.now());
  assert.ok(harness.state.decisions.some(({ type }) => type === "participant_left_reported"));
});

test("grant checks during the reconnect grace enforce without recording liveness", async (t) => {
  const harness = await createHarness({ reconnectGraceMs: 250, checkIntervalMs: 30 });
  t.after(() => harness.close());
  const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(result.status, 101);
  await waitFor(() => harness.state.grantChecks >= 1);
  result.socket.close();
  await once(result.socket, "close");

  await waitFor(() => harness.state.leftPosts.length === 1);

  // Checks stop when the grace expires, so any enforcement-only check ran
  // inside it. Everything before the first one still had a connection.
  const firstEnforcementOnly = harness.state.grantCheckUrls.findIndex((url) => url.includes("record_seen=0"));
  assert.ok(firstEnforcementOnly >= 0, "expected an enforcement-only check during the grace");
  assert.ok(harness.state.grantCheckUrls.slice(0, firstEnforcementOnly).every((url) => !url.includes("record_seen=0")));
  assert.ok(harness.state.grantCheckUrls.slice(firstEnforcementOnly).every((url) => url.includes("record_seen=0")));
});

test("a failing left report changes nothing about removal", async (t) => {
  const harness = await createHarness({ reconnectGraceMs: 60 });
  t.after(() => harness.close());
  harness.state.leftStatus = 500;
  const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(result.status, 101);
  result.socket.close();
  await once(result.socket, "close");

  await waitFor(() => harness.state.leftPosts.length === 1);
  await waitFor(() => harness.state.removals.length === 1);
  // The left report runs unawaited beside the removal, so the POST
  // landing and the removal finishing do not mean its catch has recorded
  // the failure yet.
  await waitFor(() => harness.state.decisions.some(({ type }) => type === "participant_left_report_failed"));

  assert.deepEqual(harness.state.fatals, []);
  assert.ok(harness.state.decisions.some(({ type }) => type === "participant_left_report_failed"));
});

test("a reconnect inside the grace period cancels stale participant removal", async (t) => {
  const harness = await createHarness({ reconnectGraceMs: 120 });
  t.after(() => harness.close());
  const first = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(first.status, 101);
  first.socket.close();
  await once(first.socket, "close");

  const second = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}&reconnect=1`);
  assert.equal(second.status, 101);
  await new Promise((resolve) => setTimeout(resolve, 180));

  assert.equal(harness.state.removals.length, 0);
  assert.equal(harness.state.leftPosts.length, 0);
  assert.equal(second.socket.readyState, WebSocket.OPEN);
});

test("a replacement admission waits for an already-started removal", async (t) => {
  const harness = await createHarness({ reconnectGraceMs: 50, requestTimeoutMs: 500 });
  t.after(() => harness.close());
  let releaseRemoval;
  const removalReleased = new Promise((resolve) => { releaseRemoval = resolve; });
  harness.state.removalHook = async () => {
    await removalReleased;
    return 200;
  };

  const first = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(first.status, 101);
  first.socket.close();
  await once(first.socket, "close");
  await waitFor(() => harness.state.removals.length === 1);

  const replacement = websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}&reconnect=1`);
  await new Promise((resolve) => setTimeout(resolve, 50));
  assert.equal(harness.state.upstreamConnections, 1);
  releaseRemoval();
  const second = await replacement;

  assert.equal(second.status, 101);
  assert.equal(harness.state.upstreamConnections, 2);
});

test("signals a fatal enforcement failure when removal cannot finish by the deadline", async (t) => {
  const harness = await createHarness({ removalDeadlineMs: 120, requestTimeoutMs: 60 });
  t.after(() => harness.close());
  harness.state.removalHook = async () => 503;
  const result = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(result.status, 101);
  harness.state.active = false;
  await waitFor(() => harness.state.fatals.length === 1);

  assert.deepEqual(harness.state.fatals, [{ type: "enforcement_failure" }]);
  assert.ok(harness.state.removals.length >= 1);
  assert.ok(harness.state.decisions.some(({ type }) => type === "enforcement_failure"));
  const upstreamCount = harness.state.upstreamConnections;
  const validation = await fetch(`http://127.0.0.1:${harness.gatewayPort}/rtc/validate?access_token=${TOKEN}`);
  assert.equal(validation.status, 503);
  const admission = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(admission.status, 503);
  assert.equal(harness.state.upstreamConnections, upstreamCount);
});

test("fails closed on backend outage and unexpected authorization payloads", async (t) => {
  const outage = await createHarness();
  t.after(() => outage.close());
  outage.state.authorizeStatus = 503;
  const unavailable = await websocketAttempt(`ws://127.0.0.1:${outage.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(unavailable.status, 503);
  assert.equal(outage.state.upstreamConnections, 0);

  const malformed = await createHarness();
  t.after(() => malformed.close());
  malformed.state.authorizeHook = async () => ({ status: 200, body: { grant_id: 17, room_name: "opaque-room" } });
  const invalid = await websocketAttempt(`ws://127.0.0.1:${malformed.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(invalid.status, 503);
  assert.equal(malformed.state.upstreamConnections, 0);
});

test("times out stalled backend bodies and upstreams that never signal", async (t) => {
  const stalledBackend = await createHarness({ requestTimeoutMs: 60 });
  t.after(() => stalledBackend.close());
  stalledBackend.state.stallAuthorizeBody = true;
  const bodyTimeout = await websocketAttempt(`ws://127.0.0.1:${stalledBackend.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(bodyTimeout.status, 503);

  const stalledUpstream = await createHarness({ requestTimeoutMs: 60 });
  t.after(() => stalledUpstream.close());
  stalledUpstream.state.sendFirstSignal = null;
  const signalTimeout = await websocketAttempt(`ws://127.0.0.1:${stalledUpstream.gatewayPort}/rtc?access_token=${TOKEN}`);
  assert.equal(signalTimeout.status, 503);
  await waitFor(() => stalledUpstream.state.upstreamSockets.size === 0);
});

test("shutdown cancels a pending upgrade without waiting for its timeout", async (t) => {
  const harness = await createHarness({ requestTimeoutMs: 2_000 });
  t.after(() => harness.close());
  harness.state.sendFirstSignal = null;
  const pending = websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`);
  await waitFor(() => harness.state.upstreamConnections === 1);

  await Promise.race([
    harness.gateway.close(),
    new Promise((_, reject) => setTimeout(() => reject(new Error("gateway close timed out")), 300)),
  ]);
  const result = await pending;
  assert.notEqual(result.status, 101);
});

test("rejects unsupported and ambiguous request targets without exposing tokens", async (t) => {
  const harness = await createHarness();
  t.after(() => harness.close());

  const absolute = await rawRequest(harness.gatewayPort, `http://gateway.invalid/rtc?access_token=${TOKEN}`);
  assert.match(absolute, /^HTTP\/1\.1 400 /);
  const unsupported = await fetch(`http://127.0.0.1:${harness.gatewayPort}/admin?access_token=${TOKEN}`);
  assert.equal(unsupported.status, 404);
  assert.doesNotMatch(await unsupported.text(), new RegExp(TOKEN.replaceAll(".", "\\.")));
  const duplicate = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}&access_token=${TOKEN}`);
  assert.equal(duplicate.status, 401);
  const headerToken = await websocketAttempt(`ws://127.0.0.1:${harness.gatewayPort}/rtc?access_token=${TOKEN}`, {
    headers: { access_token: TOKEN },
  });
  assert.equal(headerToken.status, 401);
  assert.ok(harness.state.decisions.every((decision) => Object.keys(decision).join(",") === "type"));
  assert.doesNotMatch(JSON.stringify(harness.state.decisions), new RegExp(TOKEN.replaceAll(".", "\\.")));
});

test("proxies validation only after forwarding the exact token to Campfire", async (t) => {
  const harness = await createHarness();
  t.after(() => harness.close());

  const response = await fetch(`http://127.0.0.1:${harness.gatewayPort}/rtc/v1/validate?access_token=${TOKEN}`);

  assert.equal(response.status, 200);
  assert.equal(await response.text(), "OK");
  assert.deepEqual(harness.state.seenAuthorization, [`Bearer ${TOKEN}`]);
});
