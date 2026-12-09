/**
 * Wire types for the Ultron server API.
 *
 * The backend is being developed in parallel, so every shape here is
 * deliberately *loose*: the strict view of the world lives in
 * `normalize.ts`, which converts whatever the server actually sends into
 * these structures. Nothing in the UI is allowed to assume a field is
 * present.
 */

/** A single citation attached to an answer (a `search::SearchResult`). */
export interface Citation {
  title: string;
  url: string;
  snippet: string;
  source: string;
  score: number;
}

/** A fetched page that also became corpus material (`search::PageContent`). */
export interface Page {
  url: string;
  title: string;
  text: string;
}

/**
 * One attributed sentence behind the answer (`search::Evidence`).
 *
 * `start` and `end` are character offsets into the page text, so the view
 * can show the excerpt in its context rather than as a loose fragment.
 */
export interface Evidence {
  /** The anchor (`e1`, `e2`, …) the answer text refers to. */
  id: string;
  url: string;
  title: string;
  source: string;
  excerpt: string;
  start: number;
  end: number;
  score: number;
}

/**
 * How two evidence items differ (`search::EvidenceRelation`).
 *
 * A relation is an *observation*, not a verdict: Ultron reports that two
 * sources state different numbers, it never decides which one is right.
 */
export type EvidenceRelation =
  | 'agree'
  | 'numeric_difference'
  | 'negation_difference'
  | 'time_context_difference'
  | 'not_comparable'
  | 'unknown';

/** A disagreement between two pieces of evidence (`search::EvidenceComparison`). */
export interface EvidenceComparison {
  leftId: string;
  rightId: string;
  leftUrl: string;
  rightUrl: string;
  relation: EvidenceRelation;
  /** A short, neutral description of the difference. */
  note: string;
  leftValue: number | null;
  rightValue: number | null;
  unit: string | null;
  timeContext: string | null;
}

/** A normalised answer (`search::Answer`). */
export interface Answer {
  text: string;
  citations: Citation[];
  enginesUsed: string[];
  enginesFailed: string[];
  elapsedMs: number;
  pages: Page[];
  evidence: Evidence[];
  comparisons: EvidenceComparison[];
  /** Whether the plan was decided before anything was fetched. */
  subQueries: string[];
  /** Set when the server reported the request as cancelled. */
  cancelled: boolean;
}

/** A corpus hit (`retrieval::Hit`). */
export interface CorpusHit {
  id: number;
  title: string;
  body: string;
  kind: string;
  source: string;
  url: string;
  createdAt: number;
  originQuery: string;
  score: number;
  snippet: string;
}

/** The search / recall result envelope the UI consumes. */
export interface QueryResult {
  answer: Answer | null;
  hits: CorpusHit[];
  /** Present when the request was rejected before it started. */
  error: string | null;
  /** True when the server answered from the local corpus only. */
  offline: boolean;
}

/** Runtime status reported by `GET /api/status`. */
export interface Status {
  /** True when the server believes it has no usable network. */
  offline: boolean;
  /** True while a request is in flight. */
  busy: boolean;
  /** True while the microphone is listening for the wake word. */
  listening: boolean;
  /** True when the wake word was detected recently. */
  awake: boolean;
  /**
   * Number of corpus units, or `null` when the service did not report one.
   *
   * `/api/status` does not count units; the dashboard does. Rendering an
   * absent count as `0` would claim an empty corpus, which is a different
   * fact from "not measured here".
   */
  units: number | null;
  /** The state name as reported by the server, or `''` when it sent none. */
  state: string;
  /** Any other keys the server sent, preserved for the diagnostics panel. */
  extra: Record<string, unknown>;
}

/** One bucket of the activity timeline heat map. */
export interface HeatCell {
  /** Bucket label, e.g. `2026-12-04` or `Mon`. */
  label: string;
  /** Column index for a calendar grid. */
  column: number;
  /** Row index for a calendar grid. */
  row: number;
  /** Intensity value, normalised to 0..1 by the adapter. */
  intensity: number;
  /** Raw count behind the intensity. */
  count: number;
  /** Tooltip text. */
  title: string;
}

/** One cell of the dense hourly × weekday map (`events::HourWeekdayCell`). */
export interface HourWeekdayCell extends HeatCell {
  /** Weekday row, 0 = Monday. */
  row: number;
  /** Hour column, 0..23 UTC. */
  column: number;
}

/** The state of one day in the engine × date map (`events::DayState`). */
export type EngineDateState = 'unknown' | 'zero' | 'counted';

/** One day of the engine × date map. */
export interface EngineDateCell {
  /** Midnight UTC of the day, as a Unix timestamp. */
  day: number;
  /** `YYYY-MM-DD`, or `—` when the timestamp is unusable. */
  label: string;
  /** `unknown` is a missing measurement, never a zero. */
  state: EngineDateState;
  count: number;
  intensity: number;
  title: string;
  column: number;
}

/** A named group of counts (source mix, kind mix, …). */
export interface HeatGroup {
  label: string;
  count: number;
  intensity: number;
}

/** Corpus totals (`dashboard.totals`). */
export interface DashboardTotals {
  units: number;
  queries: number;
  rawCaptures: number;
  evidence: number;
}

/** The measured corpus-quality block (`dashboard.quality`). */
export interface DashboardQuality {
  /** 0..1 overall score. */
  score: number;
  /** 0..1 traced coverage. */
  coverage: number;
  unitsTotal: number;
  unitsTraced: number;
  unitsDated: number;
  unitsUndated: number;
}

/** One row of `dashboard.pipeline.runs`. */
export interface PipelineRun {
  runId: number;
  status: string;
  unitsSeen: number;
  unitsAdded: number;
  rawCaptured: number;
  evidenceCreated: number;
  quality: number;
  error: string;
}

/** The dashboard payload, normalised. */
export interface Dashboard {
  /** When the server generated the read model, as a Unix timestamp. */
  generatedAt: number;
  /** The time zone the heat maps are computed in. */
  timezone: string;
  totals: DashboardTotals;
  quality: DashboardQuality;
  /** The dense 7 × 24 UTC heat map. */
  hourWeekday: HourWeekdayCell[];
  /** The engine × date strip. */
  engineDate: EngineDateCell[];
  /** Units by kind. */
  kinds: HeatGroup[];
  /** Units by source. */
  sources: HeatGroup[];
  /** The recent pipeline runs. */
  runs: PipelineRun[];
  /** Units with no recorded raw capture. */
  untraced: number[];
  /** Pre-P6 activity buckets, kept for a stale bundle. */
  timeline: HeatCell[];
  /** Pre-P6 calendar grid, kept for a stale bundle. */
  calendar: HeatCell[];
  /** Top topics, if the server provides them. */
  topics: string[];
  /** True when the server had nothing to show. */
  empty: boolean;
  /** Raw payload, kept for the diagnostics view. */
  raw: unknown;
}

/** A pipeline run configuration. */
export interface PipelineRunRequest {
  /** Optional explicit query list; the server may use its own seed list. */
  queries?: string[];
  /** Run the ingest stage too. */
  ingest?: boolean;
  /** Pause between queries, in milliseconds. */
  pauseMs?: number;
}

/** The result of a pipeline run. */
export interface PipelineRunResult {
  running: boolean;
  inserted: number;
  duplicates: number;
  queries: number;
  /** Per-query outcome lines. */
  details: string[];
  raw: unknown;
}

/** The server configuration (`GET`/`PUT /api/config`). */
export interface AppConfig {
  values: Record<string, unknown>;
  raw: unknown;
}

/** A typed server event delivered over the `/api/events` WebSocket. */
export type ServerEvent =
  | { type: 'state'; state: string; detail?: string }
  | { type: 'wake'; awake: boolean; detail?: string }
  | { type: 'transcript'; text: string; final: boolean }
  | { type: 'answer'; answer: Answer }
  | { type: 'error'; message: string }
  | { type: 'query_progress'; requestId: string; stage: string; detail?: string; percent?: number }
  | { type: 'stop_playback' }
  | { type: 'unknown'; raw: unknown };
