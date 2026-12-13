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
  EngineDateCell,
  EngineDateState,
  Evidence,
  EvidenceComparison,
  EvidenceRelation,
  HeatCell,
  HeatGroup,
  HourWeekdayCell,
  Page,
  PipelineRun,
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
 * Map a server relation name onto the closed set the UI understands.
 *
 * An unknown value becomes `unknown` rather than throwing: a newer server
 * must not break an older bundled client.
 */
function normalizeRelation(raw: unknown): EvidenceRelation {
  const name = asString(raw).trim().toLowerCase();
  switch (name) {
    case 'agree':
    case 'numeric_difference':
    case 'negation_difference':
    case 'time_context_difference':
    case 'not_comparable':
      return name;
    default:
      return 'unknown';
  }
}

/** Normalise one evidence item. */
export function normalizeEvidence(raw: unknown): Evidence {
  return {
    id: asString(pick(raw, 'id', 'anchor', 'key'), ''),
    url: asString(pick(raw, 'url', 'link')),
    title: asString(pick(raw, 'title', 'name'), '(untitled)'),
    source: asString(pick(raw, 'source', 'engine'), 'unknown'),
    excerpt: asString(pick(raw, 'excerpt', 'snippet', 'text', 'sentence')),
    start: asNumber(pick(raw, 'start', 'offset_start')),
    end: asNumber(pick(raw, 'end', 'offset_end')),
    score: asNumber(pick(raw, 'score', 'relevance')),
  };
}

/** Normalise one comparison between two evidence items. */
export function normalizeComparison(raw: unknown): EvidenceComparison {
  const left = pick(raw, 'left_value', 'leftValue');
  const right = pick(raw, 'right_value', 'rightValue');
  return {
    leftId: asString(pick(raw, 'left_id', 'leftId')),
    rightId: asString(pick(raw, 'right_id', 'rightId')),
    leftUrl: asString(pick(raw, 'left_url', 'leftUrl')),
    rightUrl: asString(pick(raw, 'right_url', 'rightUrl')),
    relation: normalizeRelation(pick(raw, 'relation', 'kind', 'type')),
    note: asString(pick(raw, 'note', 'detail', 'summary')),
    leftValue: left === undefined || left === null ? null : asNumber(left),
    rightValue: right === undefined || right === null ? null : asNumber(right),
    unit: pick(raw, 'unit') === undefined || pick(raw, 'unit') === null ? null : asString(pick(raw, 'unit')),
    timeContext:
      pick(raw, 'time_context', 'timeContext') === undefined || pick(raw, 'time_context', 'timeContext') === null
        ? null
        : asString(pick(raw, 'time_context', 'timeContext')),
  };
}

/**
 * Normalise an answer.
 *
 * The real `SearchResponse` puts the answer **text** under `answer` and every
 * supporting field (`citations`, `evidence`, `comparisons`, …) as a *sibling*
 * of it. A nested shape (`{answer: {text, citations}}`) is also accepted, so
 * the adapter reads both rather than assuming one.
 */
export function normalizeAnswer(raw: unknown): Answer {
  const source = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const nested = pick(source, 'result', 'data');
  const envelope =
    nested && typeof nested === 'object' ? (nested as Record<string, unknown>) : source;
  const answerField = envelope['answer'];
  // Nested answer fields take precedence, but retain envelope metadata such
  // as engine outcomes when it lives beside the answer rather than inside it.
  const container = answerField && typeof answerField === 'object'
    ? { ...envelope, ...(answerField as Record<string, unknown>) }
    : envelope;
  const text =
    typeof answerField === 'string' ? answerField : asString(pick(container, 'text', 'content', 'summary'));

  const citations = asArray(pick(container, 'citations', 'sources', 'references')).map(normalizeCitation);
  const pages = asArray(pick(container, 'pages', 'documents')).map(normalizePage);
  const evidence = asArray(pick(container, 'evidence', 'quotes')).map(normalizeEvidence);
  const comparisons = asArray(pick(container, 'comparisons', 'conflicts', 'differences')).map(
    normalizeComparison,
  );
  return {
    text,
    citations,
    enginesUsed: asStringList(pick(container, 'engines_used', 'enginesUsed', 'engines')),
    enginesFailed: asStringList(pick(container, 'engines_failed', 'enginesFailed')),
    elapsedMs: asNumber(pick(container, 'elapsed_ms', 'elapsedMs', 'duration_ms', 'took_ms')),
    pages,
    evidence,
    comparisons,
    subQueries: asStringList(pick(container, 'sub_queries', 'subQueries')),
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
  // The real search response carries an *answer string* at `answer`, so a
  // bare string is not an error shape and must not be dropped.
  const envelope = pick(raw, 'result', 'data') ?? raw;
  const answerRaw = pick(envelope, 'answer', 'text', 'content', 'summary');
  const hasAnswer = answerRaw !== undefined && answerRaw !== null;
  const hitsRaw = pick(envelope, 'hits', 'results', 'corpus', 'units');
  const hits = asArray(hitsRaw).map(normalizeHit);
  const errorRaw = pick(envelope, 'error', 'detail');
  const error = errorRaw === undefined || errorRaw === null ? null : asString(errorRaw);
  return {
    answer: hasAnswer ? normalizeAnswer(raw) : null,
    hits,
    error,
    offline: asBoolean(pick(envelope, 'offline', 'local_only', 'localOnly') ?? pick(raw, 'offline'), fallbackOffline),
  };
}

/** Normalise the runtime status. */
export function normalizeStatus(raw: unknown): Status {
  const source = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const offline = asBoolean(pick(source, 'offline', 'is_offline'), false);
  // `/api/status` reports `running_jobs`, not a unit count. Absent is
  // `null`, not `0`: an unmeasured corpus size must not read as empty.
  const unitsRaw = pick(source, 'units', 'unit_count', 'corpus_size', 'unitCount');
  const running = pick(source, 'running_jobs', 'running', 'in_flight', 'working');
  return {
    offline,
    busy: asBoolean(running !== undefined ? running : pick(source, 'busy'), false) ||
      (typeof running === 'number' && running > 0),
    listening: asBoolean(pick(source, 'listening', 'mic_listening', 'micListening'), false),
    awake: asBoolean(pick(source, 'awake', 'wake'), false),
    units: unitsRaw === undefined || unitsRaw === null ? null : asNumber(unitsRaw),
    state: asString(pick(source, 'state', 'status', 'mode'), ''),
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
function normalizeHeatCell(raw: unknown, index: number, _total: number): HeatCell {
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
 * The server sends a *read model*, not a chart: totals, a quality block,
 * two dense heat maps and two breakdowns. The adapter reshapes those into
 * drawing primitives (`HeatCell` / `HeatGroup`) so no view has to know
 * about row-major indexing, but it never invents a number — an absent
 * measurement stays absent (`state: 'unknown'`) rather than becoming zero.
 *
 * Accepted aliases are kept for the pre-P6 payload (`timeline`, `sources`,
 * `calendar`), because a stale browser may still be holding an old bundle.
 */
export function normalizeDashboard(raw: unknown): Dashboard {
  const source = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const totalsRaw = pick(source, 'totals', 'counts') ?? {};
  const totals = {
    units: asNumber(pick(totalsRaw, 'units', 'unit_count')),
    queries: asNumber(pick(totalsRaw, 'queries', 'query_count')),
    rawCaptures: asNumber(pick(totalsRaw, 'raw_captures', 'raw')),
    evidence: asNumber(pick(totalsRaw, 'evidence', 'entities')),
  };

  const qualityRaw = pick(source, 'quality') ?? {};
  const coverage = asNumber(pick(qualityRaw, 'coverage'));
  const quality = {
    score: asNumber(pick(qualityRaw, 'score')),
    coverage: coverage > 1 ? coverage / 100 : coverage,
    unitsTotal: asNumber(pick(qualityRaw, 'units_total')),
    unitsTraced: asNumber(pick(qualityRaw, 'units_traced')),
    unitsDated: asNumber(pick(qualityRaw, 'units_dated')),
    unitsUndated: asNumber(pick(qualityRaw, 'units_undated')),
  };

  const heatmaps = pick(source, 'heatmaps') ?? {};
  const hourRaw = pick(heatmaps, 'hour_weekday', 'hourWeekday') ?? {};
  const hourCells = normalizeHourWeekday(hourRaw);
  const engineRaw = pick(heatmaps, 'engine_date', 'engineDate') ?? {};
  const engineCells = normalizeEngineDate(engineRaw);

  const breakdown = pick(source, 'breakdown') ?? {};
  const kinds = normalizeHeatGroups(pick(breakdown, 'by_kind', 'byKind', 'kinds') ?? pick(source, 'sources'));
  const sources = normalizeHeatGroups(
    pick(breakdown, 'by_source', 'bySource', 'sources') ?? pick(source, 'source_mix', 'sources'),
  );

  const pipelineRaw = pick(source, 'pipeline') ?? {};
  const runs = asArray(pick(pipelineRaw, 'runs')).map(normalizeRun);
  const untraced = asArray(pick(pipelineRaw, 'untraced_unit_ids', 'untracedUnitIds'))
    .map((entry) => asNumber(entry))
    .filter((id) => id > 0);

  const timelineCells = normalizeHeatSeries(pick(source, 'timeline', 'activity', 'series'));
  const calendarCells = normalizeHeatSeries(pick(source, 'calendar'));
  const topics = asStringList(pick(source, 'topics', 'top_topics', 'keywords'));

  const empty =
    totals.units === 0 &&
    totals.queries === 0 &&
    totals.rawCaptures === 0 &&
    totals.evidence === 0 &&
    hourCells.length === 0 &&
    engineCells.length === 0 &&
    kinds.length === 0 &&
    sources.length === 0 &&
    runs.length === 0;

  return {
    generatedAt: asNumber(pick(source, 'generated_at', 'generatedAt')),
    timezone: asString(pick(source, 'timezone'), 'UTC'),
    totals,
    quality,
    hourWeekday: hourCells,
    engineDate: engineCells,
    kinds,
    sources,
    runs,
    untraced,
    timeline: timelineCells,
    calendar: calendarCells,
    topics,
    empty,
    raw,
  };
}

/**
 * Turn the dense 7 × 24 count grid into cells.
 *
 * The server sends the grid row-major by weekday then hour, with
 * `weekday_order` and `hour_labels` alongside. Reading the labels from the
 * payload rather than hard-coding them means a server that changes its
 * week start does not silently mislabel every row.
 */
function normalizeHourWeekday(raw: unknown): HourWeekdayCell[] {
  const source = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const counts = asArray(pick(source, 'cells'));
  if (counts.length === 0) return [];

  const weekdayOrder = asStringList(pick(source, 'weekday_order', 'weekdayOrder'));
  const hourLabels = asStringList(pick(source, 'hour_labels', 'hourLabels'));
  const max = asNumber(
    pick(source, 'max'),
    counts.reduce<number>((acc, value) => Math.max(acc, asNumber(value)), 0),
  );

  return counts.map((value, index) => {
    const weekday = Math.floor(index / 24);
    const hour = index % 24;
    const count = asNumber(value);
    const dayLabel = weekdayOrder[weekday] ?? ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'][weekday] ?? `#${weekday}`;
    const hourLabel = hourLabels[hour] ?? `${hour.toString().padStart(2, '0')}`;
    return {
      label: dayLabel,
      column: hour,
      row: weekday,
      count,
      intensity: max > 0 ? count / max : 0,
      title: `${dayLabel} ${hourLabel}:00 — ${count}`,
    };
  });
}

/**
 * Turn the engine × date cells into a strip.
 *
 * `state` matters as much as the count: `unknown` means the engine never
 * reported a date for that day, which is a *missing measurement*, not a
 * day with no activity. The view draws the two differently.
 */
function normalizeEngineDate(raw: unknown): EngineDateCell[] {
  const source = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const cells = asArray(pick(source, 'cells'));
  const max = asNumber(
    pick(source, 'max'),
    cells.reduce<number>((acc, cell) => Math.max(acc, asNumber(pick(cell, 'count'))), 0),
  );

  const mapped: EngineDateCell[] = cells.map((entry, index) => {
    const count = asNumber(pick(entry, 'count'));
    const days = asNumber(pick(entry, 'day'));
    const stateName = asString(pick(entry, 'state'), 'counted');
    const state: EngineDateState =
      stateName === 'unknown' || stateName === 'zero' || stateName === 'counted' ? stateName : 'counted';
    return {
      day: days,
      label: formatDay(days),
      state,
      count,
      intensity: state === 'unknown' ? 0 : max > 0 ? count / max : 0,
      title:
        state === 'unknown'
          ? `${formatDay(days)} — no date reported`
          : `${formatDay(days)} — ${count}`,
      column: index,
    };
  });

  return mapped;
}

/** One pipeline run, as the dashboard lists it. */
function normalizeRun(raw: unknown): PipelineRun {
  return {
    runId: asNumber(pick(raw, 'run_id', 'runId')),
    status: asString(pick(raw, 'status'), 'unknown'),
    unitsSeen: asNumber(pick(raw, 'units_seen', 'unitsSeen')),
    unitsAdded: asNumber(pick(raw, 'units_added', 'unitsAdded')),
    rawCaptured: asNumber(pick(raw, 'raw_captured', 'rawCaptured')),
    evidenceCreated: asNumber(pick(raw, 'evidence_created', 'evidenceCreated')),
    quality: asNumber(pick(raw, 'quality')),
    error: asString(pick(raw, 'error')),
  };
}

/** A UTC day number as `YYYY-MM-DD`. */
function formatDay(day: number): string {
  if (!Number.isFinite(day) || day <= 0) return '—';
  const date = new Date(day * 1_000);
  if (Number.isNaN(date.getTime())) return '—';
  return date.toISOString().slice(0, 10);
}

/** Turn any accepted heat-map series shape into a list of cells. */
function normalizeHeatSeries(raw: unknown): HeatCell[] {
  const entries: { value: unknown; key: string }[] = [];
  if (Array.isArray(raw)) {
    raw.forEach((value) => entries.push({ value, key: '' }));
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
