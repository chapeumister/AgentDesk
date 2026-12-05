import { DurableObject } from "cloudflare:workers";
import type { Env } from "./index";

export const NAMEPLATE_TTL = 10 * 60_000;
const RATE_WINDOW = 60_000;
const REQUEST_LIMIT = 20;

export function allocatorFor(env: Env) {
  return env.ALLOCATOR.get(env.ALLOCATOR.idFromName("allocator"));
}

export class AllocatorDO extends DurableObject<Env> {
  private readonly sql = this.ctx.storage.sql;

  constructor(state: DurableObjectState, env: Env) {
    super(state, env);
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS nameplates (
        nameplate INTEGER PRIMARY KEY,
        session_id TEXT NOT NULL,
        expires_at INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS host_requests (
        ip TEXT NOT NULL,
        expires_at INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS host_requests_by_ip ON host_requests (ip, expires_at);
      CREATE TABLE IF NOT EXISTS client_requests (
        ip TEXT NOT NULL,
        expires_at INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS client_requests_by_ip ON client_requests (ip, expires_at);
    `);
  }

  allowHost(ip: string): Promise<boolean> {
    return this.allowRequest("host_requests", ip);
  }

  allowClient(ip: string): Promise<boolean> {
    return this.allowRequest("client_requests", ip);
  }

  private async allowRequest(table: "host_requests" | "client_requests", ip: string): Promise<boolean> {
    const now = Date.now();
    const { count } = this.sql.exec<{ count: number }>(
      `SELECT COUNT(*) AS count FROM ${table} WHERE ip = ? AND expires_at > ?`, ip, now,
    ).one();
    if (count >= REQUEST_LIMIT) return false;
    this.pruneExpired(now);
    this.sql.exec(`INSERT INTO ${table} VALUES (?, ?)`, ip, now + RATE_WINDOW);
    await this.scheduleAlarm();
    return true;
  }

  async allocate(): Promise<{ nameplate: string; sessionId: string }> {
    const now = Date.now();
    this.pruneExpired(now);
    let nameplate = 1;
    for (const row of this.sql.exec<{ nameplate: number }>("SELECT nameplate FROM nameplates ORDER BY nameplate")) {
      if (row.nameplate !== nameplate) break;
      nameplate++;
    }

    const sessionId = crypto.randomUUID();
    this.sql.exec("INSERT INTO nameplates VALUES (?, ?, ?)", nameplate, sessionId, now + NAMEPLATE_TTL);
    await this.scheduleAlarm();
    return { nameplate: String(nameplate), sessionId };
  }

  resolve(nameplate: string): string | null {
    const [row] = this.sql.exec<{ session_id: string }>(
      "SELECT session_id FROM nameplates WHERE nameplate = ? AND expires_at > ?", nameplate, Date.now(),
    ).toArray();
    return row?.session_id ?? null;
  }

  consume(nameplate: string, sessionId: string): boolean {
    const consumed = this.sql.exec(
      "DELETE FROM nameplates WHERE nameplate = ? AND session_id = ? AND expires_at > ? RETURNING nameplate",
      nameplate, sessionId, Date.now(),
    ).toArray();
    return consumed.length > 0;
  }

  release(nameplate: string, sessionId: string): void {
    this.sql.exec("DELETE FROM nameplates WHERE nameplate = ? AND session_id = ?", nameplate, sessionId);
  }

  async alarm(): Promise<void> {
    this.pruneExpired(Date.now());
    await this.scheduleAlarm();
  }

  private pruneExpired(now: number): void {
    this.sql.exec("DELETE FROM nameplates WHERE expires_at <= ?", now);
    this.sql.exec("DELETE FROM host_requests WHERE expires_at <= ?", now);
    this.sql.exec("DELETE FROM client_requests WHERE expires_at <= ?", now);
  }

  private async scheduleAlarm(): Promise<void> {
    const { next } = this.sql.exec<{ next: number | null }>(`
      SELECT MIN(expires_at) AS next FROM (
        SELECT MIN(expires_at) AS expires_at FROM nameplates
        UNION ALL
        SELECT MIN(expires_at) AS expires_at FROM host_requests
        UNION ALL
        SELECT MIN(expires_at) AS expires_at FROM client_requests
      )
    `).one();
    if (next !== null) await this.ctx.storage.setAlarm(next);
  }
}
