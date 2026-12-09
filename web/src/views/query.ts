/**
 * The Search and Recall view.
 *
 * One view serves both because the difference between them is a JSON flag
 * and an endpoint, not a different screen: "search the web" and "search what
 * I already collected" produce the same envelope, so they render through the
 * same code and the offline label is the only visible difference.
 *
 * What this view is careful about:
 *
 * - **Conflicts are shown as conflicts.** A comparison between two sources
 *   that disagree gets its own block with both sentences and both values.
 *   Agreeing sources are listed separately, because burying a disagreement
 *   in a footnote is the failure mode this product exists to avoid.
 * - **Every claim is anchored.** The answer text is rendered as text,
 *   evidence is numbered, and the citation list names the host.
 */

import { h, hostOf, safeLink, type Child } from '../dom';
import type { Answer, CorpusHit, EvidenceComparison, QueryResult } from '../api/types';
import { badge, citationRow, emptyState, engineSummary, panel } from './common';

const RELATION_LABEL: Record<string, string> = {
  numeric_difference: 'different numbers',
  negation_difference: 'one source negates the other',
  time_context_difference: 'different time period',
  not_comparable: 'not comparable',
  agree: 'agree',
  unknown: 'difference',
};

/** Render one evidence sentence with its anchor. */
function evidenceRow(id: string, excerpt: string, title: string, url: string, source: string, score: number): HTMLElement {
  return h(
    'li',
    { class: 'evidence' },
    h('span', { class: 'evidence-anchor', text: `[${id}]` }),
    h(
      'div',
      { class: 'evidence-body' },
      h('blockquote', { class: 'evidence-quote', text: `“${excerpt}”` }),
      h(
        'div',
        { class: 'evidence-meta' },
        safeLink(url, title),
        h('span', { class: 'evidence-source', text: ` · ${source}` }),
        h('span', { class: 'evidence-score', text: ` · match ${Math.round(score * 100)}%` }),
      ),
    ),
  );
}

/**
 * Render one disagreement.
 *
 * The note is the server's neutral description; it is shown verbatim rather
 * than re-worded here, because rewording is how a "reports a difference"
 * turns into an "is wrong".
 */
function comparisonRow(comparison: EvidenceComparison): HTMLElement {
  const label = RELATION_LABEL[comparison.relation] ?? RELATION_LABEL['unknown'];
  const values: Child[] = [];
  if (comparison.leftValue !== null || comparison.rightValue !== null) {
    const unit = comparison.unit ? ` ${comparison.unit}` : '';
    values.push(
      h('div', {
        class: 'comparison-values',
        text: `${comparison.leftValue ?? '—'}${unit} vs ${comparison.rightValue ?? '—'}${unit}`,
      }),
    );
  }
  if (comparison.timeContext) {
    values.push(h('div', { class: 'comparison-time', text: `time context: ${comparison.timeContext}` }));
  }

  return h(
    'li',
    { class: 'comparison', data: { relation: comparison.relation } },
    h(
      'div',
      { class: 'comparison-head' },
      badge(label, comparison.relation === 'agree' ? 'good' : 'warn'),
      h('span', { class: 'comparison-anchors', text: `[${comparison.leftId}] ↔ [${comparison.rightId}]` }),
    ),
    comparison.note ? h('p', { class: 'comparison-note', text: comparison.note }) : null,
    ...values,
    h(
      'div',
      { class: 'comparison-links' },
      safeLink(comparison.leftUrl, hostOf(comparison.leftUrl)),
      h('span', { text: ' · ' }),
      safeLink(comparison.rightUrl, hostOf(comparison.rightUrl)),
    ),
  );
}

/** Render the forward answer. */
function answerBlock(answer: Answer, offline: boolean): HTMLElement {
  const disagreements = answer.comparisons.filter((entry) => entry.relation !== 'agree');
  const agreements = answer.comparisons.filter((entry) => entry.relation === 'agree');

  const body: Child[] = [
    h('div', { class: 'answer-text', text: answer.text || '(the server returned an empty answer)' }),
    h(
      'div',
      { class: 'answer-meta' },
      badge(offline ? 'corpus only' : 'live web', offline ? 'warn' : 'good'),
      answer.elapsedMs ? h('span', { class: 'answer-time', text: `in ${Math.round(answer.elapsedMs / 1_000 * 100) / 100}s` }) : null,
      answer.citations.length ? h('span', { text: `${answer.citations.length} citation(s)` }) : null,
      answer.evidence.length ? h('span', { text: `${answer.evidence.length} evidence item(s)` }) : null,
    ),
    engineSummary(answer.enginesUsed, answer.enginesFailed),
  ];

  if (answer.subQueries.length > 0) {
    body.push(
      h(
        'details',
        { class: 'sub-queries' },
        h('summary', { text: `${answer.subQueries.length} planned sub-quer${answer.subQueries.length === 1 ? 'y' : 'ies'}` }),
        h('ul', {}, ...answer.subQueries.map((query) => h('li', { text: query }))),
      ),
    );
  }

  if (answer.evidence.length > 0) {
    body.push(
      panel(
        'Evidence',
        h(
          'ol',
          { class: 'evidence-list' },
          ...answer.evidence.map((item) =>
            evidenceRow(item.id, item.excerpt, item.title, item.url, item.source, item.score),
          ),
        ),
      ),
    );
  }

  if (disagreements.length > 0) {
    body.push(
      panel(
        `Sources disagree (${disagreements.length})`,
        h('p', {
          class: 'panel-note',
          text: 'Ultron reports what each source says. It does not decide which one is right.',
        }),
        h('ul', { class: 'comparison-list' }, ...disagreements.map(comparisonRow)),
      ),
    );
  }

  if (agreements.length > 0) {
    body.push(
      panel(
        `Sources agree (${agreements.length})`,
        h('ul', { class: 'comparison-list' }, ...agreements.map(comparisonRow)),
      ),
    );
  }

  if (answer.citations.length > 0) {
    body.push(
      panel(
        'Sources',
        h(
          'ol',
          { class: 'citation-list' },
          ...answer.citations.map((citation, index) =>
            citationRow(index + 1, citation.title, citation.url, citation.snippet, citation.source),
          ),
        ),
      ),
    );
  }

  if (answer.cancelled) {
    body.push(h('div', { class: 'notice notice-info', text: 'This request was cancelled before it finished.' }));
  }

  return h('article', { class: 'answer', data: { offline: String(offline) } }, ...body);
}

/** Render one corpus hit. */
function hitRow(hit: CorpusHit): HTMLElement {
  return h(
    'li',
    { class: 'hit' },
    h(
      'div',
      { class: 'hit-head' },
      h('span', { class: 'hit-title', text: hit.title }),
      badge(hit.kind || 'unit', 'neutral'),
      hit.score ? h('span', { class: 'hit-score', text: Math.round(hit.score * 100) + '%' }) : null,
    ),
    hit.snippet || hit.body
      ? h('p', { class: 'hit-snippet', text: hit.snippet || hit.body.slice(0, 240) })
      : null,
    h(
      'div',
      { class: 'hit-meta' },
      hit.url ? safeLink(hit.url, hostOf(hit.url)) : h('span', { text: 'no source url' }),
      h('span', { text: ` · ${hit.source || 'unknown'}` }),
      hit.originQuery ? h('span', { text: ` · collected by “${hit.originQuery}”` }) : null,
    ),
  );
}

/** Render a completed query result. */
export function renderResult(result: QueryResult, kind: 'search' | 'recall' | null): HTMLElement {
  const children: Child[] = [];

  if (kind === 'recall') {
    children.push(
      h(
        'div',
        { class: 'result-head' },
        h('h2', { text: `Corpus results` }),
        h('span', { class: 'result-count', text: `${result.hits.length} hit(s)` }),
        badge(result.offline ? 'corpus only' : 'live', result.offline ? 'warn' : 'good'),
      ),
    );
    children.push(
      result.hits.length > 0
        ? h('ul', { class: 'hit-list' }, ...result.hits.map(hitRow))
        : emptyState('Nothing in the corpus matches that', 'Search first, or raise the corpus with a pipeline run.'),
    );
  } else if (result.answer) {
    children.push(answerBlock(result.answer, result.offline));
  } else {
    children.push(emptyState('No answer yet', 'Type a question and press Search.'));
  }

  if (result.error) children.unshift(h('div', { class: 'notice notice-error', text: result.error }));

  return h('div', { class: 'result' }, ...children);
}
