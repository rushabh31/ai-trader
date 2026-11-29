// Wire types for the desk API (/v1) and the chart stream (/v1/stream).
// Money and quantities are decimal strings on the wire: never parse them into floats for math.

export type Mode = "paper" | "live";
export type Decimal = string;
export type Cursor = `c${number}`;

export interface Me {
  principal_id: string;
  roles: string[];
  accounts: { account_id: string; mode: Mode }[];
}

export interface Position {
  instrument_id: string;
  symbol?: string;
  qty: Decimal;
  avg_cost?: Decimal;
  mark?: Decimal;
  market_value?: Decimal;
  unrealized?: Decimal;
  [k: string]: unknown;
}

export interface AccountView {
  account: string;
  ledger_version: number;
  status: string;
  cash: Decimal;
  reserved: Decimal;
  available_cash: Decimal;
  equity: Decimal;
  gross_exposure: Decimal;
  divergent: boolean;
  positions: Position[];
  armed: boolean;
  venue: string;
  mandate: Record<string, unknown> | null;
}

export type RunStatus = "queued" | "running" | "succeeded" | "failed" | "canceled" | string;

export interface RunAdmission {
  run_id: string;
  status: RunStatus;
  state: string;
  replayed: boolean;
  events_cursor: Cursor;
}

export interface RunRequest {
  strategy_version?: string;
  objective?: "rank_candidates" | "explain";
  instrument_filter?: string[];
  decision_session?: string;       // YYYY-MM-DD
  replay?: "live" | "fresh" | "recorded";
  text?: string;
}

/** Order state as the desk shows it. "unknown" means the venue never confirmed a submission:
 *  reconciliation owns it and the UI must not offer a resubmit. */
export type OrderState =
  | "Authorized" | "Submitted" | "Accepted" | "PartiallyFilled" | "Filled"
  | "CancelPending" | "Canceled" | "Rejected" | "Expired" | "unknown" | string;

export interface Order {
  order_id: string;
  client_order_id: string;
  intent_id?: string;
  state: OrderState;
  reconciliation_ref?: string | null;
  executions?: Record<string, unknown>[];
  [k: string]: unknown;
}

export interface Decision {
  decision: "authorize" | "reject" | "hold" | string;
  reasons: string[];
  decision_id: string;
  authorized_until?: string;
  reservation_id?: string;
  order?: Order | null;
  replayed: boolean;
}

export interface KillSwitchBody {
  scope_kind: "desk" | "account" | "broker" | "strategy" | "model";
  scope_value: string;
  active: boolean;
  reason?: string;
}

export interface MemoryBody {
  key: string;
  value: unknown;
  kind?: "semantic" | "procedural";
  scope?: "user" | "account";
  account_id?: string;
  mode?: Mode;
  effective_at?: string;
  set_directly?: boolean;
  expected_revision?: number;
}

export interface DeskEvent {
  type: "event";
  topic: string;
  cursor: Cursor;
  event_id: string;
  schema: string;
  stream: string;
  aggregate_id: string;
  aggregate_seq: number;
  correlation_id: string | null;
  payload: Record<string, unknown>;
  occurred_at: string;
  received_at: string;
}

export interface Bar { t: string; o: Decimal; h: Decimal; l: Decimal; c: Decimal; v: Decimal; bar_id: string; complete: boolean }

/** Shared analysis: identical for every viewer of the same instrument, snapshot and strategy. */
export interface SharedAnalysis {
  schema: "desk.chart.shared.v1";
  analysis_key: string;
  instrument_id: string;
  snapshot_id: string;
  strategy_version: string;
  bars: Bar[];
  indicators: Record<string, (Decimal | null)[]>;
  levels: { prior_high: Decimal | null; atr: Decimal | null; close: Decimal | null };
  signal: Record<string, unknown> | null;
  legend: Record<string, string>;
  [k: string]: unknown;
}

/** Private overlay: planned levels (dashed), fills (solid), PM objections, risk and exit plan. */
export interface Overlay {
  schema: "desk.chart.overlay.v1";
  account: string;
  candidate_id: string;
  instrument_id: string;
  planned?: Record<string, unknown>;
  fills?: Record<string, unknown>[];
  orders?: Record<string, unknown>[];
  exit?: Record<string, unknown> | null;
  [k: string]: unknown;
}

// ---- stream messages (server -> client)
export type StreamMessage =
  | { type: "hello"; principal: string; accounts: string[] }
  | { type: "chart_snapshot"; topic: string; analysis: SharedAnalysis }
  | { type: "quote"; topic: string; symbol: string; bid: Decimal; ask: Decimal; last: Decimal; vendor_ts: number;
      seq: number; source: string; gw_ts: number; throttled: boolean }
  | { type: "account_snapshot"; topic: string; cursor: Cursor; overlays: Overlay[] }
  | DeskEvent
  | { type: "overlay"; topic: string; overlay: Overlay; updated_at: string; gw_ts: number }
  | { type: "pong"; t?: unknown; gw_ts: number }
  | { type: "unsubscribed"; topic: string }
  | { type: "error"; topic?: string; error: string };

export class ApiError extends Error {
  constructor(readonly status: number, readonly body: unknown, readonly retryAfterS?: number) {
    super(`desk api ${status}: ${typeof body === "string" ? body : JSON.stringify(body)}`);
  }
}
