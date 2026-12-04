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

/** A normalised answer (`search::Answer`). */
export interface Answer {
  text: string;
  citations: Citation[];
  enginesUsed: string[];
  enginesFailed: string[];
  elapsedMs: number;
  pages: Page[];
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
  /** Number of corpus units known to the server. */
  units: number;
  /** Human-readable state name as reported by the server, if any. */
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

/** A named group of counts (source mix, engine mix, …). */
export interface HeatGroup {
  label: string;
  count: number;
  intensity: number;
}

/** The dashboard payload, normalised. */
export interface Dashboard {
  /** Activity over time. */
  timeline: HeatCell[];
  /** Counts by kind / source. */
  sources: HeatGroup[];
  /** Calendar grid: one row per week, one column per weekday. */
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
