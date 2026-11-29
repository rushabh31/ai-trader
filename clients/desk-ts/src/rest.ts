import type {
  AccountView, Decision, KillSwitchBody, Me, MemoryBody, Mode, Order, Overlay, RunAdmission,
  RunRequest, SharedAnalysis,
} from "./types.js";
import { ApiError } from "./types.js";

export interface DeskClientOptions {
  baseUrl: string;                       // e.g. https://desk.example/api  (the /v1 prefix is added here)
  token: () => string | Promise<string>; // bearer token supplier; the client never stores it
  fetch?: typeof fetch;
}

/** Commands take an idempotency key so a retried click or a lost response never acts twice. */
export const newIdempotencyKey = (prefix = "ui"): string =>
  `${prefix}-${globalThis.crypto?.randomUUID?.() ?? Math.random().toString(36).slice(2)}`;

export class DeskClient {
  private readonly f: typeof fetch;
  constructor(private readonly opts: DeskClientOptions) {
    this.f = opts.fetch ?? globalThis.fetch.bind(globalThis);
  }

  private async req<T>(method: string, path: string, body?: unknown, key?: string): Promise<T> {
    const headers: Record<string, string> = { Authorization: `Bearer ${await this.opts.token()}` };
    if (body !== undefined) headers["Content-Type"] = "application/json";
    if (key) headers["Idempotency-Key"] = key;
    const r = await this.f(`${this.opts.baseUrl.replace(/\/$/, "")}/v1${path}`, {
      method, headers, body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await r.text();
    const data = text ? JSON.parse(text) : null;
    if (!r.ok) {
      const ra = r.headers.get("Retry-After");
      throw new ApiError(r.status, data, ra ? Number(ra) : undefined);
    }
    return data as T;
  }

  private acct(a: string, m: Mode) { return `/accounts/${encodeURIComponent(a)}/${m}`; }

  // identity and accounts
  me() { return this.req<Me>("GET", "/me"); }
  accounts() { return this.req<AccountView[]>("GET", "/accounts"); }
  account(a: string, m: Mode) { return this.req<AccountView>("GET", this.acct(a, m)); }
  arm(a: string, m: Mode, key = newIdempotencyKey("arm")) {
    return this.req<Record<string, unknown>>("POST", `${this.acct(a, m)}/arm`, {}, key);
  }

  // research runs
  startRun(a: string, m: Mode, body: RunRequest, key: string) {
    return this.req<RunAdmission>("POST", `${this.acct(a, m)}/runs`, body, key);
  }
  runs(a: string, m: Mode) { return this.req<Record<string, unknown>[]>("GET", `${this.acct(a, m)}/runs`); }
  run(a: string, m: Mode, id: string) { return this.req<Record<string, unknown>>("GET", `${this.acct(a, m)}/runs/${id}`); }
  cancelRun(a: string, m: Mode, id: string, key = newIdempotencyKey("cancel")) {
    return this.req<Record<string, unknown>>("POST", `${this.acct(a, m)}/runs/${id}/cancel`, {}, key);
  }
  candidates(a: string, m: Mode, runId?: string) {
    return this.req<Record<string, unknown>[]>("GET", `${this.acct(a, m)}/candidates${runId ? `?run_id=${runId}` : ""}`);
  }
  candidate(a: string, m: Mode, id: string) {
    return this.req<Record<string, unknown>>("GET", `${this.acct(a, m)}/candidates/${id}`);
  }

  // intents and orders (operator commands)
  intents(a: string, m: Mode) { return this.req<Record<string, unknown>[]>("GET", `${this.acct(a, m)}/intents`); }
  approve(a: string, m: Mode, intentId: string, key: string) {
    return this.req<Decision>("POST", `${this.acct(a, m)}/intents/${intentId}/approve`, {}, key);
  }
  hold(a: string, m: Mode, intentId: string, reason: string, key: string) {
    return this.req<Record<string, unknown>>("POST", `${this.acct(a, m)}/intents/${intentId}/hold`, { reason }, key);
  }
  cancelIntent(a: string, m: Mode, intentId: string, reason: string, key: string) {
    return this.req<Record<string, unknown>>("POST", `${this.acct(a, m)}/intents/${intentId}/cancel`, { reason }, key);
  }
  orders(a: string, m: Mode, openOnly = false) {
    return this.req<Order[]>("GET", `${this.acct(a, m)}/orders${openOnly ? "?open_only=true" : ""}`);
  }
  order(a: string, m: Mode, id: string) { return this.req<Order>("GET", `${this.acct(a, m)}/orders/${id}`); }
  positions(a: string, m: Mode) { return this.req<Record<string, unknown>>("GET", `${this.acct(a, m)}/positions`); }

  // controls
  alerts() { return this.req<Record<string, unknown>[]>("GET", "/alerts"); }
  killSwitches() { return this.req<Record<string, unknown>[]>("GET", "/kill-switches"); }
  setKillSwitch(body: KillSwitchBody, key: string) { return this.req<Record<string, unknown>>("POST", "/kill-switches", body, key); }

  // memory the user controls
  memories() { return this.req<Record<string, unknown>[]>("GET", "/me/memories"); }
  remember(body: MemoryBody, key: string) { return this.req<Record<string, unknown>>("POST", "/me/memories", body, key); }
  confirmMemory(id: string, proposal_rev: number, if_match: number) {
    return this.req<Record<string, unknown>>("POST", `/me/memories/${id}/confirm`, { proposal_rev, if_match });
  }
  correctMemory(id: string, value: unknown, if_match: number) {
    return this.req<Record<string, unknown>>("PATCH", `/me/memories/${id}`, { value, if_match });
  }
  forgetMemory(id: string) { return this.req<Record<string, unknown>>("DELETE", `/me/memories/${id}`); }

  // events and charts (REST fallback for the stream)
  events(after?: string, stream?: string) {
    const q = new URLSearchParams();
    if (after) q.set("after", after);
    if (stream) q.set("stream", stream);
    return this.req<{ events: (Record<string, unknown> & { seq: number; event_id: string })[]; cursor: string }>("GET", `/events?${q}`);
  }
  chart(instrumentId: string, snapshotId?: string, strategyVersion?: string) {
    const q = new URLSearchParams();
    if (snapshotId) q.set("snapshot_id", snapshotId);
    if (strategyVersion) q.set("strategy_version", strategyVersion);
    return this.req<SharedAnalysis>("GET", `/charts/${encodeURIComponent(instrumentId)}?${q}`);
  }
  overlays(a: string, m: Mode) {
    return this.req<{ account: string; overlays: Overlay[]; projection: { offset: number; head: number; lag_events: number } }>(
      "GET", `${this.acct(a, m)}/overlays`);
  }
}
