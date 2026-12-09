/**
 * The application store.
 *
 * One object, one subscriber list, no framework. The rules the views rely
 * on:
 *
 * - **A view state survives a refresh.** The active tab and the last query
 *   are mirrored into `sessionStorage` (per tab, cleared when it closes).
 *   The token is *not*, because it belongs in the cookie.
 * - **A pending request is cancellable from anywhere.** The client-side
 *   `request_id` is generated before the request is sent, so the Cancel
 *   button has an id to send even while the request is still in flight.
 * - **Events are append-only and bounded.** The ring holds the last 200
 *   events; an unbounded log in a long-running tab is a memory leak with a
 *   debugger attached.
 */

import type { Dashboard, QueryResult, Status } from './api/types';
import type { SessionState } from './session';

export type Tab = 'search' | 'recall' | 'dashboard' | 'status';

export const TABS: { id: Tab; label: string }[] = [
  { id: 'search', label: 'Search' },
  { id: 'recall', label: 'Recall' },
  { id: 'dashboard', label: 'Dashboard' },
  { id: 'status', label: 'Status' },
];

/** One entry in the event log. */
export interface LoggedEvent {
  /** Monotonic local sequence, used as a React-style key. */
  seq: number;
  /** Seconds since the page loaded, for ordering against console output. */
  at: number;
  type: string;
  detail: string;
}

/** A search that is still running, as far as the UI is concerned. */
export interface PendingQuery {
  requestId: string;
  query: string;
  offline: boolean;
  /** The last stage the server reported, if any. */
  stage: string;
  startedAt: number;
}

export interface AppState {
  session: SessionState;
  tab: Tab;
  /** The text in the query box. */
  query: string;
  /** The result of the last search or recall. */
  result: QueryResult | null;
  /** Which endpoint produced `result`. */
  resultKind: 'search' | 'recall' | null;
  /** The in-flight request, when there is one. */
  pending: PendingQuery | null;
  /** A user-facing message about the last action. */
  notice: { kind: 'info' | 'error'; text: string } | null;
  status: Status | null;
  dashboard: Dashboard | null;
  dashboardError: string | null;
  events: LoggedEvent[];
  /** True while the event socket is connected. */
  connected: boolean;
}

const MAX_EVENTS = 200;
const VIEW_KEY = 'ultron.view';

function readView(): { tab: Tab; query: string } {
  try {
    const raw = sessionStorage.getItem(VIEW_KEY);
    if (!raw) return { tab: 'search', query: '' };
    const parsed = JSON.parse(raw) as { tab?: unknown; query?: unknown };
    const tab = TABS.some((entry) => entry.id === parsed.tab) ? (parsed.tab as Tab) : 'search';
    return { tab, query: typeof parsed.query === 'string' ? parsed.query : '' };
  } catch {
    return { tab: 'search', query: '' };
  }
}

function writeView(state: AppState): void {
  try {
    sessionStorage.setItem(VIEW_KEY, JSON.stringify({ tab: state.tab, query: state.query }));
  } catch {
    // A full or disabled sessionStorage must not break the app.
  }
}

const initial = readView();

export const state: AppState = {
  session: { kind: 'checking' },
  tab: initial.tab,
  query: initial.query,
  result: null,
  resultKind: null,
  pending: null,
  notice: null,
  status: null,
  dashboard: null,
  dashboardError: null,
  events: [],
  connected: false,
};

type Subscriber = (state: AppState) => void;

const subscribers = new Set<Subscriber>();
let eventSeq = 0;
const startedAt = performance.now();

/** Subscribe to state changes; returns an unsubscribe function. */
export function subscribe(fn: Subscriber): () => void {
  subscribers.add(fn);
  return () => subscribers.delete(fn);
}

/** Apply a patch and notify every view once. */
export function update(patch: Partial<AppState>): void {
  Object.assign(state, patch);
  if ('tab' in patch || 'query' in patch) writeView(state);
  for (const fn of subscribers) fn(state);
}

/** Append an event to the bounded log. */
export function logEvent(type: string, detail: unknown): void {
  const text =
    typeof detail === 'string'
      ? detail
      : detail === null || detail === undefined
        ? ''
        : JSON.stringify(detail);
  eventSeq += 1;
  const entry: LoggedEvent = {
    seq: eventSeq,
    at: Math.round(performance.now() - startedAt),
    type,
    detail: text.length > 400 ? `${text.slice(0, 397)}…` : text,
  };
  const events = [...state.events, entry];
  update({ events: events.length > MAX_EVENTS ? events.slice(events.length - MAX_EVENTS) : events });
}

/**
 * Generate a request id.
 *
 * The server validates `[A-Za-z0-9_.-]`, at most 64 characters. Crypto is
 * available on the loopback origin, so the id is random rather than a
 * counter: two tabs must not collide on `cancel`.
 */
export function newRequestId(): string {
  const alphabet = 'abcdefghijklmnopqrstuvwxyz0123456789';
  const bytes = new Uint8Array(20);
  crypto.getRandomValues(bytes);
  let text = 'w-';
  for (const byte of bytes) text += alphabet[byte % alphabet.length];
  return text;
}
