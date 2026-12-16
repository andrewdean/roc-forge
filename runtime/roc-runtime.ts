// Zero-dependency Roc 0.1.0 runtime for TypeScript / Node 25+ (erasable types only).

export type RocTry<OkVal, ErrVal> =
  | { readonly tag: "Ok"; readonly val: OkVal }
  | { readonly tag: "Err"; readonly val: ErrVal };

export type RocOrder = "LT" | "EQ" | "GT";

const UTF8_ENC = new TextEncoder();
const UTF8_DEC_FATAL = new TextDecoder("utf-8", { fatal: true });
const UTF8_DEC_LOSSY = new TextDecoder("utf-8", { fatal: false });
const U64_MASK = 0xffffffffffffffffn;
const U32_MASK = 0xffffffffn;
const U8_MASK = 0xffn;

export function ok<T, E = never>(val: T): RocTry<T, E> {
  return { tag: "Ok", val };
}

export function err<E, T = never>(val: E): RocTry<T, E> {
  return { tag: "Err", val };
}

export function eq(a: unknown, b: unknown): boolean {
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
    const ka = Object.keys(a as Record<string, unknown>);
    const kb = Object.keys(b as Record<string, unknown>);
    if (ka.length !== kb.length) return false;
    const ra = a as Record<string, unknown>;
    const rb = b as Record<string, unknown>;
    for (let i = 0; i < ka.length; i++) {
      const k = ka[i]!;
      if (!Object.prototype.hasOwnProperty.call(rb, k)) return false;
      if (!eq(ra[k], rb[k])) return false;
    }
    return true;
  }
  return false;
}

// --- Str ---

export function strTrim(s: string): string {
  return s.trim();
}

export function strIsEmpty(s: string): boolean {
  return s.length === 0;
}

export function strStartsWith(s: string, prefix: string): boolean {
  return s.startsWith(prefix);
}

export function strEndsWith(s: string, suffix: string): boolean {
  return s.endsWith(suffix);
}

export function strContains(s: string, needle: string): boolean {
  return s.includes(needle);
}

export function strDropPrefix(s: string, prefix: string): string {
  return s.startsWith(prefix) ? s.slice(prefix.length) : s;
}

export function strDropSuffix(s: string, suffix: string): string {
  return suffix.length > 0 && s.endsWith(suffix)
    ? s.slice(0, s.length - suffix.length)
    : s;
}

export function strReplaceEach(s: string, from: string, to: string): string {
  if (from.length === 0) return s;
  return s.split(from).join(to);
}

export function strSplitOn(s: string, sep: string): readonly string[] {
  if (sep.length === 0) return [s];
  return s.split(sep);
}

export function strJoinWith(parts: readonly string[], sep: string): string {
  return parts.join(sep);
}

export function strConcat(a: string, b: string): string {
  return a + b;
}

export function strToLowercase(s: string): string {
  return s.toLowerCase();
}

export function strToUppercase(s: string): string {
  return s.toUpperCase();
}

export function strEncodeUriComponent(s: string): string {
  return encodeURIComponent(s);
}

export function strCompare(a: string, b: string): { readonly tag: RocOrder } {
  const cmp = a.localeCompare(b);
  return { tag: cmp < 0 ? "LT" : cmp > 0 ? "GT" : "EQ" };
}

export function strToUtf8(s: string): readonly number[] {
  return Array.from(UTF8_ENC.encode(s));
}

export function strCountUtf8Bytes(s: string): number {
  return UTF8_ENC.encode(s).byteLength;
}

export function strFromUtf8(
  bytes: readonly number[] | Uint8Array,
): RocTry<string, { readonly tag: "BadUtf8" }> {
  try {
    const view = bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
    return ok(UTF8_DEC_FATAL.decode(view));
  } catch {
    return err({ tag: "BadUtf8" });
  }
}

export function strFromUtf8Lossy(bytes: readonly number[] | Uint8Array): string {
  const view = bytes instanceof Uint8Array ? bytes : Uint8Array.from(bytes);
  return UTF8_DEC_LOSSY.decode(view);
}

export function strToF64(s: string): RocTry<number, { readonly tag: "InvalidNumStr" }> {
  const trimmed = s.trim();
  if (trimmed.length === 0) return err({ tag: "InvalidNumStr" });
  const n = Number(trimmed);
  return Number.isFinite(n) ? ok(n) : err({ tag: "InvalidNumStr" });
}

export function strToU64(s: string): RocTry<number, { readonly tag: "InvalidNumStr" }> {
  const trimmed = s.trim();
  if (!/^\d+$/.test(trimmed)) return err({ tag: "InvalidNumStr" });
  const n = Number(trimmed);
  return Number.isSafeInteger(n) && n >= 0 ? ok(n) : err({ tag: "InvalidNumStr" });
}

export function strToI64(s: string): RocTry<number, { readonly tag: "InvalidNumStr" }> {
  const trimmed = s.trim();
  if (!/^-?\d+$/.test(trimmed)) return err({ tag: "InvalidNumStr" });
  const n = Number(trimmed);
  return Number.isSafeInteger(n) ? ok(n) : err({ tag: "InvalidNumStr" });
}

// --- List ---

export function listLen<T>(xs: readonly T[]): number {
  return xs.length;
}

export function listLenBigInt<T>(xs: readonly T[]): bigint {
  return BigInt(xs.length);
}

export function listIsEmpty<T>(xs: readonly T[]): boolean {
  return xs.length === 0;
}

export function listGet<T>(
  xs: readonly T[],
  index: number | bigint,
): RocTry<T, { readonly tag: "OutOfBounds" }> {
  const i = Number(index);
  if (i >= 0 && i < xs.length) {
    return ok(xs[i]!);
  }
  return err({ tag: "OutOfBounds" });
}

export function listFirst<T>(xs: readonly T[]): RocTry<T, { readonly tag: "ListWasEmpty" }> {
  return xs.length > 0 ? ok(xs[0]!) : err({ tag: "ListWasEmpty" });
}

export function listLast<T>(xs: readonly T[]): RocTry<T, { readonly tag: "ListWasEmpty" }> {
  return xs.length > 0 ? ok(xs[xs.length - 1]!) : err({ tag: "ListWasEmpty" });
}

export function listAppend<T>(xs: readonly T[], item: T): readonly T[] {
  return [...xs, item];
}

export function listPrepend<T>(xs: readonly T[], item: T): readonly T[] {
  return [item, ...xs];
}

export function listConcat<T>(a: readonly T[], b: readonly T[]): readonly T[] {
  return [...a, ...b];
}

export function listMap<T, U>(xs: readonly T[], fn: (x: T) => U): readonly U[] {
  return xs.map(fn);
}

export function listMapWithIndex<T, U>(
  xs: readonly T[],
  fn: (x: T, idx: number) => U,
): readonly U[] {
  return xs.map((x, idx) => fn(x, idx));
}

export function listKeepIf<T>(xs: readonly T[], pred: (x: T) => boolean): readonly T[] {
  return xs.filter(pred);
}

export function listDropIf<T>(xs: readonly T[], pred: (x: T) => boolean): readonly T[] {
  return xs.filter((x) => !pred(x));
}

export function listFold<T, S>(
  xs: readonly T[],
  initial: S,
  fn: (acc: S, item: T) => S,
): S {
  let acc = initial;
  for (let i = 0; i < xs.length; i++) {
    acc = fn(acc, xs[i]!);
  }
  return acc;
}

export function listFoldRev<T, S>(
  xs: readonly T[],
  initial: S,
  fn: (acc: S, item: T) => S,
): S {
  let acc = initial;
  for (let i = xs.length - 1; i >= 0; i--) {
    acc = fn(acc, xs[i]!);
  }
  return acc;
}

export function listAny<T>(xs: readonly T[], pred: (x: T) => boolean): boolean {
  return xs.some(pred);
}

export function listAll<T>(xs: readonly T[], pred: (x: T) => boolean): boolean {
  return xs.every(pred);
}

export function listFindFirst<T>(
  xs: readonly T[],
  pred: (x: T) => boolean,
): RocTry<T, { readonly tag: "NotFound" }> {
  for (let i = 0; i < xs.length; i++) {
    const item = xs[i]!;
    if (pred(item)) return ok(item);
  }
  return err({ tag: "NotFound" });
}

export function listReverse<T>(xs: readonly T[]): readonly T[] {
  return [...xs].reverse();
}

export function listSublist<T>(
  xs: readonly T[],
  bounds: { readonly start: number | bigint; readonly len: number | bigint },
): readonly T[] {
  const start = Math.max(0, Number(bounds.start));
  const len = Math.max(0, Number(bounds.len));
  return xs.slice(start, start + len);
}

export function listTakeFirst<T>(xs: readonly T[], n: number | bigint): readonly T[] {
  return xs.slice(0, Math.max(0, Number(n)));
}

export function listDropFirst<T>(xs: readonly T[], n: number | bigint): readonly T[] {
  return xs.slice(Math.max(0, Number(n)));
}

export function listSortWith<T>(
  xs: readonly T[],
  cmp: (a: T, b: T) => RocOrder | { readonly tag: RocOrder },
): readonly T[] {
  return [...xs].sort((a, b) => {
    const res = cmp(a, b);
    const tag = typeof res === "string" ? res : res.tag;
    return tag === "LT" ? -1 : tag === "GT" ? 1 : 0;
  });
}

export function listWithCapacity<T>(_cap: number | bigint): readonly T[] {
  return [];
}

export function listRepeat<T>(value: T, count: number | bigint): readonly T[] {
  const n = Math.max(0, Number(count));
  return Array.from({ length: n }, () => value);
}

export function listContains<T>(xs: readonly T[], target: T): boolean {
  for (let i = 0; i < xs.length; i++) {
    if (eq(xs[i], target)) return true;
  }
  return false;
}

// --- Try ---

export function tryMapOk<A, B, E>(r: RocTry<A, E>, fn: (a: A) => B): RocTry<B, E> {
  return r.tag === "Ok" ? ok(fn(r.val)) : r;
}

export function tryMapErr<A, E, F>(r: RocTry<A, E>, fn: (e: E) => F): RocTry<A, F> {
  return r.tag === "Err" ? err(fn(r.val)) : r;
}

export function tryWithDefault<A, E>(r: RocTry<A, E>, fallback: A): A {
  return r.tag === "Ok" ? r.val : fallback;
}

export function tryIsOk<A, E>(r: RocTry<A, E>): boolean {
  return r.tag === "Ok";
}

export function tryIsErr<A, E>(r: RocTry<A, E>): boolean {
  return r.tag === "Err";
}

// --- Num (BigInt-safe 64-bit bitwise & wrapping ops) ---

export function numToStr(n: number | bigint): string {
  return String(n);
}

export function toU8Wrap(n: number | bigint): number {
  return Number(BigInt(Math.trunc(Number(n))) & U8_MASK);
}

export function toU32Wrap(n: number | bigint): number {
  const b = typeof n === "bigint" ? n : BigInt(Math.trunc(n));
  return Number(b & U32_MASK);
}

export function toU64(n: number | bigint): number {
  return typeof n === "bigint" ? Number(n & U64_MASK) : Math.trunc(n);
}

export function toI64Trunc(n: number | bigint): number {
  return typeof n === "bigint" ? Number(n) : Math.trunc(n);
}

export function toU64BigInt(n: number | bigint): bigint {
  const b = typeof n === "bigint" ? n : BigInt(Math.trunc(n));
  return b & U64_MASK;
}

export function toF64(n: number | bigint): number {
  return Number(n);
}

export function intDiv(a: number | bigint, b: number | bigint): number | bigint {
  if (typeof a === "bigint" || typeof b === "bigint") {
    return BigInt(a) / BigInt(b);
  }
  return Math.trunc(a / b);
}

export function u64ShlWrap(val: number | bigint, shift: number | bigint): number | bigint {
  const s = BigInt(Number(shift) & 63);
  const res = ((BigInt(val) & U64_MASK) << s) & U64_MASK;
  return typeof val === "bigint" ? res : Number(res);
}

export function u64ShrZfWrap(val: number | bigint, shift: number | bigint): number | bigint {
  const s = BigInt(Number(shift) & 63);
  const res = (BigInt(val) & U64_MASK) >> s;
  return typeof val === "bigint" ? res : Number(res);
}

export function u64BitOr(a: number | bigint, b: number | bigint): number | bigint {
  const res = ((BigInt(a) & U64_MASK) | (BigInt(b) & U64_MASK)) & U64_MASK;
  return typeof a === "bigint" || typeof b === "bigint" ? res : Number(res);
}

export function u64BitAnd(a: number | bigint, b: number | bigint): number | bigint {
  const res = ((BigInt(a) & U64_MASK) & (BigInt(b) & U64_MASK)) & U64_MASK;
  return typeof a === "bigint" || typeof b === "bigint" ? res : Number(res);
}

export function u64BitXor(a: number | bigint, b: number | bigint): number | bigint {
  const res = ((BigInt(a) & U64_MASK) ^ (BigInt(b) & U64_MASK)) & U64_MASK;
  return typeof a === "bigint" || typeof b === "bigint" ? res : Number(res);
}

export function numAbs(n: number): number {
  return Math.abs(n);
}

export function numMin(a: number, b: number): number {
  return Math.min(a, b);
}

export function numMax(a: number, b: number): number {
  return Math.max(a, b);
}

export function numRound(n: number): number {
  return Math.round(n);
}

export function numFloor(n: number): number {
  return Math.floor(n);
}

export function numCeiling(n: number): number {
  return Math.ceil(n);
}

export function numSqrt(n: number): number {
  return Math.sqrt(n);
}

export function numToFixed(n: number, digits: number | bigint): string {
  return Number(n).toFixed(Number(digits));
}

export function numCompare(
  a: number | bigint,
  b: number | bigint,
): { readonly tag: RocOrder } {
  return { tag: a < b ? "LT" : a > b ? "GT" : "EQ" };
}

// --- Zero-copy Bytes (Uint8Array) ---

export function bytesEmpty(_unit?: unknown): Uint8Array {
  return new Uint8Array(0);
}

export function bytesLen(b: Uint8Array | readonly number[]): number {
  return b instanceof Uint8Array ? b.byteLength : b.length;
}

export function bytesGet(
  b: Uint8Array | readonly number[],
  index: number | bigint,
): RocTry<number, { readonly tag: "OutOfBounds" }> {
  const i = Number(index);
  const len = b instanceof Uint8Array ? b.byteLength : b.length;
  return i >= 0 && i < len ? ok(b[i]!) : err({ tag: "OutOfBounds" });
}

export function bytesSubarray(b: Uint8Array, start: number | bigint): Uint8Array {
  return b.subarray(Number(start));
}

export function bytesSlice(
  b: Uint8Array,
  start: number | bigint,
  end: number | bigint,
): Uint8Array {
  return b.subarray(Number(start), Number(end));
}

export function bytesReadU32Le(
  b: Uint8Array,
  offset: number | bigint,
): RocTry<number, { readonly tag: "OutOfBounds" }> {
  const off = Number(offset);
  if (off < 0 || off + 4 > b.byteLength) return err({ tag: "OutOfBounds" });
  const view = new DataView(b.buffer, b.byteOffset + off, 4);
  return ok(view.getUint32(0, true));
}

// --- Js Interop Helpers ---

export function jsFromNullable<T>(
  val: T | null | undefined,
): RocTry<T, { readonly tag: "Null" }> {
  return val == null ? err({ tag: "Null" }) : ok(val);
}

export function jsIsNull(val: unknown): boolean {
  return val == null;
}

export function jsTryCall<T>(
  fn: (unit: Record<string, never>) => T,
): RocTry<T, { readonly tag: "JsError"; readonly val: string }> {
  try {
    return ok(fn({}));
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    return err({ tag: "JsError", val: msg });
  }
}

export function jsTryCall1<A, T>(
  fn: (arg: A) => T,
  arg: A,
): RocTry<T, { readonly tag: "JsError"; readonly val: string }> {
  try {
    return ok(fn(arg));
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    return err({ tag: "JsError", val: msg });
  }
}

export function jsToF64(val: unknown): number {
  if (val != null && typeof val === "object" && (val as { tag?: string }).tag === "NumVal") {
    return Number((val as { val: unknown }).val);
  }
  return Number(val ?? 0);
}

export function jsToF64Try(
  val: unknown,
): RocTry<number, { readonly tag: "NotANumber" }> {
  if (val != null && typeof val === "object" && (val as { tag?: string }).tag === "NumVal") {
    const n = Number((val as { val: unknown }).val);
    return Number.isFinite(n) ? ok(n) : err({ tag: "NotANumber" });
  }
  if (val == null || typeof val === "boolean") return err({ tag: "NotANumber" });
  const n = Number(val);
  return Number.isFinite(n) ? ok(n) : err({ tag: "NotANumber" });
}

export function jsToU64(val: unknown): number {
  const raw =
    val != null && typeof val === "object" && (val as { tag?: string }).tag === "NumVal"
      ? (val as { val: unknown }).val
      : val;
  const n = Number(raw);
  return Number.isFinite(n) && n >= 0 ? Math.trunc(n) : 0;
}

export function jsToStr(val: unknown): string {
  if (val != null && typeof val === "object" && (val as { tag?: string }).tag === "StrVal") {
    return String((val as { val: unknown }).val);
  }
  return val == null ? "" : String(val);
}

export function jsIdentity<T>(val: T): T {
  return val;
}

export function jsEventTargetValue(ev: unknown): string {
  const target = (ev as { target?: { value?: unknown } } | null | undefined)?.target;
  return target?.value == null ? "" : String(target.value);
}

export function jsEventTargetChecked(ev: unknown): boolean {
  const target = (ev as { target?: { checked?: unknown } } | null | undefined)?.target;
  return Boolean(target?.checked);
}

export function jsEventDetail(ev: unknown): unknown {
  return (ev as { detail?: unknown } | null | undefined)?.detail;
}

export function jsEventDetailStr(
  ev: unknown,
  key: string,
): RocTry<string, { readonly tag: "Missing" }> {
  const detail = (ev as { detail?: Record<string, unknown> } | null | undefined)?.detail;
  if (detail != null && typeof detail === "object" && typeof detail[key] === "string") {
    return ok(detail[key] as string);
  }
  return err({ tag: "Missing" });
}

export function jsEventScrollTop(ev: unknown): number {
  const el = (ev as { currentTarget?: { scrollTop?: number }; target?: { scrollTop?: number } } | null | undefined);
  const v = Number(el?.currentTarget?.scrollTop ?? el?.target?.scrollTop ?? 0);
  return Number.isFinite(v) && v > 0 ? Math.round(v) : 0;
}

export function jsEventClientHeight(ev: unknown): number {
  const el = (ev as { currentTarget?: { clientHeight?: number }; target?: { clientHeight?: number } } | null | undefined);
  const v = Number(el?.currentTarget?.clientHeight ?? el?.target?.clientHeight ?? 0);
  return Number.isFinite(v) && v > 0 ? Math.round(v) : 0;
}

export function jsEventScrollHeight(ev: unknown): number {
  const el = (ev as { currentTarget?: { scrollHeight?: number }; target?: { scrollHeight?: number } } | null | undefined);
  const v = Number(el?.currentTarget?.scrollHeight ?? el?.target?.scrollHeight ?? 0);
  return Number.isFinite(v) && v > 0 ? Math.round(v) : 0;
}

export function jsEventCurrentTarget(ev: unknown): unknown {
  const e = ev as { currentTarget?: unknown; target?: unknown } | null | undefined;
  return e?.currentTarget ?? e?.target ?? null;
}

export function jsSetScrollTop(el: unknown, top: number): Record<string, never> {
  if (el != null && typeof el === "object" && "scrollTop" in el) {
    (el as { scrollTop: number }).scrollTop = Number(top) || 0;
  }
  return {};
}

export function jsSetDocAttr(name: string, value: string): Record<string, never> {
  if (typeof document !== "undefined" && document.documentElement) {
    document.documentElement.setAttribute(name, value);
  }
  return {};
}

export function jsToggleDocClass(className: string, enabled: boolean): Record<string, never> {
  if (typeof document !== "undefined" && document.documentElement?.classList) {
    document.documentElement.classList.toggle(className, Boolean(enabled));
  }
  return {};
}

export function jsHotReloadCss(pathPrefix: string, version: string): Record<string, never> {
  if (typeof document === "undefined") return {};
  const links = Array.from(document.querySelectorAll('link[rel="stylesheet"]')) as HTMLLinkElement[];
  for (let i = 0; i < links.length; i++) {
    const oldLink = links[i]!;
    const rawHref = oldLink.getAttribute("href") ?? "";
    const cleanPath = rawHref.split("?")[0] ?? "";
    if (pathPrefix.length > 0 && cleanPath !== pathPrefix && !cleanPath.endsWith(pathPrefix)) {
      continue;
    }
    const nextLink = oldLink.cloneNode(false) as HTMLLinkElement;
    nextLink.setAttribute("href", `${cleanPath}?v=${encodeURIComponent(version)}`);
    nextLink.addEventListener("load", () => {
      oldLink.remove();
    });
    nextLink.addEventListener("error", () => {
      nextLink.remove();
    });
    oldLink.parentNode?.insertBefore(nextLink, oldLink.nextSibling);
  }
  if (document.documentElement) {
    document.documentElement.setAttribute("data-css-hmr-v", version);
  }
  return {};
}

export function jsReloadPage(_unit?: unknown): Record<string, never> {
  if (typeof location !== "undefined") {
    location.reload();
  }
  return {};
}

export function jsRoundU64(n: number): number {
  return Math.max(0, Math.round(n));
}

export function jsDateIso(ms: number | bigint): string {
  return new Date(Number(ms)).toISOString();
}

export function jsAsList<T>(val: Iterable<T> | ArrayLike<T> | null | undefined): readonly T[] {
  if (val == null) return [];
  return Array.isArray(val) ? val : Array.from(val);
}

export function jsGetProp(
  obj: unknown,
  key: string,
): RocTry<unknown, { readonly tag: "Missing" }> {
  if (obj != null && typeof obj === "object" && key in obj) {
    const v = (obj as Record<string, unknown>)[key];
    if (v !== undefined) return ok(v);
  }
  return err({ tag: "Missing" });
}

export function jsObjectFromPairs<V>(
  pairs: readonly (readonly [string, V])[],
): Record<string, V> {
  const out: Record<string, V> = {};
  for (let i = 0; i < pairs.length; i++) {
    const pair = pairs[i]!;
    out[pair[0]] = pair[1];
  }
  return out;
}

// --- Json ---

export function jsonParse(
  raw: string,
): RocTry<unknown, { readonly tag: "InvalidJson"; readonly val: string }> {
  try {
    return ok(JSON.parse(raw));
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    return err({ tag: "InvalidJson", val: msg });
  }
}

export function jsonStringify(val: unknown): string {
  return JSON.stringify(val);
}

export function jsonGetStr(
  obj: unknown,
  key: string,
): RocTry<string, { readonly tag: "Missing" }> {
  if (obj != null && typeof obj === "object") {
    const v = (obj as Record<string, unknown>)[key];
    if (typeof v === "string") return ok(v);
  }
  return err({ tag: "Missing" });
}

export function jsonGetF64(
  obj: unknown,
  key: string,
): RocTry<number, { readonly tag: "Missing" }> {
  if (obj != null && typeof obj === "object") {
    const v = (obj as Record<string, unknown>)[key];
    if (typeof v === "number" && Number.isFinite(v)) return ok(v);
  }
  return err({ tag: "Missing" });
}

export function jsonGetU64(
  obj: unknown,
  key: string,
): RocTry<number, { readonly tag: "Missing" }> {
  if (obj != null && typeof obj === "object") {
    const v = (obj as Record<string, unknown>)[key];
    if (typeof v === "number" && Number.isFinite(v) && v >= 0) return ok(Math.trunc(v));
  }
  return err({ tag: "Missing" });
}

export function jsonGetBool(
  obj: unknown,
  key: string,
): RocTry<boolean, { readonly tag: "Missing" }> {
  if (obj != null && typeof obj === "object") {
    const v = (obj as Record<string, unknown>)[key];
    if (typeof v === "boolean") return ok(v);
  }
  return err({ tag: "Missing" });
}

export function jsonGetDict(
  obj: unknown,
  key: string,
): RocTry<Record<string, unknown>, { readonly tag: "Missing" }> {
  if (obj != null && typeof obj === "object") {
    const v = (obj as Record<string, unknown>)[key];
    if (v != null && typeof v === "object" && !Array.isArray(v)) {
      return ok(v as Record<string, unknown>);
    }
  }
  return err({ tag: "Missing" });
}

export function jsonGetList(
  obj: unknown,
  key: string,
): RocTry<readonly unknown[], { readonly tag: "Missing" }> {
  if (obj != null && typeof obj === "object") {
    const v = (obj as Record<string, unknown>)[key];
    if (Array.isArray(v)) return ok(v);
  }
  return err({ tag: "Missing" });
}

// --- Intl Number Formatting ---

const INT_FMT = new Intl.NumberFormat("en-US", { maximumFractionDigits: 0 });
const COMPACT_FMT = new Intl.NumberFormat("en-US", {
  notation: "compact",
  maximumFractionDigits: 2,
});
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

export function intlFormatInt(n: number | bigint): string {
  return INT_FMT.format(Math.round(Number(n)));
}

export function intlFormatCompact(n: number | bigint): string {
  return COMPACT_FMT.format(Number(n));
}

export function intlFormatUsd(n: number | bigint): string {
  return USD_FMT.format(Number(n));
}

export function intlFormatCompactUsd(n: number | bigint): string {
  return COMPACT_USD_FMT.format(Number(n));
}

export function intlFormatDec(n: number | bigint, decimals: number | bigint): string {
  const d = Math.max(0, Math.trunc(Number(decimals)));
  return Number(n).toLocaleString("en-US", {
    minimumFractionDigits: d,
    maximumFractionDigits: d,
  });
}

// --- Dict (Immutable String-Keyed Map) ---

export function dictEmpty<V = unknown>(_unit?: unknown): Readonly<Record<string, V>> {
  return {};
}

export function dictGet<V>(
  d: Readonly<Record<string, V>> | null | undefined,
  key: string,
): RocTry<V, { readonly tag: "KeyNotFound" }> {
  if (d != null && Object.prototype.hasOwnProperty.call(d, key)) {
    return ok(d[key]!);
  }
  return err({ tag: "KeyNotFound" });
}

export function dictInsert<V>(
  d: Readonly<Record<string, V>>,
  key: string,
  val: V,
): Readonly<Record<string, V>> {
  return { ...d, [key]: val };
}

export function dictRemove<V>(
  d: Readonly<Record<string, V>>,
  key: string,
): Readonly<Record<string, V>> {
  const next: Record<string, V> = { ...d };
  delete next[key];
  return next;
}

export function dictKeys<V>(d: Readonly<Record<string, V>> | null | undefined): readonly string[] {
  return d == null ? [] : Object.keys(d);
}

export function dictValues<V>(d: Readonly<Record<string, V>> | null | undefined): readonly V[] {
  return d == null ? [] : Object.values(d);
}

export function dictEntries<V>(
  d: Readonly<Record<string, V>> | null | undefined,
): readonly (readonly [string, V])[] {
  return d == null ? [] : Object.entries(d);
}

export function dictFromList<V>(
  pairs: readonly (readonly [string, V])[],
): Readonly<Record<string, V>> {
  return jsObjectFromPairs(pairs);
}

export function dictFromJson<V = unknown>(
  raw: string,
): RocTry<Readonly<Record<string, V>>, { readonly tag: "InvalidJson" }> {
  try {
    const v: unknown = JSON.parse(raw);
    if (v != null && typeof v === "object" && !Array.isArray(v)) {
      return ok(v as Record<string, V>);
    }
    return err({ tag: "InvalidJson" });
  } catch {
    return err({ tag: "InvalidJson" });
  }
}

// --- Regex ---

export function regexTest(pattern: string, text: string): boolean {
  return new RegExp(pattern).test(text);
}

export function regexReplaceAll(pattern: string, replacement: string, text: string): string {
  return text.replace(new RegExp(pattern, "g"), replacement);
}

export function regexMatchCount(pattern: string, text: string): number {
  const m = text.match(new RegExp(pattern, "g"));
  return m ? m.length : 0;
}

// --- Test assertion ---

export function assertExpect(condition: boolean, label: string): void {
  if (!condition) {
    throw new Error(`Roc expect failed: ${label}`);
  }
}

// --- Elm / Elmish Typed Html, Attr & Ui Builders (`import web.Html`, `import web.Attr`, `import web.Ui`) ---

export interface HtmlAttrEntry {
  readonly name: string;
  readonly value: string;
}

export interface HtmlPropEntry {
  readonly name: string;
  readonly value: unknown;
}

export interface HtmlStyleEntry {
  readonly name: string;
  readonly value: string;
}

export interface HtmlEventEntry<Msg> {
  readonly name: string;
  readonly key: string;
  readonly prevent_default: boolean;
  readonly handler: (ev: unknown) => Msg;
}

export type HtmlAttribute<Msg> =
  | { readonly tag: "None" }
  | { readonly tag: "Attr"; readonly val: readonly [string, string] }
  | { readonly tag: "Prop"; readonly val: readonly [string, unknown] }
  | { readonly tag: "Style"; readonly val: readonly [string, string] }
  | { readonly tag: "Event"; readonly val: HtmlEventEntry<Msg> };

export type HtmlVNode<Msg> =
  | { readonly tag: "Text"; readonly val: string }
  | {
      readonly tag: "Element";
      readonly val: {
        readonly tag: string;
        readonly key: string;
        readonly attrs: readonly HtmlAttrEntry[];
        readonly props: readonly HtmlPropEntry[];
        readonly styles: readonly HtmlStyleEntry[];
        readonly events: readonly HtmlEventEntry<Msg>[];
        readonly children: readonly HtmlVNode<Msg>[];
      };
    }
  | {
      readonly tag: "Mount";
      readonly val: {
        readonly id: string;
        readonly tag: string;
        readonly attrs: readonly HtmlAttrEntry[];
      };
    };

const ATTR_NONE_NODE: HtmlAttribute<never> = Object.freeze({ tag: "None" });
const HTML_NONE_NODE: HtmlVNode<never> = Object.freeze({ tag: "Text", val: "" });

function makeHtmlNode<Msg>(
  tag: string,
  attrList: readonly HtmlAttribute<Msg>[],
  children: readonly HtmlVNode<Msg>[],
  key = "",
): HtmlVNode<Msg> {
  const attrs: HtmlAttrEntry[] = [];
  const props: HtmlPropEntry[] = [];
  const styles: HtmlStyleEntry[] = [];
  const events: HtmlEventEntry<Msg>[] = [];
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
  return { tag: "Element", val: { tag, key, attrs, props, styles, events, children } };
}

const elCtor =
  (tag: string) =>
  <Msg>(attrs: readonly HtmlAttribute<Msg>[], children: readonly HtmlVNode<Msg>[]): HtmlVNode<Msg> =>
    makeHtmlNode(tag, attrs, children);

export const attr = Object.freeze({
  none: <Msg = never>(_u?: Record<string, never>): HtmlAttribute<Msg> => ATTR_NONE_NODE,
  attr: <Msg = never>(name: string, value: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: [name, value] }),
  data: <Msg = never>(name: string, value: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: [`data-${name}`, value] }),
  style: <Msg = never>(name: string, value: string): HtmlAttribute<Msg> => ({ tag: "Style", val: [name, value] }),
  class: <Msg = never>(value: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["class", value] }),
  id: <Msg = never>(value: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["id", value] }),
  type: <Msg = never>(value: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["type", value] }),
  value: <Msg = never>(v: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["value", v] }),
  placeholder: <Msg = never>(v: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["placeholder", v] }),
  href: <Msg = never>(v: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["href", v] }),
  role: <Msg = never>(v: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["role", v] }),
  ariaLabel: <Msg = never>(v: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["aria-label", v] }),
  title: <Msg = never>(v: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["title", v] }),
  disabled: <Msg = never>(flag: boolean): HtmlAttribute<Msg> => (flag ? { tag: "Attr", val: ["disabled", "true"] } : ATTR_NONE_NODE),
  colspan: <Msg = never>(n: number | bigint): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["colspan", String(n)] }),
  tabindex: <Msg = never>(n: number | bigint): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["tabindex", String(n)] }),
  width: <Msg = never>(v: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["width", v] }),
  height: <Msg = never>(v: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["height", v] }),
  viewBox: <Msg = never>(v: string): HtmlAttribute<Msg> => ({ tag: "Attr", val: ["viewBox", v] }),
  propStr: <Msg = never>(name: string, v: string): HtmlAttribute<Msg> => ({ tag: "Prop", val: [name, v] }),
  propF64: <Msg = never>(name: string, v: number): HtmlAttribute<Msg> => ({ tag: "Prop", val: [name, v] }),
  propBool: <Msg = never>(name: string, v: boolean): HtmlAttribute<Msg> => ({ tag: "Prop", val: [name, v] }),
  onClick: <Msg>(msg: Msg): HtmlAttribute<Msg> => ({
    tag: "Event",
    val: { name: "click", key: "", prevent_default: false, handler: () => msg },
  }),
  onInput: <Msg>(toMsg: (v: string) => Msg): HtmlAttribute<Msg> => ({
    tag: "Event",
    val: { name: "input", key: "", prevent_default: false, handler: (ev) => toMsg(jsEventTargetValue(ev)) },
  }),
  onChange: <Msg>(toMsg: (v: string) => Msg): HtmlAttribute<Msg> => ({
    tag: "Event",
    val: { name: "change", key: "", prevent_default: false, handler: (ev) => toMsg(jsEventTargetValue(ev)) },
  }),
  onFocus: <Msg>(msg: Msg): HtmlAttribute<Msg> => ({
    tag: "Event",
    val: { name: "focus", key: "", prevent_default: false, handler: () => msg },
  }),
  onBlur: <Msg>(msg: Msg): HtmlAttribute<Msg> => ({
    tag: "Event",
    val: { name: "blur", key: "", prevent_default: false, handler: () => msg },
  }),
  onScroll: <Msg>(handler: (ev: unknown) => Msg): HtmlAttribute<Msg> => ({
    tag: "Event",
    val: { name: "scroll", key: "", prevent_default: false, handler },
  }),
  onEvent: <Msg>(name: string, handler: (ev: unknown) => Msg): HtmlAttribute<Msg> => ({
    tag: "Event",
    val: { name, key: "", prevent_default: false, handler },
  }),
});

export const html = Object.freeze({
  none: <Msg = never>(_u?: Record<string, never>): HtmlVNode<Msg> => HTML_NONE_NODE,
  text: <Msg = never>(s: string): HtmlVNode<Msg> => ({ tag: "Text", val: s }),
  node: <Msg>(tag: string, attrs: readonly HtmlAttribute<Msg>[], children: readonly HtmlVNode<Msg>[]): HtmlVNode<Msg> =>
    makeHtmlNode(tag, attrs, children),
  keyed: <Msg>(tag: string, key: string, attrs: readonly HtmlAttribute<Msg>[], children: readonly HtmlVNode<Msg>[]): HtmlVNode<Msg> =>
    makeHtmlNode(tag, attrs, children, key),
  mount: <Msg = never>(id: string, tag: string, attrs: readonly HtmlAttrEntry[]): HtmlVNode<Msg> => ({
    tag: "Mount",
    val: { id, tag, attrs },
  }),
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
  label: elCtor("label"),
  select: elCtor("select"),
  option: elCtor("option"),
  form: elCtor("form"),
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
  getAttr: (attrs: readonly HtmlAttrEntry[], key: string): string => {
    let found = "";
    for (let i = 0; i < attrs.length; i++) {
      if (attrs[i]?.name === key) found = attrs[i]!.value;
    }
    return found;
  },
  attr: (name: string, value: string): HtmlAttrEntry => ({ name, value }),
  wsTextSub: (id: string, url: string) => ({ tag: "Ws" as const, val: { id, url, binary: false } }),
  sseSub: (id: string, url: string) => ({ tag: "Sse" as const, val: { id, url } }),
  winEventSub: (id: string, name: string) => ({ tag: "WindowEvent" as const, val: { id, name } }),
  intervalSub: (id: string, ms: number | bigint) => ({ tag: "Interval" as const, val: { id, ms } }),
  wsSend: (id: string, payload: string) => ({ tag: "WsSend" as const, val: { id, payload } }),
  dispatchEvent: (name: string, detailJson: string, bubbles: boolean) => ({
    tag: "DispatchEvent" as const,
    val: { name, detail_json: detailJson, bubbles },
  }),
  fetchText: (id: string, url: string) => ({ tag: "FetchText" as const, val: { id, url } }),
  debounce: <Msg>(id: string, ms: number | bigint, msg: Msg) => ({ tag: "Debounce" as const, val: { id, ms, msg } }),
  delay: <Msg>(id: string, ms: number | bigint, msg: Msg) => ({ tag: "Delay" as const, val: { id, ms, msg } }),
  effect: <Msg>(fn: (dispatch: (m: Msg) => void) => void) => ({ tag: "Effect" as const, val: fn }),
});
