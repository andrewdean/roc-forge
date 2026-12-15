import test from "node:test";
import assert from "node:assert/strict";

// Minimal zero-dep browser DOM + SVG + WebSocket + CustomEvent harness for testing
// `runtime/roc-web-component.js` in Node without jsdom/playwright.

class MockNode {
  constructor(tag, ns = null) {
    this.tagName = tag;
    this.namespaceURI = ns;
    this.childNodes = [];
    this.parentNode = null;
    this.attrs = new Map();
    this.listeners = new Map();
    this.styleProps = new Map();
    this.textContent = "";
    this.style = {
      setProperty: (k, v) => this.styleProps.set(k, v),
      removeProperty: (k) => this.styleProps.delete(k),
    };
  }
  get firstElementChild() { return this.childNodes.find((c) => c.tagName !== "#text") ?? null; }
  get lastChild() { return this.childNodes[this.childNodes.length - 1] ?? null; }
  appendChild(child) {
    if (child.parentNode) child.parentNode.removeChild(child);
    child.parentNode = this;
    this.childNodes.push(child);
    return child;
  }
  insertBefore(child, ref) {
    if (child.parentNode) child.parentNode.removeChild(child);
    child.parentNode = this;
    if (!ref) {
      this.childNodes.push(child);
      return child;
    }
    const idx = this.childNodes.indexOf(ref);
    if (idx === -1) this.childNodes.push(child);
    else this.childNodes.splice(idx, 0, child);
    return child;
  }
  removeChild(child) {
    const idx = this.childNodes.indexOf(child);
    if (idx >= 0) this.childNodes.splice(idx, 1);
    child.parentNode = null;
    return child;
  }
  replaceChild(next, old) {
    const idx = this.childNodes.indexOf(old);
    if (idx >= 0) {
      old.parentNode = null;
      next.parentNode = this;
      this.childNodes[idx] = next;
    }
    return old;
  }
  replaceChildren() {
    for (const c of this.childNodes) c.parentNode = null;
    this.childNodes = [];
  }
  setAttribute(k, v) { this.attrs.set(k, String(v)); }
  getAttribute(k) { return this.attrs.has(k) ? this.attrs.get(k) : null; }
  removeAttribute(k) { this.attrs.delete(k); }
  addEventListener(name, fn) {
    const set = this.listeners.get(name) ?? new Set();
    set.add(fn);
    this.listeners.set(name, set);
  }
  removeEventListener(name, fn) { this.listeners.get(name)?.delete(fn); }
  dispatchEvent(ev) {
    for (const fn of this.listeners.get(ev.type) ?? []) fn(ev);
    return true;
  }
}

class MockShadowRoot extends MockNode {
  constructor(host, mode) {
    super("#shadow-root");
    this.host = host;
    this.mode = mode;
    this.adoptedStyleSheets = [];
  }
}

class MockHTMLElement extends MockNode {
  constructor(tagName = "custom-el") {
    super(tagName);
    this.dispatched = [];
    this.shadowRoot = null;
  }
  get attributes() {
    return Array.from(this.attrs.entries()).map(([name, value]) => ({ name, value }));
  }
  attachShadow(init = { mode: "open" }) {
    if (!this.shadowRoot) {
      this.shadowRoot = new MockShadowRoot(this, init.mode ?? "open");
    }
    return this.shadowRoot;
  }
  dispatchEvent(ev) {
    this.dispatched.push(ev);
    return super.dispatchEvent(ev);
  }
}

const createdSockets = [];
class MockWebSocket {
  static OPEN = 1;
  constructor(url) {
    this.url = url;
    this.readyState = MockWebSocket.OPEN;
    this.binaryType = "blob";
    this.closed = false;
    this.sent = [];
    createdSockets.push(this);
  }
  send(data) { this.sent.push(data); }
  close() { this.closed = true; this.readyState = 3; }
}

globalThis.document = {
  createElement: (tag) => new MockNode(tag, null),
  createElementNS: (ns, tag) => new MockNode(tag, ns),
  createTextNode: (txt) => {
    const n = new MockNode("#text");
    n.textContent = txt;
    return n;
  },
};
globalThis.HTMLElement = MockHTMLElement;
globalThis.WebSocket = MockWebSocket;
globalThis.CustomEvent = class MockCustomEvent {
  constructor(type, init = {}) {
    this.type = type;
    this.bubbles = Boolean(init.bubbles);
    this.composed = Boolean(init.composed);
    this.detail = init.detail;
  }
};
globalThis.location = { protocol: "http:", host: "127.0.0.1:3000" };

const {
  patchNode,
  RocElement,
  registerSharedStylesheet,
  getSharedStylesheet,
} = await import("./roc-web-component.js");

test("keyed reconciliation preserves DOM element identity across reordering", () => {
  const host = new MockNode("div");
  const mkList = (keys) => ({
    tag: "Element",
    val: {
      tag: "div",
      attrs: [{ name: "class", value: "chart-bars" }],
      children: keys.map((k) => ({
        tag: "Element",
        val: {
          tag: "button",
          key: k,
          attrs: [{ name: "data-key", value: k }],
          styles: [{ name: "width", value: "50%" }],
          children: [{ tag: "Text", val: k }],
        },
      })),
    },
  });

  const v1 = mkList(["AAPL", "NVDA", "BRK"]);
  const dom1 = patchNode(host, null, null, v1, false, () => {});
  const nvdaBefore = dom1.childNodes[1];
  const brkBefore = dom1.childNodes[2];

  const v2 = mkList(["BRK", "NVDA", "AAPL"]);
  const dom2 = patchNode(host, dom1, v1, v2, false, () => {});
  assert.equal(dom2, dom1);
  assert.equal(dom2.childNodes[0], brkBefore, "BRK button node reused in place");
  assert.equal(dom2.childNodes[1], nvdaBefore, "NVDA button node reused in place");
  assert.equal(dom2.childNodes[2].getAttribute("data-key"), "AAPL");
});

test("SVG namespace propagation & multi-handler keyboard events", () => {
  const host = new MockNode("div");
  const received = [];
  const vnode = {
    tag: "Element",
    val: {
      tag: "svg",
      attrs: [{ name: "viewBox", value: "0 0 640 205" }],
      children: [
        {
          tag: "Element",
          val: {
            tag: "g",
            key: "NVDA",
            attrs: [{ name: "role", value: "button" }],
            events: [
              { name: "keydown", key: "Enter", prevent_default: false, msg: { tag: "Select", val: "NVDA" } },
              { name: "keydown", key: " ", prevent_default: true, msg: { tag: "NoOp" } },
            ],
            children: [
              { tag: "Element", val: { tag: "circle", attrs: [{ name: "r", value: "10" }], children: [] } },
            ],
          },
        },
      ],
    },
  };

  const svgDom = patchNode(host, null, null, vnode, false, (m) => received.push(m));
  assert.equal(svgDom.namespaceURI, "http://www.w3.org/2000/svg");
  assert.equal(svgDom.getAttribute("viewBox"), "0 0 640 205");
  const gDom = svgDom.childNodes[0];
  assert.equal(gDom.namespaceURI, "http://www.w3.org/2000/svg");
  assert.equal(gDom.childNodes[0].namespaceURI, "http://www.w3.org/2000/svg");
  assert.equal(gDom.listeners.get("keydown").size, 1, "single DOM listener handles multiple key rules");

  let prevented = false;
  gDom.dispatchEvent({ type: "keydown", key: "Enter", preventDefault: () => { prevented = true; } });
  assert.equal(prevented, false);
  gDom.dispatchEvent({ type: "keydown", key: " ", preventDefault: () => { prevented = true; } });
  assert.equal(prevented, true);
  assert.deepEqual(received, [{ tag: "Select", val: "NVDA" }, { tag: "NoOp" }]);
});

test("RocElement mounts into first-child Light DOM, diffs WS subscriptions, and dispatches CustomEvents", async () => {
  createdSockets.length = 0;

  class DemoElement extends RocElement {
    rocConfig = {
      dom: "light",
      mount: "first-child",
      init: (attrs) => {
        const t = attrs.find((a) => a.name === "ticket")?.value ?? "";
        return [{ ticket: t, label: "init" }, []];
      },
      update: (model, msg) => {
        if (msg.tag === "AttrChanged" && msg.val[0] === "ticket") {
          return [{ ...model, ticket: msg.val[1] }, []];
        }
        if (msg.tag === "AttrChanged" && msg.val[0] === "label") {
          return [{ ...model, label: msg.val[1] }, []];
        }
        if (msg.tag === "WsClosed") {
          return [model, [{ tag: "DispatchEvent", val: { name: "ticket-expired", detail_json: "{\"reason\":\"closed\"}", bubbles: true } }]];
        }
        return [model, []];
      },
      subscriptions: (model) =>
        model.ticket ? [{ tag: "Ws", val: { id: "main", url: `/ws/flight?ticket=${model.ticket}`, binary: true } }] : [],
      view: (model) => ({
        tag: "Element",
        val: { tag: "span", attrs: [], children: [{ tag: "Text", val: `${model.ticket}:${model.label}` }] },
      }),
    };
  }

  const el = new DemoElement();
  const mountDiv = new MockNode("div");
  el.appendChild(mountDiv);
  el.setAttribute("ticket", "tkt_1");
  el.connectedCallback();

  assert.equal(mountDiv.childNodes[0].childNodes[0].textContent, "tkt_1:init");
  assert.equal(createdSockets.length, 1);
  assert.equal(createdSockets[0].url, "ws://127.0.0.1:3000/ws/flight?ticket=tkt_1");
  assert.equal(createdSockets[0].binaryType, "arraybuffer");

  // Changing non-subscription attribute does NOT reconnect WebSocket!
  el.attributeChangedCallback("label", "init", "updated");
  await Promise.resolve();
  assert.equal(createdSockets.length, 1);
  assert.equal(createdSockets[0].closed, false);
  assert.equal(mountDiv.childNodes[0].childNodes[0].textContent, "tkt_1:updated");

  // Changing ticket closes old WS and opens new WS.
  el.attributeChangedCallback("ticket", "tkt_1", "tkt_2");
  await Promise.resolve();
  assert.equal(createdSockets.length, 2);
  assert.equal(createdSockets[0].closed, true);
  assert.equal(createdSockets[1].url, "ws://127.0.0.1:3000/ws/flight?ticket=tkt_2");

  // Premature WS close dispatches CustomEvent with parsed JSON detail.
  createdSockets[1].onclose({ code: 1006 });
  assert.equal(el.dispatched.length, 1);
  assert.equal(el.dispatched[0].type, "ticket-expired");
  assert.deepEqual(el.dispatched[0].detail, { reason: "closed" });

  // Disconnect closes active WebSocket cleanly.
  el.disconnectedCallback();
  assert.equal(createdSockets[1].closed, true);
});

test("Mount slot preserves third-party DOM across re-renders and runs Effect/Debounce/StorageGet", async () => {
  const storage = new Map([["sql_draft", "SELECT 42"]]);
  globalThis.localStorage = {
    getItem: (k) => (storage.has(k) ? storage.get(k) : null),
    setItem: (k, v) => storage.set(k, String(v)),
  };

  const events = [];
  let mountedNode = null;
  let injectedChild = null;

  class ThirdPartyHostElement extends RocElement {
    rocConfig = {
      dom: "light",
      mount: "first-child",
      init: () => [
        { count: 0, draft: "", debounced: 0, destroyed: false },
        [{ tag: "StorageGet", val: { id: "draft", key: "sql_draft" } }],
      ],
      update: (model, msg) => {
        if (msg.tag === "StorageLoaded" && msg.val[0] === "draft" && msg.val[1].tag === "Ok") {
          return [{ ...model, draft: msg.val[1].val }, []];
        }
        if (msg.tag === "Mounted") {
          const [id, el] = msg.val;
          mountedNode = el;
          return [
            model,
            [
              {
                tag: "Effect",
                val: (dispatch) => {
                  events.push(`mounted:${id}`);
                  // Simulate AG Grid / CodeMirror populating its own DOM inside the Mount slot.
                  injectedChild = document.createElement("div");
                  injectedChild.setAttribute("class", "third-party-widget");
                  el.appendChild(injectedChild);
                  dispatch({ tag: "Bump" });
                },
              },
            ],
          ];
        }
        if (msg.tag === "Bump") {
          return [
            { ...model, count: model.count + 1 },
            [{ tag: "Debounce", val: { id: "save", ms: 20, msg: { tag: "DebouncedSave" } } }],
          ];
        }
        if (msg.tag === "DebouncedSave") {
          events.push("debounced-save");
          return [{ ...model, debounced: model.debounced + 1 }, []];
        }
        if (msg.tag === "Unmounted") {
          return [
            { ...model, destroyed: true },
            [{ tag: "Effect", val: () => events.push(`unmounted:${msg.val}`) }],
          ];
        }
        return [model, []];
      },
      view: (model) => ({
        tag: "Element",
        val: {
          tag: "div",
          attrs: [{ name: "data-count", value: String(model.count) }],
          children: [
            { tag: "Element", val: { tag: "span", attrs: [], children: [{ tag: "Text", val: model.draft }] } },
            { tag: "Mount", val: { id: "editor", tag: "div", attrs: [{ name: "class", value: "cm-slot" }] } },
          ],
        },
      }),
    };
  }

  const host = new ThirdPartyHostElement();
  const mountDiv = new MockNode("div");
  host.appendChild(mountDiv);
  host.connectedCallback();

  // Wait for microtasks (Mounted + StorageLoaded + Bump re-render).
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();

  assert.ok(mountedNode, "Mount element passed to Mounted msg");
  assert.equal(mountedNode.getAttribute("data-roc-mount"), "editor");
  assert.equal(mountedNode.getAttribute("data-ignore"), "");
  assert.equal(mountedNode.getAttribute("data-ignore-morph"), "");
  assert.equal(mountDiv.childNodes[0].getAttribute("data-count"), "1");
  assert.equal(mountDiv.childNodes[0].childNodes[0].childNodes[0].textContent, "SELECT 42");
  // Third-party DOM inside Mount slot was NOT wiped by the re-render!
  assert.equal(mountedNode.childNodes.length, 1);
  assert.equal(mountedNode.childNodes[0], injectedChild);

  // Trigger rapid Bump again — Debounce should coalesce into a single DebouncedSave!
  host.dispatch({ tag: "Bump" });
  await new Promise((r) => setTimeout(r, 45));
  assert.equal(events.filter((e) => e === "debounced-save").length, 1);

  // Disconnecting runs Unmounted cleanup Effect cleanly.
  host.disconnectedCallback();
  assert.ok(events.includes("mounted:editor"));
  assert.ok(events.includes("unmounted:editor"));
});

test("DOM props binding and custom event handler extractors support third-party Web Components", () => {
  const host = new MockNode("div");
  const received = [];

  const mkSelect = (open, val) => ({
    tag: "Element",
    val: {
      tag: "wa-dialog",
      attrs: [{ name: "label", value: "Settings" }],
      props: [
        { name: "open", value: open },
        { name: "value", value: val },
      ],
      events: [
        {
          name: "wa-change",
          handler: (ev) => ({ tag: "Changed", val: ev?.target?.value ?? "" }),
        },
      ],
      children: [],
    },
  });

  const v1 = mkSelect(true, "NVDA");
  const dom = patchNode(host, null, null, v1, false, (m) => received.push(m));
  assert.equal(dom.open, true);
  assert.equal(dom.value, "NVDA");

  dom.dispatchEvent({ type: "wa-change", target: { value: "AAPL" } });
  assert.deepEqual(received, [{ tag: "Changed", val: "AAPL" }]);

  const v2 = mkSelect(false, "AAPL");
  patchNode(host, dom, v1, v2, false, (m) => received.push(m));
  assert.equal(dom.open, false);
  assert.equal(dom.value, "AAPL");
});

test("RocElement manages Sse and WindowEvent subscriptions and cleans up on disconnect", () => {
  const sources = [];
  globalThis.EventSource = class MockEventSource {
    constructor(url) {
      this.url = url;
      this.closed = false;
      sources.push(this);
    }
    close() { this.closed = true; }
  };
  const winListeners = new Map();
  globalThis.window = {
    addEventListener: (name, fn) => {
      const s = winListeners.get(name) ?? new Set();
      s.add(fn);
      winListeners.set(name, s);
    },
    removeEventListener: (name, fn) => winListeners.get(name)?.delete(fn),
  };

  const log = [];
  class BusElement extends RocElement {
    rocConfig = {
      dom: "light",
      mount: "self",
      init: () => [{}, []],
      update: (m, msg) => {
        log.push(msg);
        return [m, []];
      },
      subscriptions: () => [
        { tag: "Sse", val: { id: "mkt", url: "/sse/market" } },
        { tag: "WindowEvent", val: { id: "sql", name: "sql-run" } },
      ],
      view: () => ({ tag: "Text", val: "ok" }),
    };
  }

  const el = new BusElement();
  el.connectedCallback();
  assert.equal(sources.length, 1);
  assert.equal(sources[0].url, "/sse/market");

  sources[0].onmessage({ data: "{\"uptime\":5}" });
  for (const fn of winListeners.get("sql-run")) {
    fn({ detail: { sql: "SELECT * FROM trades" } });
  }
  assert.deepEqual(log, [
    { tag: "SseMessage", val: ["mkt", "{\"uptime\":5}"] },
    { tag: "WindowEvent", val: ["sql", "{\"sql\":\"SELECT * FROM trades\"}"] },
  ]);

  el.disconnectedCallback();
  assert.equal(sources[0].closed, true);
  assert.equal(winListeners.get("sql-run").size, 0);
});

test("Shadow DOM adopts registered CSSStyleSheets and preserves URL <link> fallback", () => {
  const prevCssStyleSheet = globalThis.CSSStyleSheet;
  try {
    globalThis.CSSStyleSheet = class MockCSSStyleSheet {
      constructor() {
        this.cssText = "";
      }
      replaceSync(css) {
        this.cssText = String(css);
      }
    };

    const baseSheet = registerSharedStylesheet("rf-base", ":host { display: block; }");
    assert.ok(baseSheet instanceof globalThis.CSSStyleSheet);
    assert.equal(baseSheet.cssText, ":host { display: block; }");
    assert.equal(getSharedStylesheet("rf-base"), baseSheet);

    class ShadowCardElement extends RocElement {
      constructor() {
        super("RF-CARD");
      }
      rocConfig = {
        dom: "shadow",
        mount: "self",
        stylesheets: ["rf-base", "/static/dist/widget.css"],
        init: () => [{ text: "hello" }, []],
        update: (m) => [m, []],
        view: (m) => ({
          tag: "Element",
          val: { tag: "section", attrs: [], children: [{ tag: "Text", val: m.text }] },
        }),
      };
    }

    const el = new ShadowCardElement();
    el.connectedCallback();

    assert.ok(el.shadowRoot, "shadow root attached");
    assert.equal(el.shadowRoot.adoptedStyleSheets.length, 1);
    assert.equal(el.shadowRoot.adoptedStyleSheets[0], baseSheet);

    const link = el.shadowRoot.childNodes.find((n) => n.tagName === "link");
    assert.ok(link, "URL stylesheet fallback <link> injected and preserved after render");
    assert.equal(link.getAttribute("rel"), "stylesheet");
    assert.equal(link.getAttribute("href"), "/static/dist/widget.css");

    const section = el.shadowRoot.childNodes.find((n) => n.tagName === "section");
    assert.ok(section);
    assert.equal(section.childNodes[0].textContent, "hello");
  } finally {
    globalThis.CSSStyleSheet = prevCssStyleSheet;
    globalThis.__rocForgeSheets?.delete("rf-base");
  }
});

test("DispatchEvent sets composed: true when bubbles: true and false otherwise", () => {
  class EventEmitterElement extends RocElement {
    rocConfig = {
      dom: "shadow",
      mount: "self",
      init: () => [
        {},
        [
          { tag: "DispatchEvent", val: { name: "rf-bubble", detail_json: "{\"ok\":true}", bubbles: true } },
          { tag: "DispatchEvent", val: { name: "rf-local", detail_json: "\"hi\"", bubbles: false } },
        ],
      ],
      update: (m) => [m, []],
      view: () => ({ tag: "Text", val: "ready" }),
    };
  }

  const el = new EventEmitterElement();
  el.connectedCallback();

  assert.equal(el.dispatched.length, 2);
  assert.equal(el.dispatched[0].type, "rf-bubble");
  assert.equal(el.dispatched[0].bubbles, true);
  assert.equal(el.dispatched[0].composed, true);
  assert.deepEqual(el.dispatched[0].detail, { ok: true });

  assert.equal(el.dispatched[1].type, "rf-local");
  assert.equal(el.dispatched[1].bubbles, false);
  assert.equal(el.dispatched[1].composed, false);
  assert.equal(el.dispatched[1].detail, "hi");
});

test("Error boundary catches init, update, view, and subscriptions failures without throwing", async () => {
  // 1. init phase
  class BrokenInitElement extends RocElement {
    constructor() {
      super("BROKEN-INIT");
    }
    rocConfig = {
      dom: "shadow",
      mount: "self",
      init: () => {
        throw new Error("init boom");
      },
      update: (m) => [m, []],
      view: () => ({ tag: "Text", val: "never" }),
    };
  }

  const initEl = new BrokenInitElement();
  assert.doesNotThrow(() => initEl.connectedCallback());
  const initFallback = initEl.shadowRoot.childNodes.find(
    (n) => n.getAttribute("class") === "roc-error-boundary",
  );
  assert.ok(initFallback);
  assert.equal(initFallback.getAttribute("role"), "alert");
  assert.equal(initFallback.getAttribute("data-phase"), "init");
  assert.equal(initFallback.childNodes[0].tagName, "p");
  assert.match(initFallback.childNodes[0].textContent, /init boom/);
  assert.equal(initEl.dispatched.length, 1);
  assert.equal(initEl.dispatched[0].type, "roc-forge.component.error");
  assert.equal(initEl.dispatched[0].bubbles, true);
  assert.equal(initEl.dispatched[0].composed, true);
  assert.deepEqual(initEl.dispatched[0].detail, {
    tag: "broken-init",
    phase: "init",
    message: "init boom",
  });

  // 2. update phase
  class BrokenUpdateElement extends RocElement {
    constructor() {
      super("BROKEN-UPDATE");
    }
    rocConfig = {
      dom: "light",
      mount: "self",
      init: () => [{ ok: true }, []],
      update: () => {
        throw new Error("update boom");
      },
      view: () => ({ tag: "Text", val: "healthy" }),
    };
  }

  const updEl = new BrokenUpdateElement();
  updEl.connectedCallback();
  assert.doesNotThrow(() => updEl.dispatch({ tag: "Crash" }));
  const updFallback = updEl.childNodes.find(
    (n) => n.getAttribute("class") === "roc-error-boundary",
  );
  assert.ok(updFallback);
  assert.equal(updFallback.getAttribute("role"), "alert");
  assert.equal(updFallback.getAttribute("data-phase"), "update");
  assert.equal(updEl.dispatched.length, 1);
  assert.equal(updEl.dispatched[0].type, "roc-forge.component.error");
  assert.deepEqual(updEl.dispatched[0].detail, {
    tag: "broken-update",
    phase: "update",
    message: "update boom",
  });

  // 3. view phase (during microtask re-render)
  class BrokenViewElement extends RocElement {
    constructor() {
      super("BROKEN-VIEW");
    }
    rocConfig = {
      dom: "light",
      mount: "self",
      init: () => [{ fail: false }, []],
      update: () => [{ fail: true }, []],
      view: (m) => {
        if (m.fail) throw new Error("view boom");
        return { tag: "Text", val: "ok" };
      },
    };
  }

  const viewEl = new BrokenViewElement();
  viewEl.connectedCallback();
  assert.equal(viewEl.childNodes[0].textContent, "ok");
  viewEl.dispatch({ tag: "BreakView" });
  await Promise.resolve();
  const viewFallback = viewEl.childNodes.find(
    (n) => n.getAttribute("class") === "roc-error-boundary",
  );
  assert.ok(viewFallback);
  assert.equal(viewFallback.getAttribute("role"), "alert");
  assert.equal(viewFallback.getAttribute("data-phase"), "view");
  assert.equal(viewEl.dispatched.length, 1);
  assert.equal(viewEl.dispatched[0].type, "roc-forge.component.error");
  assert.equal(viewEl.dispatched[0].bubbles, true);
  assert.equal(viewEl.dispatched[0].composed, true);
  assert.deepEqual(viewEl.dispatched[0].detail, {
    tag: "broken-view",
    phase: "view",
    message: "view boom",
  });

  // 4. subscriptions phase
  class BrokenSubsElement extends RocElement {
    constructor() {
      super("BROKEN-SUBS");
    }
    rocConfig = {
      dom: "light",
      mount: "self",
      init: () => [{}, []],
      update: (m) => [m, []],
      subscriptions: () => {
        throw new Error("subs boom");
      },
      view: () => ({ tag: "Text", val: "ok" }),
    };
  }

  const subsEl = new BrokenSubsElement();
  assert.doesNotThrow(() => subsEl.connectedCallback());
  const subsFallback = subsEl.childNodes.find(
    (n) => n.getAttribute("class") === "roc-error-boundary",
  );
  assert.ok(subsFallback);
  assert.equal(subsFallback.getAttribute("data-phase"), "subscriptions");
  assert.equal(subsEl.dispatched[0].type, "roc-forge.component.error");
  assert.deepEqual(subsEl.dispatched[0].detail, {
    tag: "broken-subs",
    phase: "subscriptions",
    message: "subs boom",
  });
});
