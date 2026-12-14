/**
 * The application shell.
 *
 * Responsibilities, and nothing else:
 *
 * - bootstrap the session (cookie, or ask for the token);
 * - route four tabs;
 * - send search/recall with a client-generated request id, and let the
 *   Cancel and Stop buttons act on it;
 * - hold one event socket open, reconnecting with backoff, and fold the
 *   events into the local log.
 *
 * The views are pure functions of the store, so this file subscribes once
 * and re-renders the active tab. That is more than enough for four screens
 * and it keeps the update path obvious.
 */

import './styles.css';

import { ApiError, cancel, dashboard, openEvents, recall, search, stopService } from './api/client';
import { h, mount, type Child } from './dom';
import { bootstrapSession, establishSession, probeSession } from './session';
import { logEvent, newRequestId, state, subscribe, TABS, update, type Tab } from './store';
import { badge, emptyState, notice } from './views/common';
import { renderResult } from './views/query';
import { dashboardPanel, eventPanel, statusPanel } from './views/status';

const appRoot = document.getElementById('app');
if (!appRoot) throw new Error('the shell is missing its #app mount point');
const root: HTMLElement = appRoot;

// ---------------------------------------------------------------------------
// The session gate
// ---------------------------------------------------------------------------

function tokenGate(): HTMLElement {
  const input = h('input', {
    class: 'token-input',
    attrs: {
      type: 'password',
      name: 'token',
      placeholder: 'paste the ULTRON_TOKEN',
      autocomplete: 'off',
      spellcheck: false,
      'aria-label': 'Ultron access token',
    },
  });
  const error = h('div', { class: 'gate-error', attrs: { role: 'alert' } });
  const submit = h('button', { class: 'primary', attrs: { type: 'submit' }, text: 'Unlock' });

  const form = h(
    'form',
    {
      class: 'gate-form',
      on: {
        submit: (event) => {
          event.preventDefault();
          const token = input.value.trim();
          input.value = '';
          error.textContent = '';
          submit.disabled = true;
          submit.textContent = 'Checking…';
          void establishSession(token).then((result) => {
            submit.disabled = false;
            submit.textContent = 'Unlock';
            if (result.kind === 'ready') {
              update({ session: result, status: result.status, notice: null });
              return;
            }
            if (result.kind === 'needs-token') error.textContent = result.reason;
            else error.textContent = 'the check did not finish';
          });
        },
      },
    },
    input,
    submit,
    error,
  );

  const reason = state.session.kind === 'needs-token' ? state.session.reason : null;

  return h(
    'div',
    { class: 'gate' },
    h('h1', { class: 'gate-title', text: 'Ultron' }),
    h('p', {
      class: 'gate-hint',
      text: 'Open Ultron through rusty-ultron and wake it to sign in automatically. No external API key or account is needed. Manual local access is available below.',
    }),
    lineBr(reason),
    form,
  );
}

function lineBr(text: string | null): Child {
  if (!text) return null;
  return h('p', { class: 'gate-reason', text });
}

// ---------------------------------------------------------------------------
// The query form
// ---------------------------------------------------------------------------

function queryForm(tab: Tab): HTMLElement {
  const pending = state.pending;
  const input = h('input', {
    class: 'query-input',
    attrs: {
      type: 'search',
      name: 'q',
      placeholder: tab === 'recall' ? 'search what you already collected' : 'ask a question',
      autocomplete: 'off',
      'aria-label': 'query',
      value: state.query,
    },
  });

  const submit = h('button', { class: 'primary', attrs: { type: 'submit' }, text: tab === 'recall' ? 'Recall' : 'Search' });
  const cancelButton = h('button', {
    class: 'secondary',
    attrs: { type: 'button' },
    text: 'Cancel',
    on: { click: () => void cancelPending() },
  });
  const stopButton = h('button', {
    class: 'secondary danger',
    attrs: { type: 'button' },
    text: 'Stop service',
    on: { click: () => void stopPlayback() },
  });

  const form = h(
    'form',
    {
      class: 'query-form',
      on: {
        submit: (event) => {
          event.preventDefault();
          const query = input.value.trim();
          if (!query) {
            update({ notice: { kind: 'error', text: 'the query must not be empty' } });
            return;
          }
          update({ query });
          void runQuery(tab === 'recall' ? 'recall' : 'search', query);
        },
      },
    },
    input,
    submit,
    cancelButton,
    stopButton,
  );

  if (!pending) return form;

  // A running job shows its stage, and the button that matters is Cancel.
  return h(
    'div',
    { class: 'query-block' },
    form,
    h(
      'div',
      { class: 'pending', data: { request: pending.requestId } },
      badge(pending.stage || 'running', 'neutral'),
      h('span', { class: 'pending-query', text: pending.query }),
      h('span', { class: 'pending-id', text: pending.requestId }),
    ),
  );
}

// ---------------------------------------------------------------------------
// The actions
// ---------------------------------------------------------------------------

async function runQuery(kind: 'search' | 'recall', query: string): Promise<void> {
  if (state.pending) {
    update({ notice: { kind: 'error', text: 'a request is already running — cancel it first' } });
    return;
  }

  const requestId = newRequestId();
  update({
    pending: { requestId, query, offline: kind === 'recall', stage: 'starting', startedAt: performance.now() },
    notice: null,
  });

  try {
    const result = kind === 'recall' ? await recall(query) : await search(query, false, requestId);
    update({ result, resultKind: kind, pending: null });
    // A live search writes to the corpus, so the counters are now stale.
    if (kind === 'search') void refreshDashboard();
  } catch (error) {
    update({ pending: null, notice: { kind: 'error', text: describe(error) } });
  }
}

async function cancelPending(): Promise<void> {
  const pending = state.pending;
  if (!pending) return;
  try {
    await cancel(pending.requestId);
    update({ pending: null, notice: { kind: 'info', text: 'the request was cancelled' } });
  } catch (error) {
    update({ notice: { kind: 'error', text: describe(error) } });
  }
}

async function stopPlayback(): Promise<void> {
  try {
    await stopService();
    update({ notice: { kind: 'info', text: 'the service stopped accepting work' } });
  } catch (error) {
    update({ notice: { kind: 'error', text: describe(error) } });
  }
}

async function refreshDashboard(): Promise<void> {
  try {
    const value = await dashboard();
    update({ dashboard: value, dashboardError: null });
  } catch (error) {
    update({ dashboardError: describe(error) });
  }
}

/** Turn any thrown value into a sentence a person can act on. */
function describe(error: unknown): string {
  if (error instanceof ApiError) {
    const id = error.requestId ? ` (request ${error.requestId})` : '';
    if (error.status === 401 || error.status === 403) {
      return 'the session expired; refresh and paste the token again';
    }
    return `${error.message}${id}`;
  }
  if (error instanceof Error) return error.message;
  return 'the request failed';
}

// ---------------------------------------------------------------------------
// The event socket
// ---------------------------------------------------------------------------

let socket: WebSocket | null = null;
let reconnectTimer: number | null = null;
let reconnectDelay = 1_000;

function connectEvents(): void {
  if (socket && socket.readyState <= WebSocket.OPEN) return;
  try {
    void openEvents(handleEvent).then((open) => {
      socket = open;
      open.addEventListener('open', () => {
        reconnectDelay = 1_000;
        update({ connected: true });
      });
      open.addEventListener('close', () => {
        socket = null;
        update({ connected: false });
        scheduleReconnect();
      });
    });
  } catch {
    update({ connected: false });
    scheduleReconnect();
  }
}

function scheduleReconnect(): void {
  if (reconnectTimer !== null) return;
  // Exponential backoff, capped at 20 s: a service restart takes a few
  // seconds, and a tight reconnect loop would bury the cause in noise.
  reconnectTimer = window.setTimeout(() => {
    reconnectTimer = null;
    reconnectDelay = Math.min(reconnectDelay * 2, 20_000);
    connectEvents();
  }, reconnectDelay);
}

function handleEvent(raw: unknown): void {
  const event = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const type = typeof event.type === 'string' ? event.type : 'unknown';

  if (type === 'query_progress') {
    const requestId = typeof event.request_id === 'string' ? event.request_id : '';
    if (state.pending && requestId === state.pending.requestId) {
      update({ pending: { ...state.pending, stage: typeof event.stage === 'string' ? event.stage : 'running' } });
    }
  }

  if (type === 'stopping') {
    update({ notice: { kind: 'info', text: 'the service is shutting down' } });
  }

  logEvent(type, event.detail ?? event.stage ?? event.query ?? event.message ?? '');
}

// ---------------------------------------------------------------------------
// The shell
// ---------------------------------------------------------------------------

function shell(): HTMLElement {
  const nav = h(
    'nav',
    { class: 'tabs', attrs: { role: 'tablist' } },
    ...TABS.map((tab) =>
      h('button', {
        class: `tab${state.tab === tab.id ? ' active' : ''}`,
        attrs: { type: 'button', role: 'tab', 'aria-selected': String(state.tab === tab.id) },
        text: tab.label,
        on: {
          click: () => {
            update({ tab: tab.id });
            if (tab.id === 'dashboard' && !state.dashboard) void refreshDashboard();
          },
        },
      }),
    ),
  );

  const connection = h(
    'div',
    { class: 'connection' },
    badge(state.connected ? 'events live' : 'events offline', state.connected ? 'good' : 'warn'),
  );

  const header = h(
    'header',
    { class: 'shell-head' },
    h('span', { class: 'brand', text: 'Ultron' }),
    nav,
    connection,
  );

  return h('div', { class: 'shell' }, header, h('main', { class: 'shell-main' }, body()));
}

function body(): Child {
  if (state.notice) {
    const banner = notice(state.notice.kind, state.notice.text);
    return h('div', { class: 'view' }, banner, view());
  }
  return h('div', { class: 'view' }, view());
}

function view(): Child {
  switch (state.tab) {
    case 'search':
    case 'recall':
      return h(
        'div',
        { class: 'query-view' },
        queryForm(state.tab),
        state.result ? renderResult(state.result, state.resultKind) : emptyState(...emptyCopy(state.tab)),
      );
    case 'dashboard':
      return h(
        'div',
        { class: 'dashboard-view' },
        dashboardPanel(state.dashboard, state.dashboardError),
        h('div', { class: 'button-row' },
          h('button', {
            class: 'secondary',
            attrs: { type: 'button' },
            text: 'Refresh',
            on: { click: () => void refreshDashboard() },
          }),
        ),
      );
    case 'status':
      return h(
        'div',
        { class: 'status-view' },
        statusPanel(state.status, state.connected),
        eventPanel(state.events),
        h('button', {
          class: 'secondary',
          attrs: { type: 'button' },
          text: 'Re-check',
          on: { click: () => void reloadStatus() },
        }),
      );
    default:
      return null;
  }
}

function emptyCopy(tab: Tab): [string, string] {
  if (tab === 'recall') {
    return [
      'Nothing to recall yet',
      'Recall reads the corpus. Search the web first, then recall what was collected.',
    ];
  }
  return ['Ask Ultron something', 'The answer will list its evidence, and say so when sources disagree.'];
}

async function reloadStatus(): Promise<void> {
  const result = await probeSession();
  if (result.kind === 'ready') {
    update({ session: result, status: result.status });
    return;
  }
  update({ session: result });
}

// ---------------------------------------------------------------------------
// Render loop
// ---------------------------------------------------------------------------

subscribe(() => {
  mount(root, state.session.kind === 'ready' ? shell() : state.session.kind === 'checking' ? loading() : tokenGate());
});

function loading(): HTMLElement {
  return h('div', { class: 'gate' }, h('h1', { class: 'gate-title', text: 'Ultron' }), h('p', { text: 'checking the session…' }));
}

// ---------------------------------------------------------------------------
// Start
// ---------------------------------------------------------------------------

function start(): void {
  mount(root, loading());
  void bootstrapSession().then((result) => {
    update({ session: result, status: result.kind === 'ready' ? result.status : null });
    if (result.kind === 'ready') connectEvents();
  });
}

start();

// A second wake navigates an already-open tab to `#handoff=...`. That is a
// same-document navigation, so nothing above runs again; reload once so the
// fresh, single-use code is redeemed instead of silently ignored.
window.addEventListener('hashchange', () => {
  if (new URLSearchParams(window.location.hash.slice(1)).has('handoff')) window.location.reload();
});
