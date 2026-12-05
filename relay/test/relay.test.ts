import { runDurableObjectAlarm, runInDurableObject, SELF } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, expect, it, vi } from "vitest";
import worker, { type Env } from "../src/index";

const { ALLOCATOR, SESSIONS } = env as Env;
const allocator = ALLOCATOR.get(ALLOCATOR.idFromName("allocator"));
const sockets = new Map<WebSocket, Promise<void>>();

function upgrade(path: string, ip = "192.0.2.1") {
  return new Request(`https://relay.test${path}`, {
    headers: { Upgrade: "websocket", "CF-Connecting-IP": ip },
  });
}

function open(response: Response) {
  expect(response.status).toBe(101);
  const socket = response.webSocket;
  if (!socket) throw new Error("Expected a WebSocket upgrade");
  socket.binaryType = "arraybuffer";

  const messages = new ReadableStream<string | ArrayBuffer>({
    start(controller) {
      socket.addEventListener("message", ({ data }) => controller.enqueue(data));
      socket.addEventListener("close", () => controller.close());
    },
  }).getReader();
  const closed = new Promise<void>((resolve) => {
    socket.addEventListener("close", () => {
      socket.close();
      sockets.delete(socket);
      resolve();
    });
  });
  sockets.set(socket, closed);
  socket.accept();

  async function nextMessage() {
    const { value, done } = await messages.read();
    if (done) throw new Error("Socket closed before the next message");
    return value;
  }

  return {
    socket,
    closed,
    nextMessage,
    async nextJson() {
      const message = await nextMessage();
      if (typeof message !== "string") throw new Error("Expected a JSON text frame");
      return JSON.parse(message);
    },
  };
}

async function host(ip?: string) {
  const connection = open(await SELF.fetch(upgrade("/v1/host", ip)));
  const control = await connection.nextJson();
  expect(control).toEqual({ type: "nameplate", value: expect.stringMatching(/^[1-9]\d*$/) });
  return { ...connection, nameplate: control.value as string };
}

async function client(nameplate: string, ip?: string) {
  return open(await SELF.fetch(upgrade(`/v1/client/${nameplate}`, ip)));
}

async function waitingSession(nameplate: string) {
  const sessionId = await allocator.resolve(nameplate);
  if (!sessionId) throw new Error("Expected the waiting host's session ID");
  return SESSIONS.get(SESSIONS.idFromName(sessionId));
}

async function pair() {
  const first = await host();
  const second = await client(first.nameplate);
  expect(await first.nextJson()).toEqual({ type: "paired" });
  expect(await second.nextJson()).toEqual({ type: "paired" });
  return { first, second };
}

afterEach(async () => {
  for (const socket of sockets.keys()) {
    if (socket.readyState === WebSocket.OPEN) socket.close(1000);
  }
  await Promise.all(sockets.values());
});

it("pairs a host and client and forwards text and binary frames unchanged", async () => {
  const { first, second } = await pair();
  const request = '{"t":"Request","id":1}';
  second.socket.send(request);
  expect(await first.nextMessage()).toBe(request);

  const reply = new Uint8Array([0, 127, 255]);
  first.socket.send(reply);
  expect(new Uint8Array(await second.nextMessage() as ArrayBuffer)).toEqual(reply);
});

it("accepts opaque routes and disables numeric nameplates in the public pilot", async () => {
  const pilot: Env = { ALLOCATOR, SESSIONS, REMOTE_ONLY: "true" };
  for (const path of ["/v1/host", "/v1/client/1"]) {
    expect((await worker.fetch(upgrade(path), pilot)).status).toBe(404);
  }
  const locator = `r${"P".repeat(24)}`;
  const first = open(await worker.fetch(upgrade(`/v2/host/${locator}`), pilot));
  expect(await first.nextJson()).toEqual({ type: "nameplate", value: locator });
  const second = open(await worker.fetch(upgrade(`/v2/client/${locator}`), pilot));
  expect(await first.nextJson()).toEqual({ type: "paired" });
  expect(await second.nextJson()).toEqual({ type: "paired" });
});

it("routes an opaque invitation separately from numeric nameplates", async () => {
  const locator = `r${"X".repeat(24)}`;
  const request = (path: string) => upgrade(path, "192.0.2.91");
  const invalid = await SELF.fetch(request("/v2/client/17"));
  expect(invalid.status).toBe(404);
  const first = open(await SELF.fetch(request(`/v2/host/${locator}`)));
  expect(await first.nextJson()).toEqual({ type: "nameplate", value: locator });
  const extraHost = open(await SELF.fetch(request(`/v2/host/${locator}`)));
  expect(await extraHost.nextJson()).toEqual({ type: "busy" });
  await extraHost.closed;

  expect(await allocator.resolve(locator)).toBeNull();
  const second = open(await SELF.fetch(request(`/v2/client/${locator}`)));
  expect(await first.nextJson()).toEqual({ type: "paired" });
  expect(await second.nextJson()).toEqual({ type: "paired" });
  const frame = new Uint8Array([23, 97, 153]);
  second.socket.send(frame);
  expect(new Uint8Array(await first.nextMessage() as ArrayBuffer)).toEqual(frame);

  const extraClient = open(await SELF.fetch(request(`/v2/client/${locator}`)));
  expect(await extraClient.nextJson()).toEqual({ type: "busy" });
  await extraClient.closed;
  second.socket.close(1000);
  expect(await first.nextJson()).toEqual({ type: "peer_gone" });
  await Promise.all([first.closed, second.closed]);
});

it("rejects a second client that resolved the same session while leaving the first pair connected", async () => {
  const first = await host();
  const session = await waitingSession(first.nameplate);

  const second = await client(first.nameplate);
  expect(await first.nextJson()).toEqual({ type: "paired" });
  expect(await second.nextJson()).toEqual({ type: "paired" });

  // Resume an upgrade that resolved the session before the first client consumed it.
  const competing = open(await session.fetch(upgrade(`/v1/client/${first.nameplate}`)));
  expect(await competing.nextJson()).toEqual({ type: "busy" });
  await competing.closed;

  second.socket.send("still connected");
  expect(await first.nextMessage()).toBe("still connected");
});

it("pairs exactly one of two concurrent client upgrades through the Worker", async () => {
  const first = await host();
  const contenders = await Promise.all([client(first.nameplate), client(first.nameplate)]);
  const controls = await Promise.all(contenders.map((connection) => connection.nextJson()));
  expect(controls.filter(({ type }) => type === "paired")).toHaveLength(1);
  const loser = controls.findIndex(({ type }) => type !== "paired");
  expect(["busy", "expired"]).toContain(controls[loser].type);
  await contenders[loser].closed;
  expect(await first.nextJson()).toEqual({ type: "paired" });
});

it("drops a host frame processed before the client pairs", async () => {
  const first = await host();
  let processed = false;
  await runInDurableObject(await waitingSession(first.nameplate), (instance) => {
    const forward = instance.webSocketMessage.bind(instance);
    const spy = vi.spyOn(instance, "webSocketMessage").mockImplementation(async (socket, message) => {
      spy.mockRestore();
      await forward(socket, message);
      processed = true;
    });
  });
  first.socket.send("before pairing");
  await vi.waitFor(() => expect(processed).toBe(true));

  const second = await client(first.nameplate);
  expect(await first.nextJson()).toEqual({ type: "paired" });
  expect(await second.nextJson()).toEqual({ type: "paired" });
  first.socket.send("after pairing");
  expect(await second.nextMessage()).toBe("after pairing");
});

it("sends expired and closes for an unknown nameplate", async () => {
  const unknown = await client("999");
  expect(await unknown.nextJson()).toEqual({ type: "expired" });
  await unknown.closed;
});

it("releases an unused nameplate after ten minutes via the allocator alarm", async () => {
  const started = Date.now();
  const first = await host();
  await runInDurableObject(allocator, (_instance, state) => {
    const expiry = state.storage.sql.exec<{ expires_at: number }>(
      "SELECT expires_at FROM nameplates WHERE nameplate = ?", Number(first.nameplate),
    ).one().expires_at;
    expect(expiry).toBeGreaterThanOrEqual(started + 600_000);
    expect(expiry).toBeLessThanOrEqual(Date.now() + 600_000);
    state.storage.sql.exec("UPDATE nameplates SET expires_at = 0 WHERE nameplate = ?", Number(first.nameplate));
  });
  expect(await runDurableObjectAlarm(allocator)).toBe(true);
  await runInDurableObject(allocator, (_instance, state) => {
    expect(state.storage.sql.exec(
      "SELECT nameplate FROM nameplates WHERE nameplate = ?", Number(first.nameplate),
    ).toArray()).toEqual([]);
  });

  const expired = await client(first.nameplate);
  expect(await expired.nextJson()).toEqual({ type: "expired" });
  await expired.closed;

  const nextHost = await host();
  expect(nextHost.nameplate).toBe(first.nameplate);
  first.socket.close(1000);
  await first.closed;
  const nextClient = await client(nextHost.nameplate);
  expect(await nextClient.nextJson()).toEqual({ type: "paired" });
});

it("expires waiting hosts and schedules a separate deadline for paired sockets", async () => {
  const started = Date.now();
  const first = await host();
  const session = await waitingSession(first.nameplate);
  const deadline = await runInDurableObject(session, (_instance, state) => state.storage.getAlarm());
  expect(deadline).toBeGreaterThanOrEqual(started + 600_000);
  expect(deadline).toBeLessThanOrEqual(Date.now() + 600_000);

  expect(await runDurableObjectAlarm(session)).toBe(true);
  expect(await first.nextJson()).toEqual({ type: "expired" });
  await first.closed;
  expect(await allocator.resolve(first.nameplate)).toBeNull();

  const nextHost = await host();
  expect(nextHost.nameplate).toBe(first.nameplate);
  const nextSession = await waitingSession(nextHost.nameplate);
  const pairedAt = Date.now();
  const nextClient = await client(nextHost.nameplate);
  expect(await nextHost.nextJson()).toEqual({ type: "paired" });
  expect(await nextClient.nextJson()).toEqual({ type: "paired" });
  const pairedDeadline = await runInDurableObject(nextSession, (_instance, state) => state.storage.getAlarm());
  expect(pairedDeadline).toBeGreaterThanOrEqual(pairedAt + 1_800_000);
  expect(pairedDeadline).toBeLessThanOrEqual(Date.now() + 1_800_000);
  expect(await runDurableObjectAlarm(nextSession)).toBe(true);
  expect(await nextHost.nextJson()).toEqual({ type: "expired" });
  expect(await nextClient.nextJson()).toEqual({ type: "peer_gone" });
  await Promise.all([nextHost.closed, nextClient.closed]);
});

it.each([
  ["binary", new Uint8Array(16 * 1024 + 1)],
  ["UTF-8", "ç".repeat(8 * 1024 + 1)],
] as const)("closes a paired connection before forwarding an oversized %s frame", async (_type, message) => {
  const { first, second } = await pair();
  second.socket.send(message);
  expect(await first.nextJson()).toEqual({ type: "peer_gone" });
  await Promise.all([first.closed, second.closed]);
});

it.each(["host", "client"])("sends peer_gone and closes the other side when the %s closes", async (side) => {
  const { first, second } = await pair();
  const [leaving, remaining] = side === "host" ? [first, second] : [second, first];
  leaving.socket.close(1000);
  expect(await remaining.nextJson()).toEqual({ type: "peer_gone" });
  await remaining.closed;
});

it("handles a socket error followed by close and notifies the peer", async () => {
  const first = await host();
  const session = await waitingSession(first.nameplate);
  const second = await client(first.nameplate);
  expect(await first.nextJson()).toEqual({ type: "paired" });
  expect(await second.nextJson()).toEqual({ type: "paired" });

  await runInDurableObject(session, async (instance, state) => {
    const [socket] = state.getWebSockets("host");
    await instance.webSocketError(socket);
    await instance.webSocketClose(socket);
  });
  expect(await second.nextJson()).toEqual({ type: "peer_gone" });
  await Promise.all([first.closed, second.closed]);
});

it("reuses the lowest nameplate after its waiting host disconnects", async () => {
  const first = await host();
  const session = await waitingSession(first.nameplate);
  const other = await host();
  expect(first.nameplate).toBe("1");
  expect(other.nameplate).toBe("2");
  first.socket.close(1000);
  await first.closed;
  expect(await allocator.resolve(first.nameplate)).toBeNull();
  expect(await runDurableObjectAlarm(session)).toBe(false);
  expect((await host()).nameplate).toBe(first.nameplate);
});

it("consumes a nameplate on first use and reuses it independently of the live pair", async () => {
  const { first, second } = await pair();
  const expired = await client(first.nameplate);
  expect(await expired.nextJson()).toEqual({ type: "expired" });
  await expired.closed;

  const nextHost = await host();
  expect(nextHost.nameplate).toBe(first.nameplate);
  second.socket.send("first pair");
  expect(await first.nextMessage()).toBe("first pair");
  first.socket.close(1000);
  expect(await second.nextJson()).toEqual({ type: "peer_gone" });
  await first.closed;

  const nextClient = await client(nextHost.nameplate);
  expect(await nextHost.nextJson()).toEqual({ type: "paired" });
  expect(await nextClient.nextJson()).toEqual({ type: "paired" });
  nextClient.socket.send("new pair");
  expect(await nextHost.nextMessage()).toBe("new pair");
});

it("returns 429 after twenty host requests from the same IP within a minute", async () => {
  const ip = "192.0.2.20";
  for (let count = 0; count < 20; count++) {
    const connection = await host(ip);
    connection.socket.close(1000);
    await connection.closed;
  }
  const limited = await SELF.fetch(upgrade("/v1/host", ip));
  expect(limited.status).toBe(429);
  expect(limited.headers.get("Date")).toBeTruthy();
  await host("192.0.2.21");

  await runInDurableObject(allocator, (_instance, state) => {
    state.storage.sql.exec("UPDATE host_requests SET expires_at = 0 WHERE ip = ?", ip);
  });
  await host(ip);
});

it("limits client upgrades across nameplates by IP and restores the allowance after a minute", async () => {
  const ip = "192.0.2.30";
  for (let count = 0; count < 20; count++) {
    const connection = await client(String(1000 + count), ip);
    expect(await connection.nextJson()).toEqual({ type: "expired" });
    await connection.closed;
  }

  const limited = await SELF.fetch(upgrade("/v1/client/999", ip));
  expect(limited.status).toBe(429);
  expect(limited.headers.get("Date")).toBeTruthy();
  await host(ip);
  const other = await client("999", "192.0.2.31");
  expect(await other.nextJson()).toEqual({ type: "expired" });
  await other.closed;

  await runInDurableObject(allocator, (_instance, state) => {
    state.storage.sql.exec("UPDATE client_requests SET expires_at = 0 WHERE ip = ?", ip);
  });
  const retried = await client("999", ip);
  expect(await retried.nextJson()).toEqual({ type: "expired" });
  await retried.closed;
});

it("sets Date on HEAD /, error responses and WebSocket upgrades", async () => {
  const head = await SELF.fetch("https://relay.test/", { method: "HEAD" });
  expect(head.status).toBe(204);
  expect(await head.text()).toBe("");

  const missing = await SELF.fetch("https://relay.test/missing");
  expect(missing.status).toBe(404);
  const noUpgrade = await SELF.fetch("https://relay.test/v1/host");
  expect(noUpgrade.status).toBe(426);
  const waiting = await SELF.fetch(upgrade("/v1/host"));
  open(waiting);
  const unknown = await SELF.fetch(upgrade("/v1/client/999"));
  await open(unknown).closed;

  for (const response of [head, missing, noUpgrade, waiting, unknown]) {
    expect(Math.abs(Date.now() - Date.parse(response.headers.get("Date") ?? ""))).toBeLessThan(10_000);
  }
});
