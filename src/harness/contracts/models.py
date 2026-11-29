"""Versioned data contracts (spec sections 9, 21, 24, 25, 27).

All contracts reject unknown fields, unsupported enums, naive timestamps and float money.
JSON Schemas are exported to contracts/ by `harness contracts` for the TypeScript client.
"""
from __future__ import annotations

from datetime import datetime
from decimal import Decimal
from typing import Any, Literal, Optional

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator

from ..common.core import content_hash, require_utc

SCHEMA_VERSION = "1"

Mode = Literal["paper", "live"]
Side = Literal["buy", "sell"]


class Contract(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=False, ser_json_timedelta="iso8601")

    @field_validator("*", mode="after")
    @classmethod
    def _utc(cls, v: Any) -> Any:
        if isinstance(v, datetime):
            return require_utc(v)
        return v

    def digest(self) -> str:
        return content_hash(self.model_dump(mode="json"))


# ------------------------------------------------------------------ run + evidence
class Budget(Contract):
    max_tokens: int = Field(gt=0)
    max_usd: Decimal = Field(ge=0)
    research_workers: int = Field(ge=1, le=16)
    tool_rounds_per_role: int = Field(ge=1, le=16)
    evidence_repairs: int = Field(ge=0, le=3)
    research_deadline_s: int = Field(ge=5, le=3600)


class RunSpec(Contract):
    schema_version: Literal["1"] = SCHEMA_VERSION
    run_id: str
    tenant_id: str
    account_alias: str
    mode: Mode
    strategy_version: str
    as_of: datetime                       # decision clock; nothing observed after it is admissible
    decision_session: str                 # completed session the signal is computed on (YYYY-MM-DD)
    entry_session: str                    # next eligible session
    snapshot_id: str
    universe_ref: str
    objective: Literal["rank_candidates", "single_instrument"] = "rank_candidates"
    instrument_filter: list[str] = Field(default_factory=list)
    horizon_sessions: int = Field(ge=1, le=60)
    role_manifest: dict[str, str]         # role -> prompt bundle digest
    role_manifest_hash: str
    model_routing: dict[str, list[str]]   # role -> ordered qualified routes
    required_artifacts: list[str]
    budget: Budget
    replay: Literal["live", "recorded", "fresh"] = "live"
    trial_id: Optional[str] = None


class EvidenceRef(Contract):
    source_id: str
    passage_id: str
    passage_locator: str
    available_at: datetime
    first_seen_at: datetime
    content_hash: str
    license: str
    publisher: str
    syndication_key: str


# ------------------------------------------------------------------ candidates, forecasts
class ScoreComponents(Contract):
    breakout_atr: Decimal                 # (close - prior 60d high) / ATR
    trend_filter: bool
    liquidity_adv_usd: Decimal
    spread_bps: Decimal
    rank_score_usd: Optional[Decimal] = None


class ReliabilityBin(Contract):
    lo: Decimal
    hi: Decimal
    n: int
    mean_predicted: Decimal
    observed: Decimal


class Forecast(Contract):
    forecast_version: str
    calibration_cohort: str
    sample_size: int
    effective_sample: Decimal
    base_rate: Optional[Decimal]
    probability_net_positive: Optional[Decimal]   # null when cohort is sparse or out of distribution
    probability_suppressed_reason: Optional[str] = None
    brier: Optional[Decimal] = None
    brier_base: Optional[Decimal] = None
    reliability: list[ReliabilityBin] = Field(default_factory=list)
    expected_gross_bps: Decimal
    cost_bps: Decimal
    expected_net_bps: Decimal
    net_bps_lower: Decimal                # predeclared lower confidence bound (date-block bootstrap)
    net_bps_upper: Decimal
    interval_method: str
    p_fill: Decimal
    p_fill_provenance: str
    adverse_move_bps: Decimal             # projected adverse move (cohort 10th percentile)
    expected_net_usd: Optional[Decimal] = None
    rank_score_usd: Optional[Decimal] = None
    feasible_notional: Optional[Decimal] = None
    cost_provenance: str


class Candidate(Contract):
    schema_version: Literal["1"] = SCHEMA_VERSION
    candidate_id: str
    run_id: str
    instrument_id: str
    symbol: str
    signal_id: str
    strategy_version: str
    side: Side = "buy"
    horizon_sessions: int
    score_components: ScoreComponents
    evidence_ids: list[str] = Field(default_factory=list)
    feature_refs: list[str] = Field(default_factory=list)
    forecast: Optional[Forecast] = None
    entry_limit: Decimal
    invalidation_price: Decimal
    expiry: datetime


# ------------------------------------------------------------------ role outputs (executable contracts)
class Objection(Contract):
    objection_id: str
    claim_id: str
    evidence_ids: list[str] = Field(default_factory=list)
    severity: Literal["low", "material", "blocking"]
    reason: Literal["stale_evidence", "leakage", "correlated_indicators", "regime_dependence", "cost_risk",
                    "spread_risk", "missing_evidence", "data_quality", "loss_scenario", "other"]
    note: str = Field(max_length=600)


class SetupAssessment(Contract):
    decision: Literal["supports", "opposes", "abstain"]
    instrument_id: str
    horizon_sessions: int
    feature_refs: list[str]
    evidence_refs: list[str] = Field(default_factory=list)
    entry_condition: str = Field(max_length=400)
    invalidation_rule_ref: Optional[str] = None
    invalidation_price: Optional[Decimal] = None
    objections: list[Objection] = Field(default_factory=list)
    missing: list[str] = Field(default_factory=list)
    as_of: datetime
    expires_at: datetime
    commentary: str = Field(default="", max_length=1200)


class CatalystClaim(Contract):
    claim_id: str
    statement: str = Field(max_length=600)
    passage_ids: list[str]
    published_at: datetime
    stance: Literal["supports", "contradicts", "neutral"]
    expires_at: Optional[datetime] = None


class CatalystReport(Contract):
    decision: Literal["catalyst_found", "no_required_event", "contradictory", "abstain"]
    instrument_id: str
    claims: list[CatalystClaim] = Field(default_factory=list)
    independent_sources: int = 0
    missing: list[str] = Field(default_factory=list)
    as_of: datetime


class QuantReport(Contract):
    decision: Literal["edge_above_hurdle", "edge_below_hurdle", "insufficient_evidence"]
    instrument_id: str
    forecast_ref: str
    cohort_size: int
    expected_net_bps: Decimal
    net_bps_lower: Decimal
    probability_net_positive: Optional[Decimal]
    out_of_sample: bool
    notes: str = Field(default="", max_length=800)


class ReviewResult(Contract):
    decision: Literal["accept", "request_evidence", "block"]
    reason: Literal["no_material_objection", "material_objection", "policy_breach", "evidence_gap",
                    "leakage", "stale_evidence"]
    objections: list[Objection] = Field(default_factory=list)
    evidence_request: Optional[str] = Field(default=None, max_length=300)
    counterhypothesis: str = Field(max_length=800)


class PMDecision(Contract):
    decision: Literal["propose", "watch", "reject", "abstain"]
    rationale: str = Field(max_length=1000)
    max_quantity: Optional[int] = Field(default=None, ge=0)
    exit_policy_id: Optional[str] = None
    contrary_evidence_ref: list[str] = Field(default_factory=list)


class TaskPlan(Contract):
    playbook: str
    roles: list[str]
    required_evidence: list[str]
    deadline_s: int
    stop_condition: str = Field(max_length=300)


class OpsSummary(Contract):
    summary: str = Field(max_length=1500)
    request_reconciliation: bool = False


class PerformanceNote(Contract):
    summary: str = Field(max_length=1500)
    proposed_experiment: Optional[str] = Field(default=None, max_length=600)


# ------------------------------------------------------------------ beliefs (spec 24)
class Hypothesis(Contract):
    id: str
    proposition: str
    supports: list[str] = Field(default_factory=list)
    contradicts: list[str] = Field(default_factory=list)
    horizon_sessions: int
    invalidation_rule_id: Optional[str] = None
    forecast_ref: Optional[str] = None
    status: Literal["open", "supported", "contradicted", "expired", "superseded"] = "open"
    expires_at: datetime
    author_role: str


class DecisionFrame(Contract):
    frame_id: str
    revision: int = 1
    intent: Literal["research", "paper_proposal", "explain"]
    requested_mode: Mode
    entities: list[str]
    unresolved_entities: list[str] = Field(default_factory=list)
    horizon_sessions: int
    as_of: datetime
    mandate_ref: Optional[str]
    observations: list[str] = Field(default_factory=list)
    hypotheses: list[Hypothesis] = Field(default_factory=list)
    objections: list[Objection] = Field(default_factory=list)
    missing_inputs: list[str] = Field(default_factory=list)
    action_eligibility: Literal["research_only", "proposal_within_mandate", "requires_operator"]
    next_information_request: Optional[str] = None


# ------------------------------------------------------------------ intents, risk, orders
class ExitPolicy(Contract):
    exit_policy_id: str
    trailing_atr_mult: Decimal
    max_holding_sessions: int
    invalidation_price: Decimal
    atr: Decimal


class TradeIntent(Contract):
    schema_version: Literal["1"] = SCHEMA_VERSION
    intent_id: str
    candidate_id: Optional[str]
    strategy_version: str
    account_id: str
    mode: Mode
    purpose: Literal["entry", "exit"] = "entry"
    instrument_id: str
    symbol: str
    side: Side
    quantity: Decimal
    order_type: Literal["limit", "market", "stop", "stop_limit"]
    limit_price: Optional[Decimal] = None
    stop_price: Optional[Decimal] = None
    tif: Literal["day", "gtc", "ioc", "opg", "cls"] = "day"
    exit_policy_id: Optional[str] = None
    entry_window_end: Optional[datetime] = None
    expires_at: datetime

    @model_validator(mode="after")
    def _whole_and_priced(self) -> "TradeIntent":
        if self.quantity != self.quantity.to_integral_value() or self.quantity <= 0:
            raise ValueError("quantity must be a positive whole number of shares")
        if self.order_type in ("limit", "stop_limit") and self.limit_price is None:
            raise ValueError("limit orders need limit_price")
        return self

    def economic_terms(self) -> dict:
        """What the intent hash binds: changing any of these needs a new authorization."""
        return {k: getattr(self, k) for k in ("account_id", "mode", "purpose", "instrument_id", "side",
                                               "quantity", "order_type", "limit_price", "stop_price", "tif",
                                               "strategy_version", "exit_policy_id", "expires_at")}

    def intent_hash(self) -> str:
        return content_hash(self.economic_terms())


class RiskCheck(Contract):
    name: str
    passed: bool
    value: Optional[str] = None
    limit: Optional[str] = None
    note: Optional[str] = None


class RiskDecision(Contract):
    decision_id: str
    intent_id: str
    intent_hash: str
    account_version: int
    limits_version: str
    mandate_id: Optional[str]
    decision: Literal["approve", "veto", "hold"]
    reasons: list[str]
    checks: list[RiskCheck]
    reservation_id: Optional[str] = None
    authorized_until: Optional[datetime] = None
    signature: str


class OrderEvent(Contract):
    schema_: Literal["desk.order.event.v1"] = Field(default="desk.order.event.v1", alias="schema")
    event_id: str
    broker: str
    mode: Mode
    account: str
    broker_order_id: Optional[str]
    client_ref: str
    kind: Literal["ack", "partial_fill", "fill", "canceled", "rejected", "expired", "pending_cancel", "replaced",
                  "correct", "bust", "unknown"]
    execution_id: Optional[str] = None
    cumulative_qty: Decimal
    last_fill_qty: Decimal = Decimal("0")
    price: Optional[Decimal] = None
    fees: Decimal = Decimal("0")
    event_time: datetime
    received_at: datetime
    raw_ref: Optional[str] = None
    model_config = ConfigDict(extra="forbid", populate_by_name=True)


# ------------------------------------------------------------------ memory (spec 21)
class MemoryCandidate(Contract):
    source_event_id: str
    kind: Literal["session", "semantic", "episodic", "procedural"]
    key: str = Field(pattern=r"^[a-z][a-z0-9_.:-]{1,80}$")
    value: Any
    scope: Literal["user", "account"] = "user"
    account_id: Optional[str] = None
    mode: Optional[Mode] = None
    expected_revision: Optional[int] = None
    effective_at: Optional[datetime] = None
    matured_at: Optional[datetime] = None
    trust_class: Literal["user_confirmed", "user_asserted", "computed", "model_proposed"] = "user_asserted"


ROLE_SCHEMAS: dict[str, type[Contract]] = {
    "desk_lead": TaskPlan,
    "technical_analyst": SetupAssessment,
    "catalyst_analyst": CatalystReport,
    "quant_researcher": QuantReport,
    "independent_reviewer": ReviewResult,
    "portfolio_manager": PMDecision,
    "operations": OpsSummary,
    "performance_analyst": PerformanceNote,
}

EXPORTED = [RunSpec, EvidenceRef, Candidate, Forecast, TradeIntent, RiskDecision, OrderEvent, DecisionFrame,
            Hypothesis, SetupAssessment, CatalystReport, QuantReport, ReviewResult, PMDecision, TaskPlan,
            MemoryCandidate, ExitPolicy]
