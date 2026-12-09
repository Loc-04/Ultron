/**
 * The Status view.
 *
 * The dashboard is for the corpus; this view is for the *process*: is the
 * service ready, is the voice subsystem usable, is a job running, and what
 * has the server reported recently. It is the place a user looks after
 * something went wrong, so it prefers exact values over reassurance — a
 * missing ASR model is stated as a missing model, with the server's own
 * error text.
 */

import { h, type Child } from '../dom';
import type { Dashboard, Status } from '../api/types';
import { badge, emptyState, meter, panel, stat } from './common';
import type { LoggedEvent } from '../store';

/** Render the `/api/status` block. */
export function statusPanel(status: Status | null, connected: boolean): HTMLElement {
  if (!status) {
    return panel('Service', emptyState('Status unavailable', 'The service has not answered yet.'));
  }

  const voice = status.extra['voice'] as
    | { ready?: boolean; asr_ready?: boolean; tts_ready?: boolean; asr_error?: string | null; tts_error?: string | null }
    | undefined;
  const running = status.extra['running_jobs'];
  const stopping = status.extra['stopping'];

  const children: Child[] = [
    h(
      'div',
      { class: 'stat-grid' },
      stat('State', status.state || (status.busy ? 'busy' : 'idle')),
      stat('Corpus units', status.units === null ? 'not reported here' : String(status.units)),
      stat('Running jobs', String(typeof running === 'number' ? running : 0)),
      stat('Events socket', connected ? 'connected' : 'disconnected'),
    ),
  ];

  if (status.extra['version']) children.push(stat('Version', String(status.extra['version'])));

  children.push(
    h(
      'div',
      { class: 'pill-row' },
      badge(stopping === true ? 'stopping' : 'accepting work', stopping === true ? 'bad' : 'good'),
      badge(voice?.asr_ready ? 'ASR ready' : 'ASR unavailable', voice?.asr_ready ? 'good' : 'warn'),
      badge(voice?.tts_ready ? 'TTS ready' : 'TTS unavailable', voice?.tts_ready ? 'good' : 'warn'),
      badge(status.offline ? 'offline' : 'online', status.offline ? 'warn' : 'neutral'),
    ),
  );

  // The server's own words, not a paraphrase: an operator needs the exact
  // cause ("encoder.onnx is missing") to fix it.
  if (voice?.asr_error) children.push(h('div', { class: 'notice notice-error', text: `ASR: ${voice.asr_error}` }));
  if (voice?.tts_error) children.push(h('div', { class: 'notice notice-error', text: `TTS: ${voice.tts_error}` }));

  const db = status.extra['database'];
  if (typeof db === 'string') children.push(stat('Database', db));

  return panel('Service', ...children);
}

/** Render the event log. */
export function eventPanel(events: LoggedEvent[]): HTMLElement {
  if (events.length === 0) {
    return panel('Events', emptyState('No events yet', 'Server-sent events appear here as they arrive.'));
  }
  const rows = [...events].reverse().slice(0, 60).map((entry) =>
    h(
      'li',
      { class: 'event-row', data: { type: entry.type } },
      h('span', { class: 'event-at', text: `${(entry.at / 1_000).toFixed(1)}s` }),
      h('span', { class: 'event-type', text: entry.type }),
      h('span', { class: 'event-detail', text: entry.detail }),
    ),
  );
  return panel('Events', h('ul', { class: 'event-list' }, ...rows));
}

/**
 * Render the dashboard.
 *
 * Three heat maps are required by the acceptance gate: hourly × weekday,
 * engine × date, and the calendar. The first two are here; the calendar is
 * the corpus timeline and is only drawn when the server sends one, because
 * drawing an empty grid would claim "no activity" where the truth is "no
 * measurement".
 */
export function dashboardPanel(dashboard: Dashboard | null, error: string | null): HTMLElement {
  if (error) {
    return panel('Dashboard', h('div', { class: 'notice notice-error', text: error }));
  }
  if (!dashboard) {
    return panel('Dashboard', emptyState('Loading', 'The dashboard has not been fetched yet.'));
  }
  if (dashboard.empty) {
    return panel(
      'Dashboard',
      emptyState('The corpus is empty', 'Run a search, then a pipeline run, and the analytics will fill in.'),
    );
  }

  const children: Child[] = [
    h(
      'div',
      { class: 'stat-grid' },
      stat('Units', String(dashboard.totals.units)),
      stat('Queries', String(dashboard.totals.queries)),
      stat('Raw captures', String(dashboard.totals.rawCaptures)),
      stat('Evidence', String(dashboard.totals.evidence)),
    ),
    meter(dashboard.quality.score, `quality (${dashboard.quality.unitsTraced}/${dashboard.quality.unitsTotal} traced)`),
    meter(dashboard.quality.coverage, 'coverage'),
    h('p', {
      class: 'panel-note',
      text: `${dashboard.quality.unitsUndated} unit(s) have no date; they are shown as unmeasured, not as zero.`,
    }),
    renderHourWeekday(dashboard),
  ];

  if (dashboard.engineDate.length > 0) children.push(renderEngineDate(dashboard));
  if (dashboard.kinds.length > 0) children.push(renderGroups('Units by kind', dashboard.kinds));
  if (dashboard.sources.length > 0) children.push(renderGroups('Units by source', dashboard.sources));

  if (dashboard.runs.length > 0) {
    children.push(
      panel(
        'Recent pipeline runs',
        h(
          'table',
          { class: 'runs-table' },
          h(
            'thead',
            {},
            h(
              'tr',
              {},
              ...['run', 'status', 'seen', 'added', 'raw', 'evidence', 'quality'].map((label) =>
                h('th', { text: label }),
              ),
            ),
          ),
          h(
            'tbody',
            {},
            ...dashboard.runs.map((run) =>
              h(
                'tr',
                { attrs: run.error ? { title: run.error } : {} },
                h('td', { text: String(run.runId) }),
                h('td', {}, badge(run.status, run.status === 'ok' ? 'good' : run.status === 'failed' ? 'bad' : 'neutral')),
                h('td', { text: String(run.unitsSeen) }),
                h('td', { text: String(run.unitsAdded) }),
                h('td', { text: String(run.rawCaptured) }),
                h('td', { text: String(run.evidenceCreated) }),
                h('td', { text: `${Math.round(run.quality * 100)}%` }),
              ),
            ),
          ),
        ),
      ),
    );
  }

  return panel('Dashboard', ...children);
}

/** Draw the 7 × 24 grid. */
function renderHourWeekday(dashboard: Dashboard): HTMLElement {
  if (dashboard.hourWeekday.length === 0) {
    return h('p', { class: 'panel-note', text: 'The hourly heat map has no measurements yet.' });
  }

  const weeks = new Set(dashboard.hourWeekday.map((cell) => cell.row)).size;
  const cells = dashboard.hourWeekday.map((cell) =>
    h('span', {
      class: 'heat-cell',
      attrs: { title: cell.title },
      data: { count: String(cell.count) },
      style: { '--intensity': String(cell.intensity) },
    }),
  );

  return h(
    'div',
    { class: 'heat-block' },
    h('h3', { text: `Hourly activity (${weeks} rows, UTC)` }),
    h('div', { class: 'heat-grid', style: { '--columns': '24' } }, ...cells),
  );
}

/** Draw the engine × date strip. */
function renderEngineDate(dashboard: Dashboard): HTMLElement {
  const cells = dashboard.engineDate.map((cell) =>
    h('span', {
      class: `heat-cell heat-day${cell.state === 'unknown' ? ' heat-unknown' : ''}`,
      attrs: { title: cell.title, 'aria-label': cell.title, role: 'img', 'data-state': cell.state },
      style: { '--intensity': String(cell.intensity) },
    }),
  );
  return h(
    'div',
    { class: 'heat-block' },
    h('h3', { text: 'Activity by date (unknown ≠ zero)' }),
    h('div', { class: 'heat-grid heat-dates' }, ...cells),
  );
}

/** Draw a labelled breakdown. */
function renderGroups(title: string, groups: { label: string; count: number; intensity: number }[]): HTMLElement {
  return h(
    'div',
    { class: 'heat-block' },
    h('h3', { text: title }),
    h(
      'ul',
      { class: 'group-list' },
      ...groups.map((group) =>
        h(
          'li',
          { class: 'group-row' },
          h('span', { class: 'group-label', text: group.label || '(unlabelled)' }),
          h(
            'span',
            { class: 'group-bar' },
            h('span', { class: 'group-fill', style: { width: `${Math.round(group.intensity * 100)}%` } }),
          ),
          h('span', { class: 'group-count', text: String(group.count) }),
        ),
      ),
    ),
  );
}
