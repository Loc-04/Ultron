/**
 * A tiny element builder.
 *
 * The rule this file exists to enforce: **no code path may put server data
 * into `innerHTML` or `insertAdjacentHTML`.** Every value that came from a
 * web page, a search engine or the corpus goes through `text()`, which sets
 * `textContent` and therefore renders markup as characters. Searching the
 * source for `innerHTML` should return nothing but the doc comment above.
 *
 * The API is deliberately shaped like hyperscript so a view reads as a
 * tree rather than as a sequence of mutations.
 */

export type Child = Node | string | number | null | undefined | false;

export interface Props {
  /** Sets `textContent` — never parsed as markup. */
  text?: string;
  /** Plain classes, space-separated. */
  class?: string;
  id?: string;
  /** Adds a `data-*` attribute (used by the browser tests). */
  data?: Record<string, string>;
  /** Adds attributes; a `null` value skips the attribute. */
  attrs?: Record<string, string | number | boolean | null | undefined>;
  /** Event handlers. */
  on?: Partial<Record<'click' | 'submit' | 'input' | 'change' | 'keydown' | 'focus', EventListener>>;
  style?: Partial<Record<string, string>>;
}

/** Create an element with the given props and children. */
export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props: Props = {},
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);

  if (props.text !== undefined) element.textContent = props.text;
  if (props.class) element.className = props.class;
  if (props.id) element.id = props.id;

  for (const [name, value] of Object.entries(props.attrs ?? {})) {
    if (value === null || value === undefined || value === false) continue;
    element.setAttribute(name, String(value));
  }

  for (const [name, value] of Object.entries(props.data ?? {})) {
    element.dataset[name] = value;
  }

  for (const [name, value] of Object.entries(props.style ?? {})) {
    if (value === undefined) continue;
    element.style.setProperty(name, value);
  }

  for (const [name, listener] of Object.entries(props.on ?? {})) {
    element.addEventListener(name, listener as EventListener);
  }

  for (const child of children) {
    if (child === null || child === undefined || child === false) continue;
    element.append(typeof child === 'string' || typeof child === 'number' ? String(child) : child);
  }

  return element;
}

/** Replace the children of a container in one operation. */
export function mount(target: HTMLElement, ...children: Child[]): void {
  target.replaceChildren();
  for (const child of children) {
    if (child === null || child === undefined || child === false) continue;
    target.append(typeof child === 'string' || typeof child === 'number' ? String(child) : child);
  }
}

/**
 * A link that is safe to click.
 *
 * Only `http` and `https` reach the `href`; anything else (a `javascript:`
 * URL from a scraped page, a `data:` URL) renders as plain text instead. The
 * `rel` closes the tab-nabbing hole, because a search result is by
 * definition a page we do not control.
 */
export function safeLink(url: string, ...children: Child[]): HTMLElement {
  let parsed: URL | null = null;
  try {
    parsed = new URL(url, location.origin);
  } catch {
    parsed = null;
  }
  const isWeb = parsed !== null && (parsed.protocol === 'http:' || parsed.protocol === 'https:');
  if (!isWeb || parsed === null) return h('span', { class: 'unsafe-link' }, ...children);

  return h(
    'a',
    {
      attrs: { href: parsed.toString(), rel: 'noopener noreferrer', target: '_blank' },
    },
    ...children,
  ) as unknown as HTMLElement;
}

/** A readable host name for a URL, or the raw string when it does not parse. */
export function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

/** Format a millisecond duration the way a person reads it. */
export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '—';
  if (ms < 1_000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${(ms / 1_000).toFixed(ms < 10_000 ? 2 : 1)} s`;
  const minutes = Math.floor(ms / 60_000);
  const seconds = Math.round((ms % 60_000) / 1_000);
  return `${minutes}m ${seconds}s`;
}
