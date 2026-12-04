/**
 * Tolerant normalisation of server payloads.
 *
 * The backend contract is still in flux, so nothing here throws on a missing
 * or oddly-typed field: every reader walks a set of candidate key names and
 * falls back to a safe default. That keeps the UI alive against a server that
 * renames a field, and it keeps the Playwright fixtures simple — the mocks
 * only have to produce *a* shape the adapter understands.
 */

import type {
  Answer,
  AppConfig,
  Citation,
  CorpusHit,
  Dashboard,
  HeatCell,
  HeatGroup,
  Page,
  PipelineRunResult,
  QueryResult,
  Status,
} from './types';

/** Read a value that may live under any of several keys. */
export function pick(source: unknown, ...keys: string[]): unknown {
  if (!source || typeof source !== 'object') return undefined;
  const record = source as Record<string, unknown>;
  for (const key of keys) {
    const value = record[key];
    if (value !== undefined && value !== null) return value;
  }
  return undefined;
}

/** Read a string, tolerating numbers and booleans. */
export function asString(value: unknown, fallback = ''): string {
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return fallback;
}

/** Read a finite number. */
export function asNumber(value: unknown, fallback = 0): number {
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  if (typeof value === 'string') {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return fallback;
}

/** Read a boolean, accepting the usual string spellings. */
export function asBoolean(value: unknown, fallback = false): boolean {
  if (typeof value === 'boolean') return value;
  if (typeof value === 'number') return value !== 0;
  if (typeof value === 'string') {
    const lowered = value.trim().toLowerCase();
    if (['true', '1', 'yes', 'y', 'on'].includes(lowered)) return true;
    if (['false', '0', 'no', 'n', 'off', ''].includes(lowered)) return false;
  }
  return fallback;
}

/** Read an array, accepting a single value or a wrapped object. */
export function asArray(value: unknown, ...keys: string[]): unknown[] {
  if (Array.isArray(value)) return value;
  if (value && typeof value === 'object') {
    const record = value as Record<string, unknown>;
    for (const key of [...keys, 'items', 'data', 'results', 'hits', 'rows']) {
      const nested = record[key];
      if (Array.isArray(nested)) return nested;
    }
  }
  return [];
}

/** Read a string list. */
export function asStringList(value: unknown, ...keys: string[]): string[] {
  return asArray(value, ...keys)
    .map((entry) => asString(entry))
    .filter((entry) => entry.length > 0);
}

/**
 * Normalise one citation. Citations are the one place where remote strings
 * end up in the DOM, so the adapter keeps them as plain data and the view
 * layer never assigns them to `innerHTML`.
 */
export function normalizeCitation(raw: unknown): Citation {
  return {
    title: asString(pick(raw, 'title', 'name', 'heading'), '(untitled)'),
    url: asString(pick(raw, 'url', 'link', 'href')),
    snippet: asString(pick(raw, 'snippet', 'description', 'summary', 'text')),
    source: asString(pick(raw, 'source', 'engine', 'provider'), 'unknown'),
    score: asNumber(pick(raw, 'score', 'relevance', 'confidence')),
  };
}

/** Normalise one fetched page. */
export function normalizePage(raw: unknown): Page {
  return {
    url: asString(pick(raw, 'url', 'link')),
    title: asString(pick(raw, 'title', 'name')),
    text: asString(pick(raw, 'text', 'content', 'body')),
  };
}

/**
 * Normalise an answer.
 *
 * The server may nest the answer under `answer` / `result` / `data`, or send
 * it at the top level. All three are accepted.
 */
export function normalizeAnswer(raw: unknown): Answer {
  const source = pick(raw, 'answer', 'result', 'data') ?? raw;
  const container = source && typeof source === 'object' ? (source as Record<string, unknown>) : {};
  const citations = asArray(container.citations ?? pick(source, 'citations', 'sources', 'references')).map(
    normalizeCitation,
  );
  const pages = asArray(container.pages ?? pick(source, 'pages', 'documents')).map(normalizePage);
  const enginesUsed = asStringList(
    container.engines_used ?? container.enginesUsed ?? pick(source, 'engines_used', 'enginesUsed', 'engines'),
  );
  const enginesFailed = asStringList(
    container.engines_failed ?? container.enginesFailed ?? pick(source, 'engines_failed', 'enginesFailed'),
  );
  return {
    text: asString(pick(container, 'text', 'answer', 'content', 'summary')),
    citations,
    enginesUsed,
    enginesFailed,
    elapsedMs: asNumber(pick(container, 'elapsed_ms', 'elapsedMs', 'duration_ms', 'took_ms')),
    pages,
    cancelled: asBoolean(pick(container, 'cancelled', 'canceled', 'aborted')),
  };
}

/** Normalise one corpus hit. */
export function normalizeHit(raw: unknown): CorpusHit {
  return {
    id: asNumber(pick(raw, 'id', 'unit_id', 'unitId')),
    title: asString(pick(raw, 'title', 'name'), '(untitled)'),
    body: asString(pick(raw, 'body', 'text', 'content')),
    kind: asString(pick(raw, 'kind', 'type'), 'web'),
    source: asString(pick(raw, 'source', 'engine', 'origin'), 'unknown'),
    url: asString(pick(raw, 'url', 'link')),
    createdAt: asNumber(pick(raw, 'created_at', 'createdAt', 'ts', 'at')),
    originQuery: asString(pick(raw, 'origin_query', 'originQuery', 'query')),
    score: asNumber(pick(raw, 'score', 'relevance')),
    snippet: asString(pick(raw, 'snippet', 'excerpt', 'preview')),
  };
}

/**
 * Normalise a search or recall response.
 *
 * The response may carry an answer (forward search), hits (recall), both, or
 * neither — the tabs render whichever is present.
 */
export function normalizeQueryResult(raw: unknown, fallbackOffline = false): QueryResult {
  const answerRaw = pick(raw, 'answer', 'result');
  const hasAnswer = answerRaw !== undefined && answerRaw !== null;
  const hitsRaw = pick(raw, 'hits', 'results', 'corpus', 'units');
  const hits = asArray(hitsRaw).map(normalizeHit);
  const errorRaw = pick(raw, 'error', 'message', 'detail');
  const error = errorRaw === undefined || errorRaw === null ? null : asString(errorRaw);
  return {
    answer: hasAnswer ? normalizeAnswer(answerRaw) : null,
    hits,
    error,
    offline: asBoolean(pick(raw, 'offline', 'local_only', 'localOnly'), fallbackOffline),
  };
}

/** Normalise the runtime status. */
export function normalizeStatus(raw: unknown): Status {
  const source = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const offline = asBoolean(pick(source, 'offline', 'is_offline'), false);
  return {
    offline,
    busy: asBoolean(pick(source, 'busy', 'in_flight', 'running', 'working'), false),
    listening: asBoolean(pick(source, 'listening', 'mic_listening', 'micListening'), false),
    awake: asBoolean(pick(source, 'awake', 'wake'), false),
    units: asNumber(pick(source, 'units', 'unit_count', 'corpus_size', 'unitCount')),
    state: asString(pick(source, 'state', 'status', 'mode'), 'idle'),
    extra: source,
  };
}

/** Normalise the configuration payload. */
export function normalizeConfig(raw: unknown): AppConfig {
  const source = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const values = (pick(source, 'config', 'values', 'settings') as Record<string, unknown>) ?? source;
  return { values: values && typeof values === 'object' ? values : {}, raw };
}

/**
 * Normalise one heat-map cell.
 *
 * `label` and `count` are the two fields the server must supply; everything
 * else is derived, because the grid geometry is a rendering concern.
 */
function normalizeHeatCell(raw: unknown, index: number, total: number): HeatCell {
  const count = asNumber(pick(raw, 'count', 'value', 'total', 'n'));
  const intensity = asNumber(pick(raw, 'intensity', 'weight', 'level'), 0);
  const column = asNumber(pick(raw, 'column', 'col', 'x'), index);
  const row = asNumber(pick(raw, 'row', 'y'), 0);
  const label = asString(pick(raw, 'label', 'name', 'key', 'date', 'bucket'), `#${index + 1}`);
  return {
    label,
    column,
    row,
    intensity,
    count,
    title: `${label} — ${count}`,
  };
}

/**
 * Normalise the dashboard.
 *
 * The heat-map *shape* is not final, so the adapter accepts several shapes:
 *
 * - `timeline` as an array of buckets;
 * - `timeline` as an object keyed by bucket name;
 * - a plain array of `{date, count}` pairs.
 *
 * Intensity is normalised against the largest bucket in the set, so the grid
 * always uses the full colour range even when the server sends raw counts.
 */
export function normalizeDashboard(raw: unknown): Dashboard {
  const source = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const timelineRaw = pick(source, 'timeline', 'activity', 'buckets', 'series');
  const timelineCells = normalizeHeatSeries(timelineRaw);

  const calendarRaw = pick(source, 'calendar', 'heatmap', 'heat_map', 'calendar_heatmap');
  const calendarCells = normalizeHeatSeries(calendarRaw);

  const sourcesRaw = pick(source, 'sources', 'source_mix', 'kinds', 'by_source', 'mix');
  const sources = normalizeHeatGroups(sourcesRaw);

  const topics = asStringList(pick(source, 'topics', 'top_topics', 'keywords'));

  const empty =
    timelineCells.length === 0 && calendarCells.length === 0 && sources.length === 0 && topics.length === 0;

  return { timeline: timelineCells, sources, calendar: calendarCells, topics, empty, raw };
}

/** Turn any accepted heat-map series shape into a list of cells. */
function normalizeHeatSeries(raw: unknown): HeatCell[] {
  const entries: { value: unknown; key: string }[] = [];
  if (Array.isArray(raw)) {
    raw.forEach((value, index) => entries.push({ value, key: '' }));
  } else if (raw && typeof raw === 'object') {
    for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
      entries.push({ value, key });
    }
  }
  if (entries.length === 0) return [];

  const cells = entries.map((entry, index) => {
    const base = normalizeHeatCell(entry.value, index, entries.length);
    if (!entry.key) return base;
    return { ...base, label: base.label === `#${index + 1}` ? entry.key : base.label };
  });

  // Normalise intensity against the peak so the colour range is always used.
  const max = cells.reduce((acc, cell) => Math.max(acc, cell.intensity, cell.count), 0);
  if (max > 0) {
    return cells.map((cell) => ({
      ...cell,
      intensity: cell.intensity > 0 ? Math.min(1, cell.intensity) : Math.min(1, cell.count / max),
    }));
  }
  return cells;
}

/** Turn a source-mix payload into normalised groups. */
function normalizeHeatGroups(raw: unknown): HeatGroup[] {
  const entries: { value: unknown; key: string }[] = [];
  if (Array.isArray(raw)) {
    raw.forEach((value) => entries.push({ value, key: '' }));
  } else if (raw && typeof raw === 'object') {
    for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
      entries.push({ value, key });
    }
  }
  if (entries.length === 0) return [];

  const groups = entries.map((entry) => {
    if (typeof entry.value === 'number') {
      return { label: entry.key, count: entry.value, intensity: 0 };
    }
    const label = asString(pick(entry.value, 'label', 'name', 'kind', 'source', 'key'), entry.key);
    const count = asNumber(pick(entry.value, 'count', 'value', 'total', 'n'));
    return { label, count, intensity: 0 };
  });

  const max = groups.reduce((acc, group) => Math.max(acc, group.count), 0);
  if (max > 0) {
    return groups.map((group) => ({ ...group, intensity: group.count / max }));
  }
  return groups;
}

/** Normalise a pipeline run result. */
export function normalizePipelineResult(raw: unknown): PipelineRunResult {
  const source = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const details = asArray(pick(source, 'details', 'outcomes', 'lines', 'log')).map((entry) =>
    asString(pick(entry, 'text', 'line', 'message', 'detail') ?? (typeof entry === 'string' ? entry : '')),
  );
  const report = pick(source, 'report', 'summary') as Record<string, unknown> | undefined;
  const inserted = asNumber(
    pick(source, 'inserted', 'units_inserted', 'inserted_units') ??
      (report ? pick(report, 'inserted', 'units_inserted') : undefined),
  );
  const duplicates = asNumber(
    pick(source, 'duplicates', 'units_duplicate', 'duplicate_units') ??
      (report ? pick(report, 'duplicates', 'units_duplicate') : undefined),
  );
  return {
    running: asBoolean(pick(source, 'running', 'in_progress', 'started'), false),
    inserted,
    duplicates,
    queries: asNumber(pick(source, 'queries', 'query_count', 'count')),
    details: details.filter((line) => line.length > 0),
    raw,
  };
}
