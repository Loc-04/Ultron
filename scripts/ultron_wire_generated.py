"""Generated from ultron/src/api_contract.rs. Do not edit by hand.

Regenerate from the repository root:
    cargo run --no-default-features --example api_contract -- --write

Check for drift:
    cargo run --no-default-features --example api_contract -- --check"""

from __future__ import annotations

from typing import Any, Literal, NotRequired, TypedDict

class SearchRequest(TypedDict):
    """`server::SearchRequest`"""

    query: str
    offline: NotRequired[bool]
    request_id: NotRequired[str | None]

class RecallRequest(TypedDict):
    """`server::RecallRequest`"""

    query: str
    limit: NotRequired[int | None]

class CancelRequest(TypedDict):
    """`server::CancelRequest`"""

    request_id: str

class SessionRequest(TypedDict):
    """`server::SessionRequest`"""

    token: str

class HandoffRedeemRequest(TypedDict):
    """`server::HandoffRedeemRequest`"""

    code: str

class HandoffResponse(TypedDict):
    """`server::HandoffResponse`"""

    code: str
    expires_in: int

class DashboardQuery(TypedDict):
    """`server::DashboardQuery`"""

    kind: NotRequired[str | None]
    source: NotRequired[str | None]
    query_id: NotRequired[int | None]
    since: NotRequired[int | None]
    format: NotRequired[str | None]

class PipelineRequest(TypedDict):
    """`server::PipelineRequest`"""

    query: NotRequired[str | None]

class SearchHit(TypedDict):
    """`server::SearchHit`"""

    title: str
    url: str
    snippet: str
    source: str
    score: float

class Evidence(TypedDict):
    """`search::Evidence`"""

    id: str
    url: str
    title: str
    source: str
    excerpt: str
    start: int
    end: int
    score: float

# `search::EvidenceRelation`
EvidenceRelation = Literal["agree", "numeric_difference", "negation_difference", "time_context_difference", "not_comparable"]

class EvidenceComparison(TypedDict):
    """`search::EvidenceComparison`"""

    left_id: str
    right_id: str
    left_url: str
    right_url: str
    relation: EvidenceRelation
    note: str
    left_value: float | None
    right_value: float | None
    unit: str | None
    time_context: str | None

class SearchResponse(TypedDict):
    """`server::SearchResponse`"""

    query: str
    answer: str
    citations: list[SearchHit]
    evidence: list[Evidence]
    comparisons: list[EvidenceComparison]
    sub_queries: list[str]
    elapsed_ms: int
    engines_used: list[str]
    engines_failed: list[str]
    stored_units: int
    offline: bool
    request_id: str

# `server::STAGES`
ProgressStage = Literal["dispatch", "fetch", "evidence", "store"]

class Progress(TypedDict):
    """`server::Progress`"""

    request_id: str
    stage: ProgressStage
    query: str
    detail: str

class ProgressEvent(TypedDict):
    """`server::emit_progress`"""

    type: Literal["query_progress"]
    request_id: str
    stage: ProgressStage
    query: str
    detail: str

class RecallHit(TypedDict):
    """`server::RecallHit`"""

    id: int
    title: str
    snippet: str
    body: str
    kind: str
    source: str
    url: str
    created_at: int
    origin_query: str | None
    score: float

class RecallResponse(TypedDict):
    """`server::recall`"""

    query: str
    hits: list[RecallHit]
    count: int

class CancelResponse(TypedDict):
    """`server::cancel`"""

    request_id: str
    cancelled: bool

class SessionResponse(TypedDict):
    """`server::session`"""

    ok: bool

class StopResponse(TypedDict):
    """`server::stop`"""

    stopping: bool
    message: str

class ErrorEnvelope(TypedDict):
    """`server::ApiError::into_response`"""

    code: str
    message: str
    request_id: str

class ErrorResponse(TypedDict):
    """`server::response_envelope`"""

    error: ErrorEnvelope

