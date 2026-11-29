import type { Cursor, StreamMessage } from "./types.js";

export interface StreamOptions {
  url: string;                                   // wss://host/v1/stream
  token: () => string | Promise<string>;
  /** Called for every server message. Private topics arrive in order; quotes may be conflated. */
  onMessage: (m: StreamMessage) => void;
  onState?: (s: "connecting" | "open" | "closed", detail?: string) => void;
  WebSocketImpl?: typeof WebSocket;
  maxBackoffMs?: number;
}

interface Sub { topic: string; extra: Record<string, unknown> }

/**
 * One socket per browser tab. Browsers cannot set headers on a WebSocket, so the token goes in a
 * first {"op":"auth"} message. After any drop the client reconnects with jittered backoff (so a
 * market-open storm spreads out) and re-subscribes; account topics resume from the last cursor it
 * saw, so the gateway replays exactly what was missed or sends a fresh snapshot.
 */
export class DeskStream {
  private ws?: WebSocket;
  private subs = new Map<string, Sub>();
  private cursors = new Map<string, Cursor>();
  private attempt = 0;
  private stopped = false;

  constructor(private readonly o: StreamOptions) {}

  start(): void { this.stopped = false; void this.open(); }

  stop(): void { this.stopped = true; this.ws?.close(1000, "client stop"); }

  subscribeChart(instrumentId: string, snapshotId: string, strategyVersion = "trend@1"): void {
    this.sub(`chart:${instrumentId}`, { snapshot_id: snapshotId, strategy_version: strategyVersion });
  }

  subscribeAccount(accountId: string, mode: "paper" | "live", cursor?: Cursor): void {
    const topic = `account:${accountId}:${mode}`;
    if (cursor) this.cursors.set(topic, cursor);
    this.sub(topic, {});
  }

  unsubscribe(topic: string): void {
    this.subs.delete(topic);
    this.cursors.delete(topic);
    this.send({ op: "unsub", topic });
  }

  private sub(topic: string, extra: Record<string, unknown>): void {
    this.subs.set(topic, { topic, extra });
    this.sendSub(topic);
  }

  private sendSub(topic: string): void {
    const s = this.subs.get(topic);
    if (!s) return;
    const cursor = this.cursors.get(topic);
    this.send({ op: "sub", topic, ...s.extra, ...(cursor ? { cursor } : {}) });
  }

  private send(m: unknown): void {
    if (this.ws?.readyState === 1) this.ws.send(JSON.stringify(m));
  }

  private async open(): Promise<void> {
    const WS = this.o.WebSocketImpl ?? WebSocket;
    this.o.onState?.("connecting");
    const ws = new WS(this.o.url);
    this.ws = ws;
    ws.onopen = async () => {
      ws.send(JSON.stringify({ op: "auth", token: await this.o.token() }));
    };
    ws.onmessage = (ev) => {
      const m = JSON.parse(String(ev.data)) as StreamMessage;
      if (m.type === "hello") {
        this.attempt = 0;
        this.o.onState?.("open");
        for (const t of this.subs.keys()) this.sendSub(t);
      } else if (m.type === "event" || m.type === "account_snapshot") {
        this.cursors.set(m.topic, m.cursor);
      }
      this.o.onMessage(m);
    };
    ws.onclose = (ev) => {
      this.o.onState?.("closed", `${ev.code} ${ev.reason}`);
      if (this.stopped || ev.code === 4401) return;          // 4401: bad token; the app must sign in again
      const cap = this.o.maxBackoffMs ?? 30_000;
      const base = Math.min(cap, 500 * 2 ** this.attempt++);
      setTimeout(() => void this.open(), base / 2 + Math.random() * base / 2);
    };
  }
}
