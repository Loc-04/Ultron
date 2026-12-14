/**
 * The browser bootstrap.
 *
 * Two things have to happen before a single API call can succeed:
 *
 * 1. **The session.** The service accepts a bearer token everywhere, but the
 *    browser never holds one. The token is pasted once, exchanged at
 *    `/api/session` for an `HttpOnly` cookie, and then forgotten — it never
 *    reaches `localStorage`, `sessionStorage` or a URL.
 * 2. **The status.** A cookie can expire (24 h), can be cleared, or the
 *    service can have been rebuilt with a new token. Rather than guessing,
 *    the client probes `/api/status` once: a 401 means "ask for the token
 *    again", anything else means "carry on".
 *
 * Normal launches redeem a short-lived, single-use code from the URL fragment.
 * The fragment is removed before redemption; only the HttpOnly cookie survives
 * a refresh. Manual local-token exchange remains a fallback.
 */

import { ApiError, createSession, redeemHandoff, status } from './api/client';
import type { Status } from './api/types';

/** Remove the one-use code from browser history before any request is made. */
export async function bootstrapSession(): Promise<SessionState> {
  const params = new URLSearchParams(window.location.hash.slice(1));
  const code = params.get('handoff');
  if (code !== null) {
    history.replaceState(null, '', window.location.pathname + window.location.search);
    try {
      await redeemHandoff(code);
    } catch {
      const existing = await probeSession();
      if (existing.kind === 'ready') return existing;
      return { kind: 'needs-token', reason: 'This launch link expired or was already used. Wake Ultron again to open a fresh session.' };
    }
  }
  return probeSession();
}

const TOKEN_PATTERN = /^[A-Za-z0-9._~+/=-]{16,512}$/;

/** Where the client is in its bootstrap. */
export type SessionState =
  | { kind: 'checking' }
  | { kind: 'needs-token'; reason: string }
  | { kind: 'ready'; status: Status };

/** True when the string looks like a token and not like a copied URL. */
export function looksLikeToken(value: string): boolean {
  return TOKEN_PATTERN.test(value.trim());
}

/**
 * Probe the existing session.
 *
 * `needs-token` is the *honest* state: the client does not own the token, so
 * it cannot distinguish "no cookie" from "wrong cookie". Both mean the same
 * thing to the user: paste the token.
 */
export async function probeSession(): Promise<SessionState> {
  try {
    const current = await status();
    return { kind: 'ready', status: current };
  } catch (error) {
    if (error instanceof ApiError) {
      if (error.status === 401 || error.status === 403) {
        return { kind: 'needs-token', reason: error.message };
      }
      return { kind: 'needs-token', reason: `${error.code}: ${error.message}` };
    }
    return { kind: 'needs-token', reason: 'the service did not answer' };
  }
}

/**
 * Exchange a token for a cookie, then verify the exchange actually worked.
 *
 * The verification matters: a `Set-Cookie` that the browser rejected (a
 * different host, a blocked cookie) would otherwise look like success and
 * fail on the *next* request, far from the cause.
 */
export async function establishSession(token: string): Promise<SessionState> {
  const trimmed = token.trim();
  if (!looksLikeToken(trimmed)) {
    return { kind: 'needs-token', reason: 'that does not look like an Ultron token' };
  }
  try {
    await createSession(trimmed);
  } catch (error) {
    const message = error instanceof ApiError ? error.message : 'the session request failed';
    return { kind: 'needs-token', reason: message };
  }
  return probeSession();
}
