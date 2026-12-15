// Zero-dependency Web Component TEA Host + Keyed Light/Shadow-DOM & SVG Reconciler.
// Decoupled from Roc business logic: Roc modules return pure VNode<Msg>, Cmd, and Sub values.

const SVG_NS = "http://www.w3.org/2000/svg";
const MATH_NS = "http://www.w3.org/1998/Math/MathML";
type XmlNs = "" | "svg" | "math";
const LISTENER_SLOT = Symbol("rocEventListeners");
const KEY_SLOT = Symbol("rocNodeKey");
const MOUNT_ID_SLOT = Symbol("rocMountId");

export type AttrEntry = { readonly name: string; readonly value: string };
export type PropEntry = { readonly name: string; readonly value: unknown };
export type StyleEntry = { readonly name: string; readonly value: string };
export type EventEntry<Msg> = {
  readonly name: string;
  readonly key?: string;
  readonly prevent_default?: boolean;
  readonly msg?: Msg;
  readonly handler?: (ev: Event) => Msg | null | undefined;
};

export type VElementData<Msg> = {
  readonly tag: string;
  readonly key?: string;
  readonly attrs: readonly AttrEntry[];
  readonly props?: readonly PropEntry[];
  readonly styles?: readonly StyleEntry[];
  readonly events?: readonly EventEntry<Msg>[];
  readonly children: readonly VNode<Msg>[];
};

export type VMountData = {
  readonly id: string;
  readonly tag: string;
  readonly attrs: readonly AttrEntry[];
  readonly styles?: readonly StyleEntry[];
};

export type VNode<Msg = unknown> =
  | { readonly tag: "Text"; readonly val: string }
  | { readonly tag: "Element"; readonly val: VElementData<Msg> }
  | { readonly tag: "Mount"; readonly val: VMountData };

export type RocSub =
  | { readonly tag: "Ws"; readonly val: { readonly id: string; readonly url: string; readonly binary: boolean } }
  | { readonly tag: "Interval"; readonly val: { readonly id: string; readonly ms: number } }
  | { readonly tag: "Sse"; readonly val: { readonly id: string; readonly url: string } }
  | { readonly tag: "WindowEvent"; readonly val: { readonly id: string; readonly name: string } };

export type RocCmd<Msg = unknown> =
  | { readonly tag: "DispatchEvent"; readonly val: { readonly name: string; readonly detail_json: string; readonly bubbles: boolean } }
  | { readonly tag: "WsSend"; readonly val: { readonly id: string; readonly payload: string } }
  | { readonly tag: "StorageSet"; readonly val: { readonly key: string; readonly value: string } }
  | { readonly tag: "StorageGet"; readonly val: { readonly id: string; readonly key: string } }
  | { readonly tag: "ClipboardWrite"; readonly val: string }
  | { readonly tag: "FetchText"; readonly val: { readonly id: string; readonly url: string } }
  | { readonly tag: "Effect"; readonly val: (dispatch: (msg: Msg) => void) => void }
  | { readonly tag: "Debounce"; readonly val: { readonly id: string; readonly ms: number; readonly msg: Msg } }
  | { readonly tag: "Delay"; readonly val: { readonly ms: number; readonly msg: Msg } };

export type SharedStylesheet = CSSStyleSheet | string;

type RocForgeGlobal = typeof globalThis & {
  __rocForgeSheets?: Map<string, SharedStylesheet>;
};

function getSheetRegistry(): Map<string, SharedStylesheet> {
  const g = globalThis as RocForgeGlobal;
  g.__rocForgeSheets ??= new Map<string, SharedStylesheet>();
  return g.__rocForgeSheets;
}

export function registerSharedStylesheet(
  name: string,
  cssOrSheet: SharedStylesheet,
): SharedStylesheet {
  const registry = getSheetRegistry();
  let entry: SharedStylesheet = cssOrSheet;
  if (typeof cssOrSheet === "string" && typeof CSSStyleSheet !== "undefined") {
    try {
      const sheet = new CSSStyleSheet();
      if (typeof sheet.replaceSync === "function") {
        sheet.replaceSync(cssOrSheet);
        entry = sheet;
      }
    } catch {
      entry = cssOrSheet;
    }
  }
  registry.set(name, entry);
  return entry;
}

export function getSharedStylesheet(name: string): SharedStylesheet | undefined {
  return getSheetRegistry().get(name);
}

function isStylesheetUrl(spec: string): boolean {
  return (
    spec.startsWith("/") ||
    spec.startsWith("./") ||
    spec.startsWith("../") ||
    spec.startsWith("http")
  );
}

export type RocComponentProgram<Model, Msg> = {
  readonly dom: "light" | "shadow";
  readonly mount: "first-child" | "self";
  readonly stylesheets?: readonly string[];
  readonly init: (attrs: readonly AttrEntry[]) => readonly [Model, readonly RocCmd<Msg>[]];
  readonly update: (model: Model, msg: Msg) => readonly [Model, readonly RocCmd<Msg>[]];
  readonly subscriptions?: (model: Model) => readonly RocSub[];
  readonly view: (model: Model) => VNode<Msg>;
};

type ListenerGroup<Msg> = {
  entries: EventEntry<Msg>[];
  fn: (ev: Event) => void;
};

type ManagedNode<Msg> = Node & {
  [LISTENER_SLOT]?: Map<string, ListenerGroup<Msg>>;
  [KEY_SLOT]?: string;
  [MOUNT_ID_SLOT]?: string;
};

type MountLifecycle = {
  mounted: [string, Element][];
  unmounted: string[];
};

function collectUnmountIds<Msg>(node: ManagedNode<Msg>, out: string[]): void {
  const id = node[MOUNT_ID_SLOT];
  if (id) out.push(id);
  const kids = node.childNodes;
  for (let i = 0; i < kids.length; i++) {
    collectUnmountIds(kids[i] as ManagedNode<Msg>, out);
  }
}

function vnodeKey<Msg>(v: VNode<Msg>): string | undefined {
  if (v.tag === "Element") return v.val.key;
  if (v.tag === "Mount") return `__mount:${v.val.id}`;
  return undefined;
}

function createDomNode<Msg>(
  vnode: VNode<Msg>,
  ns: XmlNs,
  dispatch: (msg: Msg) => void,
  lifecycle?: MountLifecycle,
): ManagedNode<Msg> {
  if (vnode.tag === "Text") {
    return document.createTextNode(vnode.val);
  }
  if (vnode.tag === "Mount") {
    const m = vnode.val;
    const el: ManagedNode<Msg> = document.createElement(m.tag);
    el[KEY_SLOT] = `__mount:${m.id}`;
    el[MOUNT_ID_SLOT] = m.id;
    const baseAttrs: AttrEntry[] = [
      ...m.attrs,
      { name: "data-roc-mount", value: m.id },
      { name: "data-ignore", value: "" },
      { name: "data-ignore-morph", value: "" },
    ];
    applyAttrs(el as Element, [], baseAttrs, false);
    applyStyles(el as HTMLElement, [], m.styles ?? []);
    lifecycle?.mounted.push([m.id, el as Element]);
    return el;
  }
  const elData = vnode.val;
  const activeNs: XmlNs =
    elData.tag === "svg"
      ? "svg"
      : elData.tag === "math"
        ? "math"
        : elData.tag === "foreignObject"
          ? ""
          : ns;
  const el: ManagedNode<Msg> =
    activeNs === "svg"
      ? document.createElementNS(SVG_NS, elData.tag)
      : activeNs === "math"
        ? document.createElementNS(MATH_NS, elData.tag)
        : document.createElement(elData.tag);

  if (elData.key) el[KEY_SLOT] = elData.key;
  applyAttrs(el as Element, [], elData.attrs, activeNs !== "");
  applyProps(el as Element, [], elData.props ?? []);
  applyStyles(el as HTMLElement, [], elData.styles ?? []);
  applyEvents(el, elData.events ?? [], dispatch);

  for (let i = 0; i < elData.children.length; i++) {
    el.appendChild(createDomNode(elData.children[i]!, activeNs, dispatch, lifecycle));
  }
  return el;
}

function applyAttrs(
  el: Element,
  prev: readonly AttrEntry[],
  next: readonly AttrEntry[],
  isSvg: boolean,
): void {
  const nextMap = new Map<string, string>();
  for (let i = 0; i < next.length; i++) {
    nextMap.set(next[i]!.name, next[i]!.value);
  }
  for (let i = 0; i < prev.length; i++) {
    const name = prev[i]!.name;
    if (!nextMap.has(name)) {
      if (!isSvg && (name === "hidden" || name === "disabled" || name === "checked")) {
        (el as unknown as Record<string, unknown>)[name] = false;
      }
      el.removeAttribute(name);
    }
  }
  for (let i = 0; i < next.length; i++) {
    const { name, value } = next[i]!;
    if (!isSvg && (name === "hidden" || name === "disabled" || name === "checked")) {
      const boolVal = value === "" || value === "true" || value === name;
      (el as unknown as Record<string, unknown>)[name] = boolVal;
      if (boolVal) el.setAttribute(name, "");
      else el.removeAttribute(name);
    } else if (!isSvg && name === "value" && "value" in el) {
      if ((el as HTMLInputElement).value !== value) (el as HTMLInputElement).value = value;
    } else if (el.getAttribute(name) !== value) {
      el.setAttribute(name, value);
    }
  }
}

function applyProps(
  el: Element,
  prev: readonly PropEntry[],
  next: readonly PropEntry[],
): void {
  if (prev.length === 0 && next.length === 0) return;
  const target = el as unknown as Record<string, unknown>;
  const nextNames = new Set(next.map((p) => p.name));
  for (let i = 0; i < prev.length; i++) {
    const p = prev[i]!;
    if (!nextNames.has(p.name)) {
      target[p.name] = typeof p.value === "boolean" ? false : undefined;
    }
  }
  for (let i = 0; i < next.length; i++) {
    const { name, value } = next[i]!;
    if (!Object.is(target[name], value)) {
      target[name] = value;
    }
  }
}

function applyStyles(
  el: HTMLElement,
  prev: readonly StyleEntry[],
  next: readonly StyleEntry[],
): void {
  if (!el.style) return;
  const nextNames = new Set(next.map((s) => s.name));
  for (let i = 0; i < prev.length; i++) {
    if (!nextNames.has(prev[i]!.name)) el.style.removeProperty(prev[i]!.name);
  }
  for (let i = 0; i < next.length; i++) {
    el.style.setProperty(next[i]!.name, next[i]!.value);
  }
}

function applyEvents<Msg>(
  el: ManagedNode<Msg>,
  nextEvents: readonly EventEntry<Msg>[],
  dispatch: (msg: Msg) => void,
): void {
  const store = el[LISTENER_SLOT] ?? new Map<string, ListenerGroup<Msg>>();
  const grouped = new Map<string, EventEntry<Msg>[]>();
  for (let i = 0; i < nextEvents.length; i++) {
    const entry = nextEvents[i]!;
    const bucket = grouped.get(entry.name);
    if (bucket) bucket.push(entry);
    else grouped.set(entry.name, [entry]);
  }
  for (const [name, entries] of grouped.entries()) {
    const existing = store.get(name);
    if (existing) {
      existing.entries = entries;
    } else {
      const group: ListenerGroup<Msg> = {
        entries,
        fn: (ev: Event) => {
          for (let j = 0; j < group.entries.length; j++) {
            const cur = group.entries[j]!;
            if (cur.key && (ev as KeyboardEvent).key !== cur.key) continue;
            if (cur.prevent_default) ev.preventDefault();
            if (cur.handler) {
              const m = cur.handler(ev);
              if (m != null) dispatch(m);
            } else if (cur.msg !== undefined) {
              dispatch(cur.msg);
            }
          }
        },
      };
      store.set(name, group);
      el.addEventListener(name, group.fn);
    }
  }
  for (const [name, group] of store.entries()) {
    if (!grouped.has(name)) {
      el.removeEventListener(name, group.fn);
      store.delete(name);
    }
  }
  if (store.size > 0) el[LISTENER_SLOT] = store;
}

export function patchNode<Msg>(
  parent: Node,
  domNode: ManagedNode<Msg> | null,
  prev: VNode<Msg> | null,
  next: VNode<Msg>,
  ns: XmlNs | boolean,
  dispatch: (msg: Msg) => void,
  lifecycle?: MountLifecycle,
): ManagedNode<Msg> {
  const normNs: XmlNs = ns === true ? "svg" : ns === false ? "" : ns;
  if (!domNode || !prev) {
    const created = createDomNode(next, normNs, dispatch, lifecycle);
    parent.appendChild(created);
    return created;
  }

  if (prev.tag !== next.tag) {
    if (lifecycle) collectUnmountIds(domNode, lifecycle.unmounted);
    const created = createDomNode(next, normNs, dispatch, lifecycle);
    parent.replaceChild(created, domNode);
    return created;
  }

  if (next.tag === "Text" && prev.tag === "Text") {
    if (prev.val !== next.val) domNode.textContent = next.val;
    return domNode;
  }

  if (next.tag === "Mount" && prev.tag === "Mount") {
    if (prev.val.id !== next.val.id || prev.val.tag !== next.val.tag) {
      if (lifecycle) collectUnmountIds(domNode, lifecycle.unmounted);
      const created = createDomNode(next, normNs, dispatch, lifecycle);
      parent.replaceChild(created, domNode);
      return created;
    }
    const prevAttrs: AttrEntry[] = [
      ...prev.val.attrs,
      { name: "data-roc-mount", value: prev.val.id },
      { name: "data-ignore", value: "" },
      { name: "data-ignore-morph", value: "" },
    ];
    const nextAttrs: AttrEntry[] = [
      ...next.val.attrs,
      { name: "data-roc-mount", value: next.val.id },
      { name: "data-ignore", value: "" },
      { name: "data-ignore-morph", value: "" },
    ];
    applyAttrs(domNode as Element, prevAttrs, nextAttrs, false);
    applyStyles(domNode as HTMLElement, prev.val.styles ?? [], next.val.styles ?? []);
    return domNode;
  }

  const pEl = (prev as { readonly tag: "Element"; readonly val: VElementData<Msg> }).val;
  const nEl = (next as { readonly tag: "Element"; readonly val: VElementData<Msg> }).val;

  if (pEl.tag !== nEl.tag || pEl.key !== nEl.key) {
    if (lifecycle) collectUnmountIds(domNode, lifecycle.unmounted);
    const created = createDomNode(next, normNs, dispatch, lifecycle);
    parent.replaceChild(created, domNode);
    return created;
  }

  const activeNs: XmlNs =
    nEl.tag === "svg"
      ? "svg"
      : nEl.tag === "math"
        ? "math"
        : nEl.tag === "foreignObject"
          ? ""
          : normNs;
  applyAttrs(domNode as Element, pEl.attrs, nEl.attrs, activeNs !== "");
  applyProps(domNode as Element, pEl.props ?? [], nEl.props ?? []);
  applyStyles(domNode as HTMLElement, pEl.styles ?? [], nEl.styles ?? []);
  applyEvents(domNode, nEl.events ?? [], dispatch);
  patchChildren(domNode, pEl.children, nEl.children, activeNs, dispatch, lifecycle);
  return domNode;
}

function patchChildren<Msg>(
  parent: ManagedNode<Msg>,
  prevKids: readonly VNode<Msg>[],
  nextKids: readonly VNode<Msg>[],
  ns: XmlNs,
  dispatch: (msg: Msg) => void,
  lifecycle?: MountLifecycle,
): void {
  const hasKeys = nextKids.some((k) => Boolean(vnodeKey(k)));
  if (!hasKeys) {
    const common = Math.min(prevKids.length, nextKids.length);
    for (let i = 0; i < common; i++) {
      patchNode(
        parent,
        parent.childNodes[i] as ManagedNode<Msg>,
        prevKids[i]!,
        nextKids[i]!,
        ns,
        dispatch,
        lifecycle,
      );
    }
    for (let i = prevKids.length; i < nextKids.length; i++) {
      parent.appendChild(createDomNode(nextKids[i]!, ns, dispatch, lifecycle));
    }
    while (parent.childNodes.length > nextKids.length) {
      const removed = parent.lastChild as ManagedNode<Msg>;
      if (lifecycle) collectUnmountIds(removed, lifecycle.unmounted);
      parent.removeChild(removed);
    }
    return;
  }

  // Keyed reconciliation: preserves DOM identity, CSS transitions, Mount slots, and focus.
  const prevByKey = new Map<string, { node: ManagedNode<Msg>; vnode: VNode<Msg> }>();
  for (let i = 0; i < prevKids.length; i++) {
    const pv = prevKids[i]!;
    const key = vnodeKey(pv);
    const dom = parent.childNodes[i] as ManagedNode<Msg> | undefined;
    if (key && dom) {
      prevByKey.set(key, { node: dom, vnode: pv });
    }
  }

  const used = new Set<ManagedNode<Msg>>();
  const ordered: ManagedNode<Msg>[] = [];
  for (let i = 0; i < nextKids.length; i++) {
    const nv = nextKids[i]!;
    const key = vnodeKey(nv);
    const matched = key ? prevByKey.get(key) : undefined;
    if (matched) {
      used.add(matched.node);
      const patched = patchNode(parent, matched.node, matched.vnode, nv, ns, dispatch, lifecycle);
      ordered.push(patched);
    } else {
      ordered.push(createDomNode(nv, ns, dispatch, lifecycle));
    }
  }

  for (let i = parent.childNodes.length - 1; i >= 0; i--) {
    const child = parent.childNodes[i] as ManagedNode<Msg>;
    if (!used.has(child)) {
      if (lifecycle) collectUnmountIds(child, lifecycle.unmounted);
      parent.removeChild(child);
    }
  }

  for (let i = 0; i < ordered.length; i++) {
    const target = ordered[i]!;
    const current = parent.childNodes[i] ?? null;
    if (current !== target) {
      parent.insertBefore(target, current);
    }
  }
}

const BaseHTMLElement: typeof HTMLElement =
  typeof HTMLElement !== "undefined"
    ? HTMLElement
    : (class {} as unknown as typeof HTMLElement);

export abstract class RocElement<Model, Msg> extends BaseHTMLElement {
  protected abstract readonly rocConfig: RocComponentProgram<Model, Msg>;

  #mountEl: Element | ShadowRoot | null = null;
  #model: Model | null = null;
  #prevVNode: VNode<Msg> | null = null;
  #rootDom: ManagedNode<Msg> | null = null;
  #styleLinks: Element[] = [];
  #wsSubs = new Map<string, { url: string; ws: WebSocket }>();
  #sseSubs = new Map<string, { url: string; es: EventSource }>();
  #winEventSubs = new Map<string, { name: string; fn: (ev: Event) => void }>();
  #intervalSubs = new Map<string, { ms: number; timer: ReturnType<typeof setInterval> }>();
  #debounceTimers = new Map<string, ReturnType<typeof setTimeout>>();
  #delayTimers = new Set<ReturnType<typeof setTimeout>>();
  #activeMounts = new Set<string>();
  #renderScheduled = false;

  connectedCallback(): void {
    if (this.#model !== null) return;
    const cfg = this.rocConfig;
    if (cfg.dom === "shadow") {
      const root = this.shadowRoot ?? this.attachShadow({ mode: "open" });
      this.#mountEl = root;
      if (cfg.stylesheets?.length) {
        this.#adoptStylesheets(root, cfg.stylesheets);
      }
    } else if (cfg.mount === "first-child") {
      this.#mountEl = this.firstElementChild ?? this;
    } else {
      this.#mountEl = this;
    }

    const attrs: AttrEntry[] = [];
    for (let i = 0; i < this.attributes.length; i++) {
      const a = this.attributes[i]!;
      attrs.push({ name: a.name, value: a.value });
    }

    let model: Model;
    let cmds: readonly RocCmd<Msg>[];
    try {
      [model, cmds] = cfg.init(attrs);
    } catch (err) {
      this.#handleError("init", err);
      return;
    }
    this.#model = model;
    this.#renderNow();
    if (this.#model === null) return;
    this.#reconcileSubs();
    if (this.#model === null) return;
    this.#runCmds(cmds);
  }

  attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
    if (oldVal === newVal || this.#model === null) return;
    this.dispatch({ tag: "AttrChanged", val: [name, newVal ?? ""] } as unknown as Msg);
  }

  disconnectedCallback(): void {
    for (const id of Array.from(this.#activeMounts)) {
      this.#activeMounts.delete(id);
      this.dispatch({ tag: "Unmounted", val: id } as unknown as Msg);
    }
    this.#teardownRuntimeResources();
    this.#model = null;
    this.#prevVNode = null;
    this.#rootDom = null;
    this.#mountEl = null;
    this.#styleLinks = [];
  }

  protected dispatch = (msg: Msg): void => {
    if (this.#model === null) return;
    let nextModel: Model;
    let cmds: readonly RocCmd<Msg>[];
    try {
      [nextModel, cmds] = this.rocConfig.update(this.#model, msg);
    } catch (err) {
      this.#handleError("update", err);
      return;
    }
    this.#model = nextModel;
    this.#reconcileSubs();
    if (this.#model === null) return;
    this.#scheduleRender();
    this.#runCmds(cmds);
  };

  #adoptStylesheets(root: ShadowRoot, stylesheets: readonly (string | CSSStyleSheet)[]): void {
    const adopted: CSSStyleSheet[] = Array.isArray(root.adoptedStyleSheets)
      ? [...root.adoptedStyleSheets]
      : [];
    let adoptedChanged = false;

    const pushAdopted = (sheet: CSSStyleSheet): void => {
      if (!adopted.includes(sheet)) {
        adopted.push(sheet);
        adoptedChanged = true;
      }
    };

    const ensureStyleNode = (key: string, createNode: () => Element): void => {
      if (this.#styleLinks.some((n) => n.getAttribute("data-roc-stylesheet") === key)) return;
      for (let j = 0; j < root.childNodes.length; j++) {
        const child = root.childNodes[j] as Element | undefined;
        if (child && typeof child.getAttribute === "function" && child.getAttribute("data-roc-stylesheet") === key) {
          this.#styleLinks.push(child);
          return;
        }
      }
      if (typeof document === "undefined") return;
      try {
        const node = createNode();
        node.setAttribute("data-roc-stylesheet", key);
        root.appendChild(node);
        this.#styleLinks.push(node);
      } catch {
        // Ignore fallback stylesheet injection errors
      }
    };

    for (let i = 0; i < stylesheets.length; i++) {
      const spec = stylesheets[i];
      if (!spec) continue;

      if (typeof spec !== "string") {
        pushAdopted(spec);
        continue;
      }

      const cached = getSharedStylesheet(spec);
      if (cached !== undefined) {
        if (typeof cached === "string") {
          if (typeof CSSStyleSheet !== "undefined") {
            try {
              const upgraded = new CSSStyleSheet();
              if (typeof upgraded.replaceSync === "function") {
                upgraded.replaceSync(cached);
                getSheetRegistry().set(spec, upgraded);
                pushAdopted(upgraded);
                continue;
              }
            } catch {
              // Fall through to inline <style>
            }
          }
          ensureStyleNode(`inline:${spec}`, () => {
            const style = document.createElement("style");
            style.textContent = cached;
            return style;
          });
        } else {
          pushAdopted(cached);
        }
      } else if (isStylesheetUrl(spec)) {
        ensureStyleNode(`link:${spec}`, () => {
          const link = document.createElement("link");
          link.setAttribute("rel", "stylesheet");
          link.setAttribute("href", spec);
          return link;
        });
      }
    }

    if (adoptedChanged && "adoptedStyleSheets" in root) {
      try {
        root.adoptedStyleSheets = adopted;
      } catch {
        // Ignore environments with non-writable adoptedStyleSheets
      }
    }
  }

  #clearMountContent(): void {
    if (!this.#mountEl) return;
    if (this.#styleLinks.length > 0) {
      const keep = new Set<Node>(this.#styleLinks);
      for (let i = this.#mountEl.childNodes.length - 1; i >= 0; i--) {
        const child = this.#mountEl.childNodes[i]!;
        if (!keep.has(child)) this.#mountEl.removeChild(child);
      }
      for (let i = 0; i < this.#styleLinks.length; i++) {
        const link = this.#styleLinks[i]!;
        if (link.parentNode !== this.#mountEl) this.#mountEl.appendChild(link);
      }
    } else {
      this.#mountEl.replaceChildren();
    }
  }

  #teardownRuntimeResources(): void {
    for (const sub of this.#wsSubs.values()) {
      sub.ws.onopen = null;
      sub.ws.onmessage = null;
      sub.ws.onerror = null;
      sub.ws.onclose = null;
      sub.ws.close();
    }
    this.#wsSubs.clear();
    for (const sub of this.#sseSubs.values()) {
      sub.es.onmessage = null;
      sub.es.onerror = null;
      sub.es.close();
    }
    this.#sseSubs.clear();
    if (typeof window !== "undefined") {
      for (const sub of this.#winEventSubs.values()) {
        window.removeEventListener(sub.name, sub.fn);
      }
    }
    this.#winEventSubs.clear();
    for (const sub of this.#intervalSubs.values()) {
      clearInterval(sub.timer);
    }
    this.#intervalSubs.clear();
    for (const t of this.#debounceTimers.values()) {
      clearTimeout(t);
    }
    this.#debounceTimers.clear();
    for (const t of this.#delayTimers.values()) {
      clearTimeout(t);
    }
    this.#delayTimers.clear();
    this.#activeMounts.clear();
  }

  #handleError(phase: "init" | "update" | "view" | "subscriptions", err: unknown): void {
    const message =
      err instanceof Error
        ? err.message
        : typeof err === "string"
          ? err
          : String(err ?? "Unknown error");
    const tag = (this.tagName ?? "roc-element").toLowerCase();

    this.#teardownRuntimeResources();
    this.#model = null;
    this.#prevVNode = null;
    this.#rootDom = null;
    this.#renderScheduled = false;

    if (this.#mountEl && typeof document !== "undefined") {
      try {
        this.#clearMountContent();
        const wrapper = document.createElement("div");
        wrapper.setAttribute("class", "roc-error-boundary");
        wrapper.setAttribute("role", "alert");
        wrapper.setAttribute("data-phase", phase);
        const p = document.createElement("p");
        p.textContent = `${tag} error (${phase}): ${message}`;
        wrapper.appendChild(p);
        const retryBtn = document.createElement("button");
        retryBtn.setAttribute("type", "button");
        retryBtn.setAttribute("class", "btn btn-sm btn-primary");
        retryBtn.setAttribute("data-rf-recover", "retry");
        retryBtn.textContent = "Retry Widget";
        retryBtn.addEventListener("click", () => this.recover());
        wrapper.appendChild(retryBtn);
        this.#mountEl.appendChild(wrapper);
      } catch {
        // Never allow fallback rendering to crash host or sibling components
      }
    }

    if (typeof CustomEvent !== "undefined") {
      try {
        this.dispatchEvent(
          new CustomEvent("roc-forge.component.error", {
            bubbles: true,
            composed: true,
            detail: { tag, phase, message },
          }),
        );
      } catch {
        // Never allow error event dispatch to crash host or sibling components
      }
    }
  }

  recover(): void {
    this.#teardownRuntimeResources();
    this.#model = null;
    this.#prevVNode = null;
    this.#rootDom = null;
    this.#renderScheduled = false;
    this.connectedCallback();
    if (this.#model !== null && typeof CustomEvent !== "undefined") {
      try {
        this.dispatchEvent(
          new CustomEvent("roc-forge.component.health", {
            bubbles: true,
            composed: true,
            detail: { runtime: "roc-wc", state: "healthy", lastError: null },
          }),
        );
      } catch {
        /* ignore */
      }
    }
  }

  #scheduleRender(): void {
    if (this.#renderScheduled) return;
    this.#renderScheduled = true;
    queueMicrotask(() => {
      this.#renderScheduled = false;
      this.#renderNow();
    });
  }

  #renderNow(): void {
    if (this.#model === null || !this.#mountEl) return;
    let nextVNode: VNode<Msg>;
    let lifecycle: MountLifecycle;
    try {
      nextVNode = this.rocConfig.view(this.#model);
      if (!this.#rootDom) {
        this.#clearMountContent();
      }
      lifecycle = { mounted: [], unmounted: [] };
      this.#rootDom = patchNode(
        this.#mountEl,
        this.#rootDom,
        this.#prevVNode,
        nextVNode,
        false,
        this.dispatch,
        lifecycle,
      );
      this.#prevVNode = nextVNode;
    } catch (err) {
      this.#handleError("view", err);
      return;
    }

    for (let i = 0; i < lifecycle.unmounted.length; i++) {
      const id = lifecycle.unmounted[i]!;
      this.#activeMounts.delete(id);
      queueMicrotask(() => {
        if (this.#model !== null) {
          this.dispatch({ tag: "Unmounted", val: id } as unknown as Msg);
        }
      });
    }
    for (let i = 0; i < lifecycle.mounted.length; i++) {
      const [id, el] = lifecycle.mounted[i]!;
      this.#activeMounts.add(id);
      queueMicrotask(() => {
        if (this.#model !== null && this.#activeMounts.has(id)) {
          this.dispatch({ tag: "Mounted", val: [id, el] } as unknown as Msg);
        }
      });
    }
  }

  #reconcileSubs(): void {
    if (this.#model === null || !this.rocConfig.subscriptions) return;
    let subs: readonly RocSub[];
    try {
      subs = this.rocConfig.subscriptions(this.#model);
    } catch (err) {
      this.#handleError("subscriptions", err);
      return;
    }
    const activeWs = new Set<string>();
    const activeSse = new Set<string>();
    const activeWinEvents = new Set<string>();
    const activeTimers = new Set<string>();

    for (let i = 0; i < subs.length; i++) {
      const sub = subs[i]!;
      if (sub.tag === "Ws") {
        const { id, url, binary } = sub.val;
        activeWs.add(id);
        const existing = this.#wsSubs.get(id);
        if (existing && existing.url === url) continue;
        if (existing) {
          existing.ws.onclose = null;
          existing.ws.onerror = null;
          existing.ws.onmessage = null;
          existing.ws.close();
          this.#wsSubs.delete(id);
        }
        const fullUrl = resolveWsUrl(url);
        const ws = new WebSocket(fullUrl);
        if (binary) ws.binaryType = "arraybuffer";
        ws.onmessage = (ev) => {
          if (this.#wsSubs.get(id)?.ws !== ws) return;
          if (typeof ev.data === "string") {
            this.dispatch({ tag: "WsText", val: [id, ev.data] } as unknown as Msg);
          } else if (ev.data instanceof ArrayBuffer) {
            this.dispatch({
              tag: "WsBinary",
              val: [id, new Uint8Array(ev.data)],
            } as unknown as Msg);
          }
        };
        ws.onerror = () => {
          if (this.#wsSubs.get(id)?.ws === ws) {
            this.dispatch({ tag: "WsError", val: id } as unknown as Msg);
          }
        };
        ws.onclose = (ev) => {
          if (this.#wsSubs.get(id)?.ws === ws) {
            this.dispatch({ tag: "WsClosed", val: [id, ev.code] } as unknown as Msg);
          }
        };
        this.#wsSubs.set(id, { url, ws });
      } else if (sub.tag === "Interval") {
        const { id, ms } = sub.val;
        activeTimers.add(id);
        const existing = this.#intervalSubs.get(id);
        if (existing && existing.ms === ms) continue;
        if (existing) clearInterval(existing.timer);
        const timer = setInterval(() => {
          this.dispatch({ tag: "Tick", val: id } as unknown as Msg);
        }, ms);
        this.#intervalSubs.set(id, { ms, timer });
      } else if (sub.tag === "Sse") {
        const { id, url } = sub.val;
        activeSse.add(id);
        const existing = this.#sseSubs.get(id);
        if (existing && existing.url === url) continue;
        if (existing) {
          existing.es.onmessage = null;
          existing.es.onerror = null;
          existing.es.close();
          this.#sseSubs.delete(id);
        }
        if (typeof EventSource !== "undefined") {
          const es = new EventSource(url);
          es.onmessage = (ev) => {
            if (this.#sseSubs.get(id)?.es === es) {
              this.dispatch({ tag: "SseMessage", val: [id, String(ev.data ?? "")] } as unknown as Msg);
            }
          };
          es.onerror = () => {
            if (this.#sseSubs.get(id)?.es === es) {
              this.dispatch({ tag: "SseError", val: id } as unknown as Msg);
            }
          };
          this.#sseSubs.set(id, { url, es });
        }
      } else if (sub.tag === "WindowEvent") {
        const { id, name } = sub.val;
        activeWinEvents.add(id);
        const existing = this.#winEventSubs.get(id);
        if (existing && existing.name === name) continue;
        if (existing && typeof window !== "undefined") {
          window.removeEventListener(existing.name, existing.fn);
          this.#winEventSubs.delete(id);
        }
        if (typeof window !== "undefined") {
          const fn = (ev: Event) => {
            const detail = (ev as CustomEvent).detail;
            const payload =
              typeof detail === "string"
                ? detail
                : detail === undefined
                  ? ""
                  : JSON.stringify(detail);
            this.dispatch({ tag: "WindowEvent", val: [id, payload] } as unknown as Msg);
          };
          window.addEventListener(name, fn);
          this.#winEventSubs.set(id, { name, fn });
        }
      }
    }

    for (const [id, sub] of this.#sseSubs.entries()) {
      if (!activeSse.has(id)) {
        sub.es.onmessage = null;
        sub.es.onerror = null;
        sub.es.close();
        this.#sseSubs.delete(id);
      }
    }

    for (const [id, sub] of this.#winEventSubs.entries()) {
      if (!activeWinEvents.has(id)) {
        if (typeof window !== "undefined") {
          window.removeEventListener(sub.name, sub.fn);
        }
        this.#winEventSubs.delete(id);
      }
    }

    for (const [id, sub] of this.#wsSubs.entries()) {
      if (!activeWs.has(id)) {
        sub.ws.onclose = null;
        sub.ws.onerror = null;
        sub.ws.onmessage = null;
        sub.ws.close();
        this.#wsSubs.delete(id);
      }
    }

    for (const [id, sub] of this.#intervalSubs.entries()) {
      if (!activeTimers.has(id)) {
        clearInterval(sub.timer);
        this.#intervalSubs.delete(id);
      }
    }
  }

  #runCmds(cmds: readonly RocCmd<Msg>[]): void {
    for (let i = 0; i < cmds.length; i++) {
      const cmd = cmds[i]!;
      if (cmd.tag === "DispatchEvent") {
        const { name, detail_json, bubbles } = cmd.val;
        let detail: unknown = detail_json;
        if (detail_json.length > 0) {
          try {
            detail = JSON.parse(detail_json);
          } catch {
            detail = detail_json;
          }
        } else {
          detail = undefined;
        }
        this.dispatchEvent(new CustomEvent(name, { bubbles, composed: Boolean(bubbles), detail }));
      } else if (cmd.tag === "WsSend") {
        const sub = this.#wsSubs.get(cmd.val.id);
        if (sub && sub.ws.readyState === WebSocket.OPEN) {
          sub.ws.send(cmd.val.payload);
        }
      } else if (cmd.tag === "StorageSet") {
        try {
          localStorage.setItem(cmd.val.key, cmd.val.value);
        } catch {
          // ignore storage quota / private browsing errors
        }
      } else if (cmd.tag === "StorageGet") {
        const { id, key } = cmd.val;
        queueMicrotask(() => {
          if (this.#model === null) return;
          let res: { readonly tag: "Ok"; readonly val: string } | { readonly tag: "Err"; readonly val: { readonly tag: "Missing" } };
          try {
            const v = localStorage.getItem(key);
            res = v !== null ? { tag: "Ok", val: v } : { tag: "Err", val: { tag: "Missing" } };
          } catch {
            res = { tag: "Err", val: { tag: "Missing" } };
          }
          this.dispatch({ tag: "StorageLoaded", val: [id, res] } as unknown as Msg);
        });
      } else if (cmd.tag === "ClipboardWrite") {
        navigator.clipboard?.writeText(cmd.val).catch(() => {});
      } else if (cmd.tag === "FetchText") {
        const { id, url } = cmd.val;
        fetch(url)
          .then((res) => (res.ok ? res.text() : Promise.reject(new Error(`HTTP ${res.status}`))))
          .then((body) => this.dispatch({ tag: "FetchOk", val: [id, body] } as unknown as Msg))
          .catch((e) =>
            this.dispatch({ tag: "FetchErr", val: [id, String(e?.message ?? e)] } as unknown as Msg),
          );
      } else if (cmd.tag === "Effect") {
        try {
          cmd.val(this.dispatch);
        } catch (e) {
          console.error("[roc-js] Effect error:", e);
        }
      } else if (cmd.tag === "Debounce") {
        const { id, ms, msg } = cmd.val;
        const prev = this.#debounceTimers.get(id);
        if (prev !== undefined) clearTimeout(prev);
        const timer = setTimeout(() => {
          this.#debounceTimers.delete(id);
          this.dispatch(msg);
        }, Number(ms));
        this.#debounceTimers.set(id, timer);
      } else if (cmd.tag === "Delay") {
        const { ms, msg } = cmd.val;
        const timer = setTimeout(() => {
          this.#delayTimers.delete(timer);
          this.dispatch(msg);
        }, Number(ms));
        this.#delayTimers.add(timer);
      }
    }
  }
}

function resolveWsUrl(url: string): string {
  if (url.startsWith("ws://") || url.startsWith("wss://")) return url;
  if (typeof location !== "undefined") {
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    return `${proto}//${location.host}${url}`;
  }
  return url;
}
