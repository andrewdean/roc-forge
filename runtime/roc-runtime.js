// Zero-dependency Roc 0.1.0 runtime for browser & Node native ESM (.js).

const UTF8_ENC = new TextEncoder();
const UTF8_DEC_FATAL = new TextDecoder("utf-8", { fatal: true });
const UTF8_DEC_LOSSY = new TextDecoder("utf-8", { fatal: false });
const U64_MASK = 0xffffffffffffffffn;
const U32_MASK = 0xffffffffn;
const U8_MASK = 0xffn;

export function ok(val) {
  return { tag: "Ok", val };
}

export function err(val) {
  return { tag: "Err", val };
}

export function eq(a, b) {
  if (Object.is(a, b)) return true;
  if (a == null || b == null) return false;
  if (typeof a !== typeof b) return false;
  if (a instanceof Uint8Array && b instanceof Uint8Array) {
    if (a.byteLength !== b.byteLength) return false;
    for (let i = 0; i < a.byteLength; i++) {
      if (a[i] !== b[i]) return false;
    }
    return true;
  }
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (!eq(a[i], b[i])) return false;
    }
    return true;
  }
  if (typeof a === "object" && typeof b === "object") {
    const ka = Object.keys(a);
    const kb = Object.keys(b);
    if (ka.length !== kb.length) return false;
    for (let i = 0; i < ka.length; i++) {
      const k = ka[i];
      if (!Object.prototype.hasOwnProperty.call(b, k)) return false;
      if (!eq(a[k], b[k])) return false;
    }
    return true;
  }
  return false;
}

// --- Str ---

export function strTrim(s) { return s.trim(); }
export function strIsEmpty(s) { return s.length === 0; }
export function strStartsWith(s, prefix) { return s.startsWith(prefix); }
export function strEndsWith(s, suffix) { return s.endsWith(suffix); }
export function strContains(s, needle) { return s.includes(needle); }
export function strDropPrefix(s, prefix) { return s.startsWith(prefix) ? s.slice(prefix.length) : s; }
export function strDropSuffix(s, suffix) {
  return suffix.length > 0 && s.endsWith(suffix) ? s.slice(0, s.length - suffix.length) : s;
}
export function strReplaceEach(s, from, to) { return from.length === 0 ? s : s.split(from).join(to); }
export function strSplitOn(s, sep) { return sep.length === 0 ? [s] : s.split(sep); }
export function strJoinWith(parts, sep) { return parts.join(sep); }
export function strConcat(a, b) { return a + b; }
export function strToLowercase(s) { return s.toLowerCase(); }
export function strToUppercase(s) { return s.toUpperCase(); }
export function strEncodeUriComponent(s) { return encodeURIComponent(s); }
export function strCompare(a, b) {
  const cmp = a.localeCompare(b);
  return { tag: cmp < 0 ? "LT" : cmp > 0 ? "GT" : "EQ" };
}
export function strToUtf8(s) { return Array.from(UTF8_ENC.encode(s)); }
export function strCountUtf8Bytes(s) { return UTF8_ENC.encode(s).byteLength; }

export function strFromUtf8(bytes) {
  try {
    const view = bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
    return ok(UTF8_DEC_FATAL.decode(view));
  } catch {
    return err({ tag: "BadUtf8" });
  }
}

export function strFromUtf8Lossy(bytes) {
  const view = bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
  return UTF8_DEC_LOSSY.decode(view);
}

export function strToF64(s) {
  const trimmed = s.trim();
  if (trimmed.length === 0) return err({ tag: "InvalidNumStr" });
  const n = Number(trimmed);
  return Number.isFinite(n) ? ok(n) : err({ tag: "InvalidNumStr" });
}

export function strToU64(s) {
  const trimmed = s.trim();
  if (!/^\d+$/.test(trimmed)) return err({ tag: "InvalidNumStr" });
  const n = Number(trimmed);
  return Number.isSafeInteger(n) && n >= 0 ? ok(n) : err({ tag: "InvalidNumStr" });
}

export function strToI64(s) {
  const trimmed = s.trim();
  if (!/^-?\d+$/.test(trimmed)) return err({ tag: "InvalidNumStr" });
  const n = Number(trimmed);
  return Number.isSafeInteger(n) ? ok(n) : err({ tag: "InvalidNumStr" });
}

// --- List ---

export function listLen(xs) { return xs.length; }
export function listLenBigInt(xs) { return BigInt(xs.length); }
export function listIsEmpty(xs) { return xs.length === 0; }
export function listGet(xs, index) {
  const i = Number(index);
  return i >= 0 && i < xs.length ? ok(xs[i]) : err({ tag: "OutOfBounds" });
}
export function listFirst(xs) { return xs.length > 0 ? ok(xs[0]) : err({ tag: "ListWasEmpty" }); }
export function listLast(xs) { return xs.length > 0 ? ok(xs[xs.length - 1]) : err({ tag: "ListWasEmpty" }); }
export function listAppend(xs, item) { return [...xs, item]; }
export function listPrepend(xs, item) { return [item, ...xs]; }
export function listConcat(a, b) { return [...a, ...b]; }
export function listMap(xs, fn) { return xs.map(fn); }
export function listMapWithIndex(xs, fn) { return xs.map((x, idx) => fn(x, idx)); }
export function listKeepIf(xs, pred) { return xs.filter(pred); }
export function listDropIf(xs, pred) { return xs.filter((x) => !pred(x)); }
export function listFold(xs, initial, fn) {
  let acc = initial;
  for (let i = 0; i < xs.length; i++) acc = fn(acc, xs[i]);
  return acc;
}
export function listFoldRev(xs, initial, fn) {
  let acc = initial;
  for (let i = xs.length - 1; i >= 0; i--) acc = fn(acc, xs[i]);
  return acc;
}
export function listAny(xs, pred) { return xs.some(pred); }
export function listAll(xs, pred) { return xs.every(pred); }
export function listFindFirst(xs, pred) {
  for (let i = 0; i < xs.length; i++) {
    if (pred(xs[i])) return ok(xs[i]);
  }
  return err({ tag: "NotFound" });
}
export function listReverse(xs) { return [...xs].reverse(); }
export function listSublist(xs, bounds) {
  const start = Math.max(0, Number(bounds.start));
  const len = Math.max(0, Number(bounds.len));
  return xs.slice(start, start + len);
}
export function listTakeFirst(xs, n) { return xs.slice(0, Math.max(0, Number(n))); }
export function listDropFirst(xs, n) { return xs.slice(Math.max(0, Number(n))); }
export function listSortWith(xs, cmp) {
  return [...xs].sort((a, b) => {
    const res = cmp(a, b);
    const tag = typeof res === "string" ? res : res.tag;
    return tag === "LT" ? -1 : tag === "GT" ? 1 : 0;
  });
}
export function listWithCapacity(_cap) { return []; }
export function listRepeat(value, count) {
  const n = Math.max(0, Number(count));
  return Array.from({ length: n }, () => value);
}
export function listContains(xs, target) {
  for (let i = 0; i < xs.length; i++) {
    if (eq(xs[i], target)) return true;
  }
  return false;
}

// --- Try ---

export function tryMapOk(r, fn) { return r.tag === "Ok" ? ok(fn(r.val)) : r; }
export function tryMapErr(r, fn) { return r.tag === "Err" ? err(fn(r.val)) : r; }
export function tryWithDefault(r, fallback) { return r.tag === "Ok" ? r.val : fallback; }
export function tryIsOk(r) { return r.tag === "Ok"; }
export function tryIsErr(r) { return r.tag === "Err"; }

// --- Num ---

export function numToStr(n) { return String(n); }
export function toU8Wrap(n) { return Number(BigInt(Math.trunc(Number(n))) & U8_MASK); }
export function toU32Wrap(n) {
  const b = typeof n === "bigint" ? n : BigInt(Math.trunc(n));
  return Number(b & U32_MASK);
}
export function toU64(n) { return typeof n === "bigint" ? Number(n & U64_MASK) : Math.trunc(n); }
export function toI64Trunc(n) { return typeof n === "bigint" ? Number(n) : Math.trunc(n); }
export function toU64BigInt(n) {
  const b = typeof n === "bigint" ? n : BigInt(Math.trunc(n));
  return b & U64_MASK;
}
export function toF64(n) { return Number(n); }
export function intDiv(a, b) {
  return typeof a === "bigint" || typeof b === "bigint" ? BigInt(a) / BigInt(b) : Math.trunc(a / b);
}
export function u64ShlWrap(val, shift) {
  const s = BigInt(Number(shift) & 63);
  const res = ((BigInt(val) & U64_MASK) << s) & U64_MASK;
  return typeof val === "bigint" ? res : Number(res);
}
export function u64ShrZfWrap(val, shift) {
  const s = BigInt(Number(shift) & 63);
  const res = (BigInt(val) & U64_MASK) >> s;
  return typeof val === "bigint" ? res : Number(res);
}
export function u64BitOr(a, b) {
  const res = ((BigInt(a) & U64_MASK) | (BigInt(b) & U64_MASK)) & U64_MASK;
  return typeof a === "bigint" || typeof b === "bigint" ? res : Number(res);
}
export function u64BitAnd(a, b) {
  const res = ((BigInt(a) & U64_MASK) & (BigInt(b) & U64_MASK)) & U64_MASK;
  return typeof a === "bigint" || typeof b === "bigint" ? res : Number(res);
}
export function u64BitXor(a, b) {
  const res = ((BigInt(a) & U64_MASK) ^ (BigInt(b) & U64_MASK)) & U64_MASK;
  return typeof a === "bigint" || typeof b === "bigint" ? res : Number(res);
}
export function numAbs(n) { return Math.abs(n); }
export function numMin(a, b) { return Math.min(a, b); }
export function numMax(a, b) { return Math.max(a, b); }
export function numRound(n) { return Math.round(n); }
export function numFloor(n) { return Math.floor(n); }
export function numCeiling(n) { return Math.ceil(n); }
export function numSqrt(n) { return Math.sqrt(n); }
export function numToFixed(n, digits) { return Number(n).toFixed(Number(digits)); }
export function numCompare(a, b) { return { tag: a < b ? "LT" : a > b ? "GT" : "EQ" }; }

// --- Bytes ---

export function bytesEmpty() { return new Uint8Array(0); }
export function bytesLen(b) { return b instanceof Uint8Array ? b.byteLength : b.length; }
export function bytesGet(b, index) {
  const i = Number(index);
  const len = b instanceof Uint8Array ? b.byteLength : b.length;
  return i >= 0 && i < len ? ok(b[i]) : err({ tag: "OutOfBounds" });
}
export function bytesSubarray(b, start) { return b.subarray(Number(start)); }
export function bytesSlice(b, start, end) { return b.subarray(Number(start), Number(end)); }
export function bytesReadU32Le(b, offset) {
  const off = Number(offset);
  if (off < 0 || off + 4 > b.byteLength) return err({ tag: "OutOfBounds" });
  const view = new DataView(b.buffer, b.byteOffset + off, 4);
  return ok(view.getUint32(0, true));
}

// --- Js Interop Helpers ---

export function jsFromNullable(val) {
  return val == null ? err({ tag: "Null" }) : ok(val);
}
export function jsIsNull(val) { return val == null; }
export function jsTryCall(fn) {
  try {
    return ok(fn({}));
  } catch (e) {
    return err({ tag: "JsError", val: e instanceof Error ? e.message : String(e) });
  }
}
export function jsTryCall1(fn, arg) {
  try {
    return ok(fn(arg));
  } catch (e) {
    return err({ tag: "JsError", val: e instanceof Error ? e.message : String(e) });
  }
}
export function jsToF64(val) {
  if (val != null && typeof val === "object" && val.tag === "NumVal") return Number(val.val);
  return Number(val ?? 0);
}
export function jsToF64Try(val) {
  if (val != null && typeof val === "object" && val.tag === "NumVal") {
    const n = Number(val.val);
    return Number.isFinite(n) ? ok(n) : err({ tag: "NotANumber" });
  }
  if (val == null || typeof val === "boolean") return err({ tag: "NotANumber" });
  const n = Number(val);
  return Number.isFinite(n) ? ok(n) : err({ tag: "NotANumber" });
}
export function jsToU64(val) {
  const raw = val != null && typeof val === "object" && val.tag === "NumVal" ? val.val : val;
  const n = Number(raw);
  return Number.isFinite(n) && n >= 0 ? Math.trunc(n) : 0;
}
export function jsToStr(val) {
  if (val != null && typeof val === "object" && val.tag === "StrVal") return String(val.val);
  return val == null ? "" : String(val);
}
export function jsIdentity(val) { return val; }
export function jsEventTargetValue(ev) {
  const v = ev?.target?.value;
  return v == null ? "" : String(v);
}
export function jsEventTargetChecked(ev) { return Boolean(ev?.target?.checked); }
export function jsEventDetail(ev) { return ev?.detail; }
export function jsEventDetailStr(ev, key) {
  const d = ev?.detail;
  return d != null && typeof d === "object" && typeof d[key] === "string"
    ? ok(d[key])
    : err({ tag: "Missing" });
}
export function jsEventScrollTop(ev) {
  const v = Number(ev?.currentTarget?.scrollTop ?? ev?.target?.scrollTop ?? 0);
  return Number.isFinite(v) && v > 0 ? Math.round(v) : 0;
}
export function jsEventClientHeight(ev) {
  const v = Number(ev?.currentTarget?.clientHeight ?? ev?.target?.clientHeight ?? 0);
  return Number.isFinite(v) && v > 0 ? Math.round(v) : 0;
}
export function jsEventScrollHeight(ev) {
  const v = Number(ev?.currentTarget?.scrollHeight ?? ev?.target?.scrollHeight ?? 0);
  return Number.isFinite(v) && v > 0 ? Math.round(v) : 0;
}
export function jsEventCurrentTarget(ev) {
  return ev?.currentTarget ?? ev?.target ?? null;
}
export function jsSetScrollTop(el, top) {
  if (el != null && typeof el === "object" && "scrollTop" in el) {
    el.scrollTop = Number(top) || 0;
  }
  return {};
}
export function jsSetDocAttr(name, value) {
  if (typeof document !== "undefined" && document.documentElement) {
    document.documentElement.setAttribute(name, value);
  }
  return {};
}
export function jsToggleDocClass(className, enabled) {
  if (typeof document !== "undefined" && document.documentElement?.classList) {
    document.documentElement.classList.toggle(className, Boolean(enabled));
  }
  return {};
}
export function jsHotReloadCss(pathPrefix, version) {
  if (typeof document === "undefined") return {};
  const links = Array.from(document.querySelectorAll('link[rel="stylesheet"]'));
  for (let i = 0; i < links.length; i++) {
    const oldLink = links[i];
    const rawHref = oldLink.getAttribute("href") ?? "";
    const cleanPath = rawHref.split("?")[0] ?? "";
    if (pathPrefix.length > 0 && cleanPath !== pathPrefix && !cleanPath.endsWith(pathPrefix)) {
      continue;
    }
    const nextLink = oldLink.cloneNode(false);
    nextLink.setAttribute("href", `${cleanPath}?v=${encodeURIComponent(version)}`);
    nextLink.addEventListener("load", () => oldLink.remove());
    nextLink.addEventListener("error", () => nextLink.remove());
    oldLink.parentNode?.insertBefore(nextLink, oldLink.nextSibling);
  }
  if (document.documentElement) {
    document.documentElement.setAttribute("data-css-hmr-v", version);
  }
  return {};
}
export function jsReloadPage() {
  if (typeof location !== "undefined") location.reload();
  return {};
}
export function jsRoundU64(n) { return Math.max(0, Math.round(n)); }
export function jsDateIso(ms) { return new Date(Number(ms)).toISOString(); }
export function jsAsList(val) {
  if (val == null) return [];
  return Array.isArray(val) ? val : Array.from(val);
}
export function jsGetProp(obj, key) {
  if (obj != null && typeof obj === "object" && key in obj && obj[key] !== undefined) {
    return ok(obj[key]);
  }
  return err({ tag: "Missing" });
}
export function jsObjectFromPairs(pairs) {
  const out = {};
  for (let i = 0; i < pairs.length; i++) out[pairs[i][0]] = pairs[i][1];
  return out;
}

// --- Json ---

export function jsonParse(raw) {
  try {
    return ok(JSON.parse(raw));
  } catch (e) {
    return err({ tag: "InvalidJson", val: e instanceof Error ? e.message : String(e) });
  }
}
export function jsonStringify(val) { return JSON.stringify(val); }
function _jsonObj(rawOrObj) {
  if (typeof rawOrObj === "string") {
    try { return JSON.parse(rawOrObj); } catch { return null; }
  }
  return rawOrObj && typeof rawOrObj === "object" ? rawOrObj : null;
}
export function jsonStrAt(rawOrObj, key) {
  const obj = _jsonObj(rawOrObj);
  if (!obj || !(key in obj) || obj[key] == null) return "";
  const v = obj[key];
  return typeof v === "string" ? v : JSON.stringify(v);
}
export function jsonBoolAt(rawOrObj, key) {
  const obj = _jsonObj(rawOrObj);
  return Boolean(obj && obj[key]);
}
export function jsonArrayAt(rawOrObj, key) {
  const obj = _jsonObj(rawOrObj);
  return obj && Array.isArray(obj[key]) ? obj[key] : [];
}
export function jsonGetStr(obj, key) {
  return obj != null && typeof obj === "object" && typeof obj[key] === "string"
    ? ok(obj[key])
    : err({ tag: "Missing" });
}
export function jsonGetF64(obj, key) {
  return obj != null && typeof obj === "object" && typeof obj[key] === "number" && Number.isFinite(obj[key])
    ? ok(obj[key])
    : err({ tag: "Missing" });
}
export function jsonGetU64(obj, key) {
  return obj != null && typeof obj === "object" && typeof obj[key] === "number" && Number.isFinite(obj[key]) && obj[key] >= 0
    ? ok(Math.trunc(obj[key]))
    : err({ tag: "Missing" });
}
export function jsonGetBool(obj, key) {
  return obj != null && typeof obj === "object" && typeof obj[key] === "boolean"
    ? ok(obj[key])
    : err({ tag: "Missing" });
}
export function jsonGetDict(obj, key) {
  if (obj != null && typeof obj === "object") {
    const v = obj[key];
    if (v != null && typeof v === "object" && !Array.isArray(v)) return ok(v);
  }
  return err({ tag: "Missing" });
}
export function jsonGetList(obj, key) {
  return obj != null && typeof obj === "object" && Array.isArray(obj[key])
    ? ok(obj[key])
    : err({ tag: "Missing" });
}

// --- Intl Number Formatting ---

const INT_FMT = new Intl.NumberFormat("en-US", { maximumFractionDigits: 0 });
const COMPACT_FMT = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 2 });
const USD_FMT = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});
const COMPACT_USD_FMT = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  notation: "compact",
  maximumFractionDigits: 2,
});

export function intlFormatInt(n) { return INT_FMT.format(Math.round(Number(n))); }
export function intlFormatCompact(n) { return COMPACT_FMT.format(Number(n)); }
export function intlFormatUsd(n) { return USD_FMT.format(Number(n)); }
export function intlFormatCompactUsd(n) { return COMPACT_USD_FMT.format(Number(n)); }
export function intlFormatDec(n, decimals) {
  const d = Math.max(0, Math.trunc(Number(decimals)));
  return Number(n).toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
}

// --- Dict ---

export function dictEmpty() { return {}; }
export function dictGet(d, key) {
  return d != null && Object.prototype.hasOwnProperty.call(d, key)
    ? ok(d[key])
    : err({ tag: "KeyNotFound" });
}
export function dictInsert(d, key, val) { return { ...d, [key]: val }; }
export function dictRemove(d, key) {
  const next = { ...d };
  delete next[key];
  return next;
}
export function dictKeys(d) { return d == null ? [] : Object.keys(d); }
export function dictValues(d) { return d == null ? [] : Object.values(d); }
export function dictEntries(d) { return d == null ? [] : Object.entries(d); }
export function dictFromList(pairs) { return jsObjectFromPairs(pairs); }
export function dictFromJson(raw) {
  try {
    const v = JSON.parse(raw);
    return v != null && typeof v === "object" && !Array.isArray(v)
      ? ok(v)
      : err({ tag: "InvalidJson" });
  } catch {
    return err({ tag: "InvalidJson" });
  }
}

// --- Regex ---

export function regexTest(pattern, text) { return new RegExp(pattern).test(text); }
export function regexReplaceAll(pattern, replacement, text) {
  return text.replace(new RegExp(pattern, "g"), replacement);
}
export function regexMatchCount(pattern, text) {
  const m = text.match(new RegExp(pattern, "g"));
  return m ? m.length : 0;
}

// --- Test assertion ---

export function assertExpect(condition, label) {
  if (!condition) throw new Error(`Roc expect failed: ${label}`);
}

// --- Elm / Elmish Typed Html, Attr & Ui Builders (`import web.Html`, `import web.Attr`, `import web.Ui`) ---

const ATTR_NONE_NODE = Object.freeze({ tag: "None" });
const HTML_NONE_NODE = Object.freeze({ tag: "Text", val: "" });

function makeHtmlNode(tag, attrList, children, key = "") {
  const attrs = [];
  const props = [];
  const styles = [];
  const events = [];
  if (Array.isArray(attrList)) {
    for (let i = 0; i < attrList.length; i++) {
      const item = attrList[i];
      if (!item || item.tag === "None") continue;
      if (item.tag === "Attr") {
        attrs.push({ name: item.val[0], value: item.val[1] });
      } else if (item.tag === "Prop") {
        props.push({ name: item.val[0], value: item.val[1] });
      } else if (item.tag === "Style") {
        styles.push({ name: item.val[0], value: item.val[1] });
      } else if (item.tag === "Event") {
        events.push(item.val);
      }
    }
  }
  return {
    tag: "Element",
    val: { tag, key, attrs, props, styles, events, children: children || [] },
  };
}

const elCtor = (tag) => (attrs, children) => makeHtmlNode(tag, attrs, children);

export const attr = Object.freeze({
  none: () => ATTR_NONE_NODE,
  attr: (name, value) => ({ tag: "Attr", val: [String(name), String(value)] }),
  data: (name, value) => ({ tag: "Attr", val: [`data-${name}`, String(value)] }),
  style: (name, value) => ({ tag: "Style", val: [String(name), String(value)] }),
  class: (value) => ({ tag: "Attr", val: ["class", String(value)] }),
  id: (value) => ({ tag: "Attr", val: ["id", String(value)] }),
  type: (value) => ({ tag: "Attr", val: ["type", String(value)] }),
  value: (v) => ({ tag: "Attr", val: ["value", String(v)] }),
  placeholder: (v) => ({ tag: "Attr", val: ["placeholder", String(v)] }),
  href: (v) => ({ tag: "Attr", val: ["href", String(v)] }),
  role: (v) => ({ tag: "Attr", val: ["role", String(v)] }),
  ariaLabel: (v) => ({ tag: "Attr", val: ["aria-label", String(v)] }),
  title: (v) => ({ tag: "Attr", val: ["title", String(v)] }),
  disabled: (flag) => (flag ? { tag: "Attr", val: ["disabled", "true"] } : ATTR_NONE_NODE),
  colspan: (n) => ({ tag: "Attr", val: ["colspan", String(n)] }),
  tabindex: (n) => ({ tag: "Attr", val: ["tabindex", String(n)] }),
  width: (v) => ({ tag: "Attr", val: ["width", String(v)] }),
  height: (v) => ({ tag: "Attr", val: ["height", String(v)] }),
  viewBox: (v) => ({ tag: "Attr", val: ["viewBox", String(v)] }),
  propStr: (name, v) => ({ tag: "Prop", val: [String(name), String(v)] }),
  propF64: (name, v) => ({ tag: "Prop", val: [String(name), Number(v)] }),
  propBool: (name, v) => ({ tag: "Prop", val: [String(name), Boolean(v)] }),
  onClick: (msg) => ({
    tag: "Event",
    val: { name: "click", key: "", prevent_default: false, handler: () => msg },
  }),
  onInput: (toMsg) => ({
    tag: "Event",
    val: {
      name: "input",
      key: "",
      prevent_default: false,
      handler: (ev) => {
        const v = jsEventTargetValue(ev);
        return typeof toMsg === "function" ? toMsg(v) : { tag: toMsg.tag, val: v };
      },
    },
  }),
  onChange: (toMsg) => ({
    tag: "Event",
    val: {
      name: "change",
      key: "",
      prevent_default: false,
      handler: (ev) => {
        const v = jsEventTargetValue(ev);
        return typeof toMsg === "function" ? toMsg(v) : { tag: toMsg.tag, val: v };
      },
    },
  }),
  onFocus: (msg) => ({
    tag: "Event",
    val: { name: "focus", key: "", prevent_default: false, handler: () => msg },
  }),
  onBlur: (msg) => ({
    tag: "Event",
    val: { name: "blur", key: "", prevent_default: false, handler: () => msg },
  }),
  onScroll: (handler) => ({
    tag: "Event",
    val: { name: "scroll", key: "", prevent_default: false, handler },
  }),
  onEvent: (name, handler) => ({
    tag: "Event",
    val: { name: String(name), key: "", prevent_default: false, handler },
  }),
});

export const html = Object.freeze({
  none: () => HTML_NONE_NODE,
  text: (s) => ({ tag: "Text", val: String(s) }),
  node: (tag, attrs, children) => makeHtmlNode(String(tag), attrs, children),
  keyed: (tag, key, attrs, children) => makeHtmlNode(String(tag), attrs, children, String(key)),
  mount: (id, tag, attrs) => ({ tag: "Mount", val: { id: String(id), tag: String(tag), attrs: attrs || [] } }),
  div: elCtor("div"),
  span: elCtor("span"),
  p: elCtor("p"),
  section: elCtor("section"),
  header: elCtor("header"),
  footer: elCtor("footer"),
  main: elCtor("main"),
  nav: elCtor("nav"),
  article: elCtor("article"),
  aside: elCtor("aside"),
  h1: elCtor("h1"),
  h2: elCtor("h2"),
  h3: elCtor("h3"),
  h4: elCtor("h4"),
  strong: elCtor("strong"),
  small: elCtor("small"),
  code: elCtor("code"),
  pre: elCtor("pre"),
  a: elCtor("a"),
  button: elCtor("button"),
  input: elCtor("input"),
  textarea: elCtor("textarea"),
  label: elCtor("label"),
  select: elCtor("select"),
  option: elCtor("option"),
  form: elCtor("form"),
  details: elCtor("details"),
  summary: elCtor("summary"),
  hr: elCtor("hr"),
  br: elCtor("br"),
  ul: elCtor("ul"),
  ol: elCtor("ol"),
  li: elCtor("li"),
  table: elCtor("table"),
  thead: elCtor("thead"),
  tbody: elCtor("tbody"),
  tr: elCtor("tr"),
  th: elCtor("th"),
  td: elCtor("td"),
  svg: elCtor("svg"),
  line: elCtor("line"),
  rect: elCtor("rect"),
  circle: elCtor("circle"),
  path: elCtor("path"),
  g: elCtor("g"),
  svgText: elCtor("text"),
});

export const ui = Object.freeze({
  getAttr: (attrs, key) => {
    let found = "";
    if (Array.isArray(attrs)) {
      for (let i = 0; i < attrs.length; i++) {
        if (attrs[i] && attrs[i].name === key) found = attrs[i].value;
      }
    }
    return found;
  },
  attr: (name, value) => ({ name: String(name), value: String(value) }),
  wsTextSub: (id, url) => ({ tag: "Ws", val: { id: String(id), url: String(url), binary: false } }),
  sseSub: (id, url) => ({ tag: "Sse", val: { id: String(id), url: String(url) } }),
  winEventSub: (id, name) => ({ tag: "WindowEvent", val: { id: String(id), name: String(name) } }),
  intervalSub: (id, ms) => ({ tag: "Interval", val: { id: String(id), ms } }),
  wsSend: (id, payload) => ({ tag: "WsSend", val: { id: String(id), payload: String(payload) } }),
  dispatchEvent: (name, detailJson, bubbles) => ({
    tag: "DispatchEvent",
    val: { name: String(name), detail_json: String(detailJson), bubbles: Boolean(bubbles) },
  }),
  fetchText: (id, url) => ({ tag: "FetchText", val: { id: String(id), url: String(url) } }),
  debounce: (id, ms, msg) => ({ tag: "Debounce", val: { id: String(id), ms, msg } }),
  delay: (id, ms, msg) => ({ tag: "Delay", val: { id: String(id), ms, msg } }),
  effect: (fn) => ({ tag: "Effect", val: fn }),
  postVscodeMessage: (payloadJson) => ({ tag: "PostVscodeMessage", val: String(payloadJson) }),
  saveVscodeState: (stateJson) => ({ tag: "SaveVscodeState", val: String(stateJson) }),
  vscodeMessageSub: (id) => ({ tag: "VscodeMessage", val: { id: String(id) } }),
  onVscodeMessage: (id) => ({ tag: "VscodeMessage", val: { id: String(id) } }),
});
