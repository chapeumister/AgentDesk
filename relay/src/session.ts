import { DurableObject } from "cloudflare:workers";
import { allocatorFor, NAMEPLATE_TTL } from "./allocator";
import type { Env } from "./index";

const SESSION_TTL = 30 * 60 * 1000;
const MAX_FRAME_BYTES = 16 * 1024;

interface SocketState {
  handled?: true;
}

interface HostState extends SocketState {
  nameplate: string;
  sessionId?: string;
  paired?: true;
}

export function rejectWebSocket(type: "busy" | "expired"): Response {
  const { 0: client, 1: server } = new WebSocketPair();
  server.accept();
  server.send(JSON.stringify({ type }));
  server.close(1000);
  return new Response(null, { status: 101, webSocket: client });
}

export class SessionDO extends DurableObject<Env> {
  private pairing = false;
  private registering = false;

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/v1/host" || url.pathname === "/v2/host") {
      const nameplate = url.searchParams.get("nameplate");
      const sessionId = url.searchParams.get("sessionId") ?? undefined;
      const valid = url.pathname === "/v1/host"
        ? !!nameplate && !!sessionId
        : !!nameplate && /^r[A-Za-z0-9_-]{24}$/.test(nameplate) && sessionId === undefined;
      if (!nameplate || !valid) return new Response(null, { status: 400 });
      if (this.registering || this.openSocket("host")) return rejectWebSocket("busy");

      this.registering = true;
      try {
        await this.ctx.storage.setAlarm(Date.now() + NAMEPLATE_TTL);
        const { 0: client, 1: server } = new WebSocketPair();
        this.ctx.acceptWebSocket(server, ["host"]);
        server.serializeAttachment({ nameplate, sessionId } satisfies HostState);
        server.send(JSON.stringify({ type: "nameplate", value: nameplate }));
        return new Response(null, { status: 101, webSocket: client });
      } finally {
        this.registering = false;
      }
    }

    const host = this.openSocket("host");
    if (!host) return rejectWebSocket("expired");
    const lease = this.socketState(host);
    if (!("nameplate" in lease)) return rejectWebSocket("expired");
    if (this.pairing || lease.paired) return rejectWebSocket("busy");

    this.pairing = true;
    try {
      // Only the session that still owns the nameplate may finish pairing.
      if (lease.sessionId && !await allocatorFor(this.env).consume(lease.nameplate, lease.sessionId)) {
        return rejectWebSocket("expired");
      }
      await this.ctx.storage.setAlarm(Date.now() + SESSION_TTL);
      if (host.readyState !== WebSocket.OPEN || this.socketState(host).handled) {
        return rejectWebSocket("expired");
      }

      const { 0: client, 1: server } = new WebSocketPair();
      this.ctx.acceptWebSocket(server, ["client"]);
      host.serializeAttachment({ ...lease, paired: true } satisfies HostState);
      const paired = JSON.stringify({ type: "paired" });
      host.send(paired);
      server.send(paired);
      return new Response(null, { status: 101, webSocket: client });
    } finally {
      this.pairing = false;
    }
  }

  async webSocketMessage(socket: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (this.socketState(socket).handled) return;
    const peer = this.peerFor(socket);
    if (!peer) return;
    const oversized = typeof message === "string"
      ? message.length > MAX_FRAME_BYTES || new TextEncoder().encode(message).byteLength > MAX_FRAME_BYTES
      : message.byteLength > MAX_FRAME_BYTES;
    if (oversized) {
      await this.disconnect(socket);
      return;
    }
    try {
      peer.send(message);
    } catch {
      await this.disconnect(peer);
    }
  }

  webSocketClose(socket: WebSocket): Promise<void> {
    return this.disconnect(socket);
  }

  webSocketError(socket: WebSocket): Promise<void> {
    return this.disconnect(socket);
  }

  async alarm(): Promise<void> {
    const host = this.openSocket("host");
    if (!host) return;
    await this.disconnect(host, "expired");
  }

  private async disconnect(socket: WebSocket, notice?: "expired"): Promise<void> {
    const state = this.socketState(socket);
    if (state.handled) return;
    socket.serializeAttachment({ ...state, handled: true });

    const peer = this.peerFor(socket);
    try {
      if (peer) {
        peer.serializeAttachment({ ...this.socketState(peer), handled: true });
        this.finishSocket(peer, "peer_gone");
      }
      if ("nameplate" in state && !state.paired && state.sessionId) {
        await allocatorFor(this.env).release(state.nameplate, state.sessionId);
      }
      await this.ctx.storage.deleteAlarm();
    } finally {
      this.finishSocket(socket, notice);
    }
  }

  private finishSocket(socket: WebSocket, notice?: "peer_gone" | "expired"): void {
    if (notice && socket.readyState === WebSocket.OPEN) {
      try {
        socket.send(JSON.stringify({ type: notice }));
      } catch {
        // A transport error can prevent delivery of the final frame.
      }
    }
    socket.close(1000);
  }

  private socketState(socket: WebSocket): SocketState | HostState {
    return (socket.deserializeAttachment() as SocketState | HostState | null) ?? {};
  }

  private peerFor(socket: WebSocket): WebSocket | undefined {
    return this.openSocket(this.ctx.getTags(socket).includes("host") ? "client" : "host");
  }

  private openSocket(role: "host" | "client"): WebSocket | undefined {
    return this.ctx.getWebSockets(role).find(
      (socket) => socket.readyState === WebSocket.OPEN && !this.socketState(socket).handled,
    );
  }
}
