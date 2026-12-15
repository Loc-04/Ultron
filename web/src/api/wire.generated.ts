// Generated from ultron/src/api_contract.rs. Do not edit by hand.
//
// Regenerate from the repository root:
//     cargo run --no-default-features --example api_contract -- --write
//
// Check for drift:
//     cargo run --no-default-features --example api_contract -- --check

/** `server::SearchRequest` */
export interface SearchRequest {
  query: string;
  offline?: boolean;
  request_id?: string | null;
}

/** `server::RecallRequest` */
export interface RecallRequest {
  query: string;
  limit?: number | null;
}

/** `server::CancelRequest` */
export interface CancelRequest {
  request_id: string;
}

/** `server::SessionRequest` */
export interface SessionRequest {
  token: string;
}

/** `server::HandoffRedeemRequest` */
export interface HandoffRedeemRequest {
  code: string;
}

/** `server::HandoffResponse` */
export interface HandoffResponse {
  code: string;
  expires_in: number;
}

/** `server::DashboardQuery` */
export interface DashboardQuery {
  kind?: string | null;
  source?: string | null;
  query_id?: number | null;
  since?: number | null;
  format?: string | null;
}

/** `server::PipelineRequest` */
export interface PipelineRequest {
  query?: string | null;
}

/** `server::SearchHit` */
export interface SearchHit {
  title: string;
  url: string;
  snippet: string;
  source: string;
  score: number;
}

/** `search::Evidence` */
export interface Evidence {
  id: string;
  url: string;
  title: string;
  source: string;
  excerpt: string;
  start: number;
  end: number;
  score: number;
}

/** `search::EvidenceRelation` */
export type EvidenceRelation =
  | "agree"
  | "numeric_difference"
  | "negation_difference"
  | "time_context_difference"
  | "not_comparable";

/** `search::EvidenceComparison` */
export interface EvidenceComparison {
  left_id: string;
  right_id: string;
  left_url: string;
  right_url: string;
  relation: EvidenceRelation;
  note: string;
  left_value: number | null;
  right_value: number | null;
  unit: string | null;
  time_context: string | null;
}

/** `server::SearchResponse` */
export interface SearchResponse {
  query: string;
  answer: string;
  citations: SearchHit[];
  evidence: Evidence[];
  comparisons: EvidenceComparison[];
  sub_queries: string[];
  elapsed_ms: number;
  engines_used: string[];
  engines_failed: string[];
  stored_units: number;
  offline: boolean;
  request_id: string;
}

/** `server::STAGES` */
export type ProgressStage =
  | "dispatch"
  | "fetch"
  | "evidence"
  | "store";

/** `server::Progress` */
export interface Progress {
  request_id: string;
  stage: ProgressStage;
  query: string;
  detail: string;
}

/** `server::emit_progress` */
export interface ProgressEvent {
  type: "query_progress";
  request_id: string;
  stage: ProgressStage;
  query: string;
  detail: string;
}

/** `server::RecallHit` */
export interface RecallHit {
  id: number;
  title: string;
  snippet: string;
  body: string;
  kind: string;
  source: string;
  url: string;
  created_at: number;
  origin_query: string | null;
  score: number;
}

/** `server::recall` */
export interface RecallResponse {
  query: string;
  hits: RecallHit[];
  count: number;
}

/** `server::cancel` */
export interface CancelResponse {
  request_id: string;
  cancelled: boolean;
}

/** `server::session` */
export interface SessionResponse {
  ok: boolean;
}

/** `server::stop` */
export interface StopResponse {
  stopping: boolean;
  message: string;
}

/** `server::ApiError::into_response` */
export interface ErrorEnvelope {
  code: string;
  message: string;
  request_id: string;
}

/** `server::response_envelope` */
export interface ErrorResponse {
  error: ErrorEnvelope;
}

