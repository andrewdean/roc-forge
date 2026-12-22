// Zero-dependency Web Component TEA Host + Keyed Light/Shadow-DOM & SVG Reconciler (.js).

const SVG_NS = "http://www.w3.org/2000/svg";
const MATH_NS = "http://www.w3.org/1998/Math/MathML";
const LISTENER_SLOT = Symbol("rocEventListeners");
const KEY_SLOT = Symbol("rocNodeKey");
const MOUNT_ID_SLOT = Symbol("rocMountId");

function getSheetRegistry() {
  globalThis.__rocForgeSheets ??= new Map();
  return globalThis.__rocForgeSheets;
}

export function registerSharedStylesheet(name, cssOrSheet) {
  const registry = getSheetRegistry();
  let entry = cssOrSheet;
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

export function getSharedStylesheet(name) {
  return getSheetRegistry().get(name);
}

function isStylesheetUrl(spec) {
  return spec.startsWith("/") || spec.startsWith("./") || spec.startsWith("../") || spec.startsWith("http");
}

function collectUnmountIds(node, out) {
  const id = node[MOUNT_ID_SLOT];
  if (id) out.push(id);
  const kids = node.childNodes;
  for (let i = 0; i < kids.length; i++) collectUnmountIds(kids[i], out);
}

function vnodeKey(v) {
  if (v.tag === "Element") return v.val.key;
  if (v.tag === "Mount") return `__mount:${v.val.id}`;
  return undefined;
}

function createDomNode(vnode, ns, dispatch, lifecycle) {
  if (vnode.tag === "Text") {
    return document.createTextNode(vnode.val);
  }
  if (vnode.tag === "Mount") {
    const m = vnode.val;
    const el = document.createElement(m.tag);
    el[KEY_SLOT] = `__mount:${m.id}`;
    el[MOUNT_ID_SLOT] = m.id;
    const baseAttrs = [
      ...m.attrs,
      { name: "data-roc-mount", value: m.id },
      { name: "data-ignore", value: "" },
      { name: "data-ignore-morph", value: "" },
    ];
    applyAttrs(el, [], baseAttrs, false);
    applyStyles(el, [], m.styles ?? []);
    lifecycle?.mounted.push([m.id, el]);
    return el;
  }
  const elData = vnode.val;
  const activeNs =
    elData.tag === "svg"
      ? "svg"
      : elData.tag === "math"
        ? "math"
        : elData.tag === "foreignObject"
          ? ""
          : ns;
  const el =
    activeNs === "svg"
      ? document.createElementNS(SVG_NS, elData.tag)
      : activeNs === "math"
        ? document.createElementNS(MATH_NS, elData.tag)
        : document.createElement(elData.tag);

  if (elData.key) el[KEY_SLOT] = elData.key;
  applyAttrs(el, [], elData.attrs, activeNs !== "");
  applyProps(el, [], elData.props ?? []);
  applyStyles(el, [], elData.styles ?? []);
  applyEvents(el, elData.events ?? [], dispatch);

  for (let i = 0; i < elData.children.length; i++) {
    el.appendChild(createDomNode(elData.children[i], activeNs, dispatch, lifecycle));
  }
  return el;
}

function applyAttrs(el, prev, next, isSvg) {
  const nextMap = new Map();
  for (let i = 0; i < next.length; i++) nextMap.set(next[i].name, next[i].value);
  for (let i = 0; i < prev.length; i++) {
    const name = prev[i].name;
    if (!nextMap.has(name)) {
      if (!isSvg && (name === "hidden" || name === "disabled" || name === "checked")) el[name] = false;
      el.removeAttribute(name);
    }
  }
  for (let i = 0; i < next.length; i++) {
    const { name, value } = next[i];
    if (!isSvg && (name === "hidden" || name === "disabled" || name === "checked")) {
      const boolVal = value === "" || value === "true" || value === name;
      el[name] = boolVal;
      if (boolVal) el.setAttribute(name, "");
      else el.removeAttribute(name);
    } else if (!isSvg && name === "value" && "value" in el) {
      if (el.value !== value) el.value = value;
    } else if (el.getAttribute(name) !== value) {
      el.setAttribute(name, value);
    }
  }
}

function applyProps(el, prev, next) {
  if (prev.length === 0 && next.length === 0) return;
  const nextNames = new Set(next.map((p) => p.name));
  for (let i = 0; i < prev.length; i++) {
    const p = prev[i];
    if (!nextNames.has(p.name)) {
      el[p.name] = typeof p.value === "boolean" ? false : undefined;
    }
  }
  for (let i = 0; i < next.length; i++) {
    const { name, value } = next[i];
    if (!Object.is(el[name], value)) el[name] = value;
  }
}

function applyStyles(el, prev, next) {
  if (!el.style) return;
  const nextNames = new Set(next.map((s) => s.name));
  for (let i = 0; i < prev.length; i++) {
    if (!nextNames.has(prev[i].name)) el.style.removeProperty(prev[i].name);
  }
  for (let i = 0; i < next.length; i++) el.style.setProperty(next[i].name, next[i].value);
}

function applyEvents(el, nextEvents, dispatch) {
  const store = el[LISTENER_SLOT] ?? new Map();
  const grouped = new Map();
  for (let i = 0; i < nextEvents.length; i++) {
    const entry = nextEvents[i];
    const bucket = grouped.get(entry.name);
    if (bucket) bucket.push(entry);
    else grouped.set(entry.name, [entry]);
  }
  for (const [name, entries] of grouped.entries()) {
    const existing = store.get(name);
    if (existing) {
      existing.entries = entries;
    } else {
      const group = {
        entries,
        fn: (ev) => {
          for (let j = 0; j < group.entries.length; j++) {
            const cur = group.entries[j];
            if (cur.key && ev.key !== cur.key) continue;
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

export function patchNode(parent, domNode, prev, next, ns, dispatch, lifecycle) {
  const normNs = ns === true ? "svg" : ns || "";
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
    const prevAttrs = [
      ...prev.val.attrs,
      { name: "data-roc-mount", value: prev.val.id },
      { name: "data-ignore", value: "" },
      { name: "data-ignore-morph", value: "" },
    ];
    const nextAttrs = [
      ...next.val.attrs,
      { name: "data-roc-mount", value: next.val.id },
      { name: "data-ignore", value: "" },
      { name: "data-ignore-morph", value: "" },
    ];
    applyAttrs(domNode, prevAttrs, nextAttrs, false);
    applyStyles(domNode, prev.val.styles ?? [], next.val.styles ?? []);
    return domNode;
  }
  const pEl = prev.val;
  const nEl = next.val;
  if (pEl.tag !== nEl.tag || pEl.key !== nEl.key) {
    if (lifecycle) collectUnmountIds(domNode, lifecycle.unmounted);
    const created = createDomNode(next, normNs, dispatch, lifecycle);
    parent.replaceChild(created, domNode);
    return created;
  }
  const activeNs =
    nEl.tag === "svg"
      ? "svg"
      : nEl.tag === "math"
        ? "math"
        : nEl.tag === "foreignObject"
          ? ""
          : normNs;
  applyAttrs(domNode, pEl.attrs, nEl.attrs, activeNs !== "");
  applyProps(domNode, pEl.props ?? [], nEl.props ?? []);
  applyStyles(domNode, pEl.styles ?? [], nEl.styles ?? []);
  applyEvents(domNode, nEl.events ?? [], dispatch);
  patchChildren(domNode, pEl.children, nEl.children, activeNs, dispatch, lifecycle);
  return domNode;
}

function patchChildren(parent, prevKids, nextKids, ns, dispatch, lifecycle) {
  const hasKeys = nextKids.some((k) => Boolean(vnodeKey(k)));
  if (!hasKeys) {
    const common = Math.min(prevKids.length, nextKids.length);
    for (let i = 0; i < common; i++) {
      patchNode(parent, parent.childNodes[i], prevKids[i], nextKids[i], ns, dispatch, lifecycle);
    }
    for (let i = prevKids.length; i < nextKids.length; i++) {
      parent.appendChild(createDomNode(nextKids[i], ns, dispatch, lifecycle));
    }
    while (parent.childNodes.length > nextKids.length) {
      const removed = parent.lastChild;
      if (lifecycle) collectUnmountIds(removed, lifecycle.unmounted);
      parent.removeChild(removed);
    }
    return;
  }

  const prevByKey = new Map();
  for (let i = 0; i < prevKids.length; i++) {
    const pv = prevKids[i];
    const key = vnodeKey(pv);
    const dom = parent.childNodes[i];
    if (key && dom) prevByKey.set(key, { node: dom, vnode: pv });
  }
  const used = new Set();
  const ordered = [];
  for (let i = 0; i < nextKids.length; i++) {
    const nv = nextKids[i];
    const key = vnodeKey(nv);
    const matched = key ? prevByKey.get(key) : undefined;
    if (matched) {
      used.add(matched.node);
      ordered.push(patchNode(parent, matched.node, matched.vnode, nv, ns, dispatch, lifecycle));
    } else {
      ordered.push(createDomNode(nv, ns, dispatch, lifecycle));
    }
  }
  for (let i = parent.childNodes.length - 1; i >= 0; i--) {
    const child = parent.childNodes[i];
    if (!used.has(child)) {
      if (lifecycle) collectUnmountIds(child, lifecycle.unmounted);
      parent.removeChild(child);
    }
  }
  for (let i = 0; i < ordered.length; i++) {
    const target = ordered[i];
    const current = parent.childNodes[i] ?? null;
    if (current !== target) parent.insertBefore(target, current);
  }
}

const BaseHTMLElement = typeof HTMLElement !== "undefined" ? HTMLElement : class {};

export class RocElement extends BaseHTMLElement {
  #mountEl = null;
  #model = null;
  #prevVNode = null;
  #rootDom = null;
  #styleLinks = [];
  #wsSubs = new Map();
  #sseSubs = new Map();
  #winEventSubs = new Map();
  #intervalSubs = new Map();
  #debounceTimers = new Map();
  #delayTimers = new Set();
  #activeMounts = new Set();
  #renderScheduled = false;

  connectedCallback() {
    if (this.#model !== null) return;
    const cfg = this.rocConfig;
    if (cfg.dom === "shadow") {
      const root = this.shadowRoot ?? this.attachShadow({ mode: "open" });
      this.#mountEl = root;
      if (Array.isArray(cfg.stylesheets) && cfg.stylesheets.length > 0) {
        this.#adoptStylesheets(root, cfg.stylesheets);
      }
    } else if (cfg.mount === "first-child") {
      this.#mountEl = this.firstElementChild ?? this;
    } else {
      this.#mountEl = this;
    }

    const attrs = [];
    for (let i = 0; i < this.attributes.length; i++) {
      const a = this.attributes[i];
      attrs.push({ name: a.name, value: a.value });
    }

    let model;
    let cmds;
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

  attributeChangedCallback(name, oldVal, newVal) {
    if (oldVal === newVal || this.#model === null) return;
    this.dispatch({ tag: "AttrChanged", val: [name, newVal ?? ""] });
  }

  disconnectedCallback() {
    for (const id of Array.from(this.#activeMounts)) {
      this.#activeMounts.delete(id);
      this.dispatch({ tag: "Unmounted", val: id });
    }
    this.#teardownRuntimeResources();
    this.#model = null;
    this.#prevVNode = null;
    this.#rootDom = null;
    this.#mountEl = null;
    this.#styleLinks = [];
  }

  dispatch = (msg) => {
    if (this.#model === null) return;
    let nextModel;
    let cmds;
    try {
      const updated = this.rocConfig.update(this.#model, msg);
      if (updated === undefined) return;
      [nextModel, cmds] = updated;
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

  #adoptStylesheets(root, stylesheets) {
    const adopted = Array.isArray(root.adoptedStyleSheets) ? [...root.adoptedStyleSheets] : [];
    let adoptedChanged = false;

    const pushAdopted = (sheet) => {
      if (!adopted.includes(sheet)) {
        adopted.push(sheet);
        adoptedChanged = true;
      }
    };

    const ensureStyleNode = (key, createNode) => {
      if (this.#styleLinks.some((n) => n.getAttribute?.("data-roc-stylesheet") === key)) return;
      for (let j = 0; j < root.childNodes.length; j++) {
        const child = root.childNodes[j];
        if (child.getAttribute?.("data-roc-stylesheet") === key) {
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

  #clearMountContent() {
    if (!this.#mountEl) return;
    if (this.#styleLinks.length > 0) {
      const keep = new Set(this.#styleLinks);
      for (let i = this.#mountEl.childNodes.length - 1; i >= 0; i--) {
        const child = this.#mountEl.childNodes[i];
        if (!keep.has(child)) this.#mountEl.removeChild(child);
      }
      for (let i = 0; i < this.#styleLinks.length; i++) {
        const link = this.#styleLinks[i];
        if (link.parentNode !== this.#mountEl) this.#mountEl.appendChild(link);
      }
    } else {
      this.#mountEl.replaceChildren();
    }
  }

  #teardownRuntimeResources() {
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
      for (const sub of this.#winEventSubs.values()) window.removeEventListener(sub.name, sub.fn);
    }
    this.#winEventSubs.clear();
    for (const sub of this.#intervalSubs.values()) clearInterval(sub.timer);
    this.#intervalSubs.clear();
    for (const t of this.#debounceTimers.values()) clearTimeout(t);
    this.#debounceTimers.clear();
    for (const t of this.#delayTimers.values()) clearTimeout(t);
    this.#delayTimers.clear();
    this.#activeMounts.clear();
  }

  #handleError(phase, err) {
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

  recover() {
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

  #scheduleRender() {
    if (this.#renderScheduled) return;
    this.#renderScheduled = true;
    queueMicrotask(() => {
      this.#renderScheduled = false;
      this.#renderNow();
    });
  }

  #renderNow() {
    if (this.#model === null || !this.#mountEl) return;
    let nextVNode;
    let lifecycle;
    try {
      nextVNode = this.rocConfig.view(this.#model);
      if (!this.#rootDom) this.#clearMountContent();
      lifecycle = { mounted: [], unmounted: [] };
      this.#rootDom = patchNode(this.#mountEl, this.#rootDom, this.#prevVNode, nextVNode, "", this.dispatch, lifecycle);
      this.#prevVNode = nextVNode;
    } catch (err) {
      this.#handleError("view", err);
      return;
    }

    for (let i = 0; i < lifecycle.unmounted.length; i++) {
      const id = lifecycle.unmounted[i];
      this.#activeMounts.delete(id);
      queueMicrotask(() => {
        if (this.#model !== null) this.dispatch({ tag: "Unmounted", val: id });
      });
    }
    for (let i = 0; i < lifecycle.mounted.length; i++) {
      const [id, el] = lifecycle.mounted[i];
      this.#activeMounts.add(id);
      queueMicrotask(() => {
        if (this.#model !== null && this.#activeMounts.has(id)) {
          this.dispatch({ tag: "Mounted", val: [id, el] });
        }
      });
    }
  }

  #reconcileSubs() {
    if (this.#model === null || !this.rocConfig.subscriptions) return;
    let subs;
    try {
      subs = this.rocConfig.subscriptions(this.#model);
    } catch (err) {
      this.#handleError("subscriptions", err);
      return;
    }
    const activeWs = new Set();
    const activeSse = new Set();
    const activeWinEvents = new Set();
    const activeTimers = new Set();

    for (let i = 0; i < subs.length; i++) {
      const sub = subs[i];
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
        const ws = new WebSocket(resolveWsUrl(url));
        if (binary) ws.binaryType = "arraybuffer";
        ws.onmessage = (ev) => {
          if (this.#wsSubs.get(id)?.ws !== ws) return;
          if (typeof ev.data === "string") this.dispatch({ tag: "WsText", val: [id, ev.data] });
          else if (ev.data instanceof ArrayBuffer) this.dispatch({ tag: "WsBinary", val: [id, new Uint8Array(ev.data)] });
        };
        ws.onerror = () => {
          if (this.#wsSubs.get(id)?.ws === ws) this.dispatch({ tag: "WsError", val: id });
        };
        ws.onclose = (ev) => {
          if (this.#wsSubs.get(id)?.ws === ws) this.dispatch({ tag: "WsClosed", val: [id, ev.code] });
        };
        this.#wsSubs.set(id, { url, ws });
      } else if (sub.tag === "Interval") {
        const { id, ms } = sub.val;
        activeTimers.add(id);
        const existing = this.#intervalSubs.get(id);
        if (existing && existing.ms === ms) continue;
        if (existing) clearInterval(existing.timer);
        const timer = setInterval(() => this.dispatch({ tag: "Tick", val: id }), ms);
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
              this.dispatch({ tag: "SseMessage", val: [id, String(ev.data ?? "")] });
            }
          };
          es.onerror = () => {
            if (this.#sseSubs.get(id)?.es === es) {
              this.dispatch({ tag: "SseError", val: id });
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
          const fn = (ev) => {
            const raw = ev.detail !== undefined ? ev.detail : ev.data;
            const payload =
              typeof raw === "string"
                ? raw
                : raw === undefined
                  ? ""
                  : JSON.stringify(raw);
            this.dispatch({ tag: "WindowEvent", val: [id, payload] });
          };
          window.addEventListener(name, fn);
          this.#winEventSubs.set(id, { name, fn });
        }
      } else if (sub.tag === "VscodeMessage") {
        const id = sub.val?.id ?? "vscode";
        const key = `__vscode__${id}`;
        activeWinEvents.add(key);
        if (this.#winEventSubs.has(key)) continue;
        if (typeof window !== "undefined") {
          const fn = (ev) => {
            const raw = ev.data;
            const payload =
              typeof raw === "string"
                ? raw
                : raw === undefined
                  ? ""
                  : JSON.stringify(raw);
            this.dispatch({ tag: "VscodeMessage", val: [id, payload] });
          };
          window.addEventListener("message", fn);
          this.#winEventSubs.set(key, { name: "message", fn });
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
        if (typeof window !== "undefined") window.removeEventListener(sub.name, sub.fn);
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

  #runCmds(cmds) {
    for (let i = 0; i < cmds.length; i++) {
      const cmd = cmds[i];
      if (cmd.tag === "DispatchEvent") {
        const { name, detail_json, bubbles } = cmd.val;
        let detail;
        if (detail_json.length > 0) {
          try { detail = JSON.parse(detail_json); } catch { detail = detail_json; }
        }
        this.dispatchEvent(new CustomEvent(name, { bubbles, composed: Boolean(bubbles), detail }));
      } else if (cmd.tag === "WsSend") {
        const sub = this.#wsSubs.get(cmd.val.id);
        if (sub && sub.ws.readyState === WebSocket.OPEN) sub.ws.send(cmd.val.payload);
      } else if (cmd.tag === "StorageSet") {
        try { localStorage.setItem(cmd.val.key, cmd.val.value); } catch { /* ignore */ }
      } else if (cmd.tag === "StorageGet") {
        const { id, key } = cmd.val;
        queueMicrotask(() => {
          if (this.#model === null) return;
          let res;
          try {
            const v = localStorage.getItem(key);
            res = v !== null ? { tag: "Ok", val: v } : { tag: "Err", val: { tag: "Missing" } };
          } catch {
            res = { tag: "Err", val: { tag: "Missing" } };
          }
          this.dispatch({ tag: "StorageLoaded", val: [id, res] });
        });
      } else if (cmd.tag === "ClipboardWrite") {
        navigator.clipboard?.writeText(cmd.val).catch(() => {});
      } else if (cmd.tag === "FetchText") {
        const { id, url } = cmd.val;
        fetch(url)
          .then((res) => (res.ok ? res.text() : Promise.reject(new Error(`HTTP ${res.status}`))))
          .then((body) => this.dispatch({ tag: "FetchOk", val: [id, body] }))
          .catch((e) => this.dispatch({ tag: "FetchErr", val: [id, String(e?.message ?? e)] }));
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
      } else if (cmd.tag === "PostVscodeMessage") {
        const api = getVsCodeApi();
        if (api) {
          let payload = cmd.val;
          try { payload = JSON.parse(cmd.val); } catch { /* pass string as-is */ }
          api.postMessage(payload);
        }
      } else if (cmd.tag === "SaveVscodeState") {
        const api = getVsCodeApi();
        if (api && typeof api.setState === "function") {
          let state = cmd.val;
          try { state = JSON.parse(cmd.val); } catch { /* pass string as-is */ }
          api.setState(state);
        }
      }
    }
  }
}

function getVsCodeApi() {
  if (typeof globalThis === "undefined") return null;
  if (globalThis.__rocVscodeApi !== undefined) return globalThis.__rocVscodeApi;
  if (typeof globalThis.acquireVsCodeApi === "function") {
    globalThis.__rocVscodeApi = globalThis.acquireVsCodeApi();
  } else {
    globalThis.__rocVscodeApi = null;
  }
  return globalThis.__rocVscodeApi;
}

function resolveWsUrl(url) {
  if (url.startsWith("ws://") || url.startsWith("wss://")) return url;
  if (typeof location !== "undefined") {
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    return `${proto}//${location.host}${url}`;
  }
  return url;
}
