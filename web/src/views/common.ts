/**
 * Small presentational pieces shared by the views.
 *
 * Everything here takes already-normalised data and returns nodes. No
 * function in this file reads global state, which is what makes the views
 * testable without a running service.
 */

import { formatDuration, h, hostOf, safeLink, type Child } from '../dom';

/** A titled panel. */
export function panel(title: string, ...children: Child[]): HTMLElement {
  return h(
    'section',
    { class: 'panel' },
    h('header', { class: 'panel-head' }, h('h2', { text: title })),
    ...children,
  );
}

/** A small status pill. `tone` picks the colour. */
export function badge(text: string, tone: 'neutral' | 'good' | 'warn' | 'bad' = 'neutral'): HTMLElement {
  return h('span', { class: `badge badge-${tone}`, text });
}

/** A labelled key/value row. */
export function stat(label: string, value: string, hint?: string): HTMLElement {
  return h(
    'div',
    { class: 'stat' },
    h('span', { class: 'stat-label', text: label }),
    h('span', { class: 'stat-value', text: value }),
    hint ? h('span', { class: 'stat-hint', text: hint }) : null,
  );
}

/** An empty-state block. `hint` explains what would fill it. */
export function emptyState(title: string, hint: string): HTMLElement {
  return h(
    'div',
    { class: 'empty' },
    h('p', { class: 'empty-title', text: title }),
    h('p', { class: 'empty-hint', text: hint }),
  );
}

/** An inline notice. Errors are announced politely, never as a modal. */
export function notice(kind: 'info' | 'error', text: string): HTMLElement {
  return h('div', { class: `notice notice-${kind}`, attrs: { role: kind === 'error' ? 'alert' : 'status' } }, text);
}

/** A proportional bar, for a 0..1 value. */
export function meter(value: number, label: string): HTMLElement {
  const pct = Math.max(0, Math.min(1, Number.isFinite(value) ? value : 0)) * 100;
  return h(
    'div',
    { class: 'meter' },
    h('span', { class: 'meter-label', text: label }),
    h(
      'span',
      { class: 'meter-track' },
      h('span', { class: 'meter-fill', style: { width: `${pct.toFixed(1)}%` } }),
    ),
    h('span', { class: 'meter-value', text: `${Math.round(pct)}%` }),
  );
}

/** An ordered citation. */
export function citationRow(index: number, title: string, url: string, snippet: string, source: string): HTMLElement {
  return h(
    'li',
    { class: 'citation' },
    h('span', { class: 'citation-index', text: `${index}.` }),
    h(
      'div',
      { class: 'citation-body' },
      h('div', { class: 'citation-title' }, safeLink(url, title)),
      h('div', { class: 'citation-meta' }, `${hostOf(url)} · ${source}`),
      snippet ? h('p', { class: 'citation-snippet', text: snippet }) : null,
    ),
  );
}

/** A compact "engine used / failed" summary. */
export function engineSummary(used: string[], failed: string[]): HTMLElement {
  const parts: Child[] = [];
  if (used.length > 0) parts.push(h('span', { class: 'engines-used', text: `answered: ${used.join(', ')}` }));
  if (failed.length > 0)
    parts.push(
      h('span', {
        class: 'engines-failed',
        text: `no answer from: ${failed.join(', ')}`,
        attrs: { title: 'these engines were tried and did not respond' },
      }),
    );
  if (parts.length === 0) parts.push(h('span', { class: 'engines-none', text: 'no engines were contacted' }));
  return h('div', { class: 'engines' }, ...parts);
}

/** A duration, formatted. */
export function duration(value: number): string {
  return formatDuration(value);
}
