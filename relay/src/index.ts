import { AllocatorDO, allocatorFor } from "./allocator";
import { SessionDO, rejectWebSocket } from "./session";

export { AllocatorDO, SessionDO };

export interface Env {
  ALLOCATOR: DurableObjectNamespace<AllocatorDO>;
  SESSIONS: DurableObjectNamespace<SessionDO>;
  REMOTE_ONLY?: string;
}

async function route(request: Request, env: Env): Promise<Response> {
  const url = new URL(request.url);
  if (url.pathname === "/" && request.method === "HEAD") {
    return new Response(null, { status: 204 });
  }

  const opaqueRoute = /^\/v2\/(host|client)\/(r[A-Za-z0-9_-]{24})$/.exec(url.pathname);
  if (env.REMOTE_ONLY === "true" && !opaqueRoute) return new Response(null, { status: 404 });
  const isHost = url.pathname === "/v1/host" || opaqueRoute?.[1] === "host";
  const nameplate = /^\/v1\/client\/([^/]+)$/.exec(url.pathname)?.[1];
  if (!isHost && !nameplate && !opaqueRoute) return new Response(null, { status: 404 });
  if (request.method !== "GET") {
    return new Response(null, { status: 405, headers: { Allow: "GET" } });
  }

  if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
    return new Response(null, { status: 426, headers: { Upgrade: "websocket" } });
  }

  const allocator = allocatorFor(env);
  const ip = request.headers.get("CF-Connecting-IP") ?? "local";
  const allowed = isHost ? await allocator.allowHost(ip) : await allocator.allowClient(ip);
  if (!allowed) return new Response(null, { status: 429 });

  if (opaqueRoute) {
    const locator = opaqueRoute[2];
    const session = env.SESSIONS.get(env.SESSIONS.idFromName(`opaque:${locator}`));
    url.pathname = isHost ? "/v2/host" : "/v2/client";
    url.search = isHost ? new URLSearchParams({ nameplate: locator }).toString() : "";
    return session.fetch(new Request(url, request));
  }

  if (isHost) {
    const lease = await allocator.allocate();
    url.search = new URLSearchParams({ nameplate: lease.nameplate, sessionId: lease.sessionId }).toString();
    const session = env.SESSIONS.get(env.SESSIONS.idFromName(lease.sessionId));
    try {
      const response = await session.fetch(new Request(url, request));
      if (response.status !== 101) await allocator.release(lease.nameplate, lease.sessionId);
      return response;
    } catch (error) {
      await allocator.release(lease.nameplate, lease.sessionId);
      throw error;
    }
  }

  const sessionId = nameplate && /^[1-9]\d*$/.test(nameplate) ? await allocator.resolve(nameplate) : null;
  if (!sessionId) return rejectWebSocket("expired");
  return env.SESSIONS.get(env.SESSIONS.idFromName(sessionId)).fetch(request);
}

export default {
  async fetch(request: Request, env: Env) {
    let response: Response;
    try {
      response = await route(request, env);
    } catch (error) {
      console.error("Relay request failed", error);
      response = new Response(null, { status: 500 });
    }

    const headers = new Headers(response.headers);
    headers.set("Date", new Date().toUTCString());
    return new Response(response.body, {
      status: response.status,
      statusText: response.statusText,
      headers,
      webSocket: response.webSocket,
    });
  },
} satisfies ExportedHandler<Env>;
