/**
 * The HTTP surface of the Ultron service, as the client uses it.
 *
 * Two rules keep this honest:
 *
 * 1. the browser never sends an `Authorization` header. The token is
 *    exchanged once at `/api/session` for an `HttpOnly` cookie, so a
 *    cross-site script cannot read it;
 * 2. every failure is a `ApiError` with the status and the stable error code,
 *    so a view can render "unauthorised" differently from "the service is
 *    down".
 */

import type { Dashboard, QueryResult, Status } from './types';
import type { SearchRequest, RecallRequest, ErrorEnvelope } from './wire.generated';
import { normalizeConfig, normalizeDashboard, normalizeQueryResult, normalizeStatus } from './normalize';

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly code: string,
    readonly requestId: string | null,
  ) {
    super(message);
    this.name = 'ApiError';
  }
}

/** The service answered with the shared error envelope. */
function readError(status: number, body: unknown, requestId: string | null): ApiError {
  const envelope = (body as { error?: Partial<ErrorEnvelope> } | null)?.error;
  const message = typeof envelope?.message === 'string' ? envelope.message : `HTTP ${status}`;
  const code = typeof envelope?.code === 'string' ? envelope.code : 'request_failed';
  const id = typeof envelope?.request_id === 'string' ? envelope.request_id : requestId;
  return new ApiError(message, status, code, id);
}

async function request(path: string, init: RequestInit = {}): Promise<unknown> {
  const response = await fetch(path, {
    ...init,
    // The service speaks plain HTTP on the loopback, so no credentials helper
    // is needed; `same-origin` is exactly right.
    credentials: 'same-origin',
    headers: {
      Accept: 'application/json',
      ...(init.body ? { 'Content-Type': 'application/json' } : {}),
      ...init.headers,
    },
  });

  const requestId = response.headers.get('x-request-id');
  const text = await response.text();
  let body: unknown = null;
  if (text) {
    try {
      body = JSON.parse(text);
    } catch {
      body = text;
    }
  }

  if (!response.ok) throw readError(response.status, body, requestId);
  return body;
}

/** Exchange the token for a session cookie. */
export async function createSession(token: string): Promise<void> {
  await request('/api/session', {
    method: 'POST',
    body: JSON.stringify({ token }),
  });
}

/** Redeem the launcher's short-lived, single-use browser code. */
export async function redeemHandoff(code: string): Promise<void> {
  await request('/api/session/redeem', {
    method: 'POST',
    body: JSON.stringify({ code }),
  });
}

export async function health(): Promise<{ status: string; version?: string }> {
  return (await request('/api/health')) as { status: string; version?: string };
}

export async function readiness(): Promise<{
  status: string;
  voice: { ready: boolean; asr_ready: boolean; tts_ready: boolean; asr_error?: string | null; tts_error?: string | null };
}> {
  return (await request('/api/ready')) as never;
}

export async function status(): Promise<Status> {
  return normalizeStatus(await request('/api/status'));
}

export async function search(query: string, offline = false, requestId?: string): Promise<QueryResult> {
  const payload: SearchRequest = { query, offline, ...(requestId ? { request_id: requestId } : {}) };
  const body = await request('/api/search', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
  return normalizeQueryResult(body, offline);
}

export async function recall(query: string, limit = 20): Promise<QueryResult> {
  const payload: RecallRequest = { query, limit };
  const body = await request('/api/recall', {
    method: 'POST',
    body: JSON.stringify(payload),
  });
  return normalizeQueryResult(body, true);
}

/**
 * `POST /api/stop` — stop accepting work.
 *
 * This is the "stop playback" action: the service cancels active jobs and
 * tells the audio bridge to stop speaking. It is *not* a process kill; the
 * container's lifecycle belongs to the launcher.
 */
export async function stopService(): Promise<{ stopping: boolean; message: string }> {
  return (await request('/api/stop', { method: 'POST', body: JSON.stringify({}) })) as {
    stopping: boolean;
    message: string;
  };
}

export async function cancel(requestId: string): Promise<{ cancelled: boolean }> {
  return (await request('/api/cancel', {
    method: 'POST',
    body: JSON.stringify({ request_id: requestId }),
  })) as { cancelled: boolean };
}

export async function dashboard(): Promise<Dashboard> {
  return normalizeDashboard(await request('/api/dashboard'));
}

export async function config(): Promise<ReturnType<typeof normalizeConfig>> {
  return normalizeConfig(await request('/api/config'));
}

export async function openEvents(onEvent: (event: unknown) => void): Promise<WebSocket> {
  // Same origin, so the session cookie travels with the upgrade. No token in
  // the URL: a query string would end up in a proxy log.
  const scheme = location.protocol === 'https:' ? 'wss' : 'ws';
  const socket = new WebSocket(`${scheme}://${location.host}/api/events`);
  socket.addEventListener('message', (message) => {
    try {
      onEvent(JSON.parse(String(message.data)));
    } catch {
      onEvent({ type: 'unknown', raw: message.data });
    }
  });
  return socket;
}
