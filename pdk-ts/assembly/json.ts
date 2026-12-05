/** Discriminant for `JsonValue`. */
export enum JsonKind {
  Null = 0,
  Bool = 1,
  Int = 2,
  Float = 3,
  String = 4,
  Array = 5,
  Object = 6,
}

const MAX_JSON_DEPTH: i32 = 128;

/**
 * Lightweight dynamic JSON value for AssemblyScript (null, bool, i64/f64 number,
 * string, array, object).
 */
export class JsonValue {
  readonly kind: JsonKind;
  private boolVal: bool = false;
  private intVal: i64 = 0;
  private floatVal: f64 = 0.0;
  private strVal: string = "";
  private arrVal: Array<JsonValue> | null = null;
  private objVal: Map<string, JsonValue> | null = null;

  private constructor(kind: JsonKind) {
    this.kind = kind;
  }

  /** Creates a JSON `null` value. */
  static nullValue(): JsonValue {
    return new JsonValue(JsonKind.Null);
  }

  /** Creates a JSON boolean value. */
  static bool(value: bool): JsonValue {
    const v = new JsonValue(JsonKind.Bool);
    v.boolVal = value;
    return v;
  }

  /** Creates a JSON integer value (full signed 64-bit range). */
  static int(value: i64): JsonValue {
    const v = new JsonValue(JsonKind.Int);
    v.intVal = value;
    return v;
  }

  /** Creates a JSON integer value from an `i32`. */
  static i32(value: i32): JsonValue {
    return JsonValue.int(<i64>value);
  }

  /** Creates a JSON floating-point number value. */
  static float(value: f64): JsonValue {
    const v = new JsonValue(JsonKind.Float);
    v.floatVal = value;
    return v;
  }

  /** Creates a JSON string value. */
  static string(value: string): JsonValue {
    const v = new JsonValue(JsonKind.String);
    v.strVal = value;
    return v;
  }

  /** Creates a JSON array value. */
  static array(items: Array<JsonValue> = []): JsonValue {
    const v = new JsonValue(JsonKind.Array);
    v.arrVal = items;
    return v;
  }

  /** Creates a JSON array of strings. */
  static stringArray(items: Array<string>): JsonValue {
    const arr = new Array<JsonValue>(items.length);
    for (let i = 0; i < items.length; i++) {
      arr[i] = JsonValue.string(items[i]);
    }
    return JsonValue.array(arr);
  }

  /** Creates an empty JSON object value. */
  static object(): JsonValue {
    const v = new JsonValue(JsonKind.Object);
    v.objVal = new Map<string, JsonValue>();
    return v;
  }

  isNull(): bool {
    return this.kind == JsonKind.Null;
  }

  isBool(): bool {
    return this.kind == JsonKind.Bool;
  }

  isNumber(): bool {
    return this.kind == JsonKind.Int || this.kind == JsonKind.Float;
  }

  isInt(): bool {
    return this.kind == JsonKind.Int;
  }

  isString(): bool {
    return this.kind == JsonKind.String;
  }

  isArray(): bool {
    return this.kind == JsonKind.Array;
  }

  isObject(): bool {
    return this.kind == JsonKind.Object;
  }

  asBool(fallback: bool = false): bool {
    return this.kind == JsonKind.Bool ? this.boolVal : fallback;
  }

  asI64(fallback: i64 = 0): i64 {
    if (this.kind == JsonKind.Int) return this.intVal;
    if (this.kind == JsonKind.Float) return <i64>this.floatVal;
    return fallback;
  }

  asI32(fallback: i32 = 0): i32 {
    if (this.kind == JsonKind.Int) return <i32>this.intVal;
    if (this.kind == JsonKind.Float) return <i32>this.floatVal;
    return fallback;
  }

  asF64(fallback: f64 = 0.0): f64 {
    if (this.kind == JsonKind.Float) return this.floatVal;
    if (this.kind == JsonKind.Int) return <f64>this.intVal;
    return fallback;
  }

  asString(fallback: string = ""): string {
    return this.kind == JsonKind.String ? this.strVal : fallback;
  }

  asStringOrNull(): string | null {
    return this.kind == JsonKind.String ? this.strVal : null;
  }

  asArray(): Array<JsonValue> {
    const arr = this.arrVal;
    return arr !== null ? arr : [];
  }

  asStringArray(): Array<string> {
    const arr = this.arrVal;
    if (arr === null) return [];
    const out = new Array<string>();
    for (let i = 0; i < arr.length; i++) {
      if (arr[i].kind == JsonKind.String) {
        out.push(arr[i].strVal);
      }
    }
    return out;
  }

  asMap(): Map<string, JsonValue> {
    const obj = this.objVal;
    return obj !== null ? obj : new Map<string, JsonValue>();
  }

  /** Appends a value when this `JsonValue` is an array. */
  push(value: JsonValue): JsonValue {
    const arr = this.arrVal;
    if (arr !== null) {
      arr.push(value);
    }
    return this;
  }

  /** Sets a property when this `JsonValue` is an object. */
  set(key: string, value: JsonValue): JsonValue {
    const obj = this.objVal;
    if (obj !== null) {
      obj.set(key, value);
    }
    return this;
  }

  setString(key: string, value: string): JsonValue {
    return this.set(key, JsonValue.string(value));
  }

  setI64(key: string, value: i64): JsonValue {
    return this.set(key, JsonValue.int(value));
  }

  setI32(key: string, value: i32): JsonValue {
    return this.set(key, JsonValue.i32(value));
  }

  setF64(key: string, value: f64): JsonValue {
    return this.set(key, JsonValue.float(value));
  }

  setBool(key: string, value: bool): JsonValue {
    return this.set(key, JsonValue.bool(value));
  }

  setNull(key: string): JsonValue {
    return this.set(key, JsonValue.nullValue());
  }

  has(key: string): bool {
    const obj = this.objVal;
    return obj !== null ? obj.has(key) : false;
  }

  get(key: string): JsonValue | null {
    const obj = this.objVal;
    if (obj === null || !obj.has(key)) return null;
    return obj.get(key);
  }

  getString(key: string): string | null {
    const v = this.get(key);
    return v !== null ? v.asStringOrNull() : null;
  }

  getStringOr(key: string, fallback: string): string {
    const v = this.get(key);
    return v !== null && v.kind == JsonKind.String ? v.strVal : fallback;
  }

  getI64(key: string, fallback: i64 = 0): i64 {
    const v = this.get(key);
    return v !== null ? v.asI64(fallback) : fallback;
  }

  getI32(key: string, fallback: i32 = 0): i32 {
    const v = this.get(key);
    return v !== null ? v.asI32(fallback) : fallback;
  }

  getF64(key: string, fallback: f64 = 0.0): f64 {
    const v = this.get(key);
    return v !== null ? v.asF64(fallback) : fallback;
  }

  getBool(key: string, fallback: bool = false): bool {
    const v = this.get(key);
    return v !== null ? v.asBool(fallback) : fallback;
  }

  getArray(key: string): Array<JsonValue> | null {
    const v = this.get(key);
    if (v === null || v.kind != JsonKind.Array) return null;
    return v.arrVal;
  }

  getObject(key: string): JsonValue | null {
    const v = this.get(key);
    if (v === null || v.kind != JsonKind.Object) return null;
    return v;
  }

  /** Serializes this value to compact UTF-16 JSON text. */
  stringify(): string {
    const parts = new Array<string>();
    writeJson(this, parts);
    return parts.join("");
  }
}

function writeJson(val: JsonValue, out: Array<string>): void {
  switch (val.kind) {
    case JsonKind.Null:
      out.push("null");
      break;
    case JsonKind.Bool:
      out.push(val.asBool() ? "true" : "false");
      break;
    case JsonKind.Int:
      out.push(val.asI64().toString());
      break;
    case JsonKind.Float: {
      const f = val.asF64();
      if (isNaN(f) || !isFinite(f)) {
        out.push("null");
      } else {
        out.push(f.toString());
      }
      break;
    }
    case JsonKind.String:
      writeEscapedString(val.asString(), out);
      break;
    case JsonKind.Array: {
      const arr = val.asArray();
      out.push("[");
      for (let i = 0; i < arr.length; i++) {
        if (i > 0) out.push(",");
        writeJson(arr[i], out);
      }
      out.push("]");
      break;
    }
    case JsonKind.Object: {
      const map = val.asMap();
      const keys = map.keys();
      out.push("{");
      for (let i = 0; i < keys.length; i++) {
        if (i > 0) out.push(",");
        const k = keys[i];
        writeEscapedString(k, out);
        out.push(":");
        writeJson(map.get(k), out);
      }
      out.push("}");
      break;
    }
  }
}

const HEX_CHARS: string = "0123456789abcdef";

function writeEscapedString(s: string, out: Array<string>): void {
  out.push('"');
  let start: i32 = 0;
  const len = s.length;
  for (let i = 0; i < len; i++) {
    const c = s.charCodeAt(i);
    if (c == 0x22 || c == 0x5c || c < 0x20) {
      if (i > start) {
        out.push(s.slice(start, i));
      }
      if (c == 0x22) {
        out.push('\\"');
      } else if (c == 0x5c) {
        out.push("\\\\");
      } else if (c == 0x08) {
        out.push("\\b");
      } else if (c == 0x0c) {
        out.push("\\f");
      } else if (c == 0x0a) {
        out.push("\\n");
      } else if (c == 0x0d) {
        out.push("\\r");
      } else if (c == 0x09) {
        out.push("\\t");
      } else {
        out.push("\\u00");
        out.push(HEX_CHARS.charAt((c >> 4) & 0xf));
        out.push(HEX_CHARS.charAt(c & 0xf));
      }
      start = i + 1;
    }
  }
  if (start < len) {
    out.push(s.slice(start, len));
  }
  out.push('"');
}

let _lastParseError: string | null = null;

class JsonParser {
  private readonly src: string;
  private readonly len: i32;
  private pos: i32 = 0;
  error: string | null = null;

  constructor(src: string) {
    this.src = src;
    this.len = src.length;
  }

  private fail(msg: string): JsonValue | null {
    if (this.error === null) {
      this.error = msg + " at index " + this.pos.toString();
    }
    return null;
  }

  private skipWs(): void {
    while (this.pos < this.len) {
      const c = this.src.charCodeAt(this.pos);
      if (c == 0x20 || c == 0x09 || c == 0x0a || c == 0x0d) {
        this.pos++;
      } else {
        break;
      }
    }
  }

  parseRoot(): JsonValue | null {
    this.skipWs();
    if (this.pos >= this.len) {
      return this.fail("unexpected end of JSON input");
    }
    const val = this.parseValue(0);
    if (val === null) return null;
    this.skipWs();
    if (this.pos < this.len) {
      return this.fail("unexpected trailing characters");
    }
    return val;
  }

  private parseValue(depth: i32): JsonValue | null {
    if (depth > MAX_JSON_DEPTH) {
      return this.fail("JSON nesting depth exceeded");
    }
    this.skipWs();
    if (this.pos >= this.len) {
      return this.fail("unexpected end of JSON input");
    }
    const c = this.src.charCodeAt(this.pos);
    if (c == 0x7b) return this.parseObject(depth + 1); // '{'
    if (c == 0x5b) return this.parseArray(depth + 1); // '['
    if (c == 0x22) {
      const s = this.parseString();
      return s !== null ? JsonValue.string(s) : null;
    }
    if (c == 0x74) return this.parseTrue(); // 't'
    if (c == 0x66) return this.parseFalse(); // 'f'
    if (c == 0x6e) return this.parseNull(); // 'n'
    if (c == 0x2d || (c >= 0x30 && c <= 0x39)) return this.parseNumber();
    return this.fail("unexpected character");
  }

  private parseTrue(): JsonValue | null {
    if (this.pos + 4 <= this.len && this.src.slice(this.pos, this.pos + 4) == "true") {
      this.pos += 4;
      return JsonValue.bool(true);
    }
    return this.fail("invalid boolean literal");
  }

  private parseFalse(): JsonValue | null {
    if (this.pos + 5 <= this.len && this.src.slice(this.pos, this.pos + 5) == "false") {
      this.pos += 5;
      return JsonValue.bool(false);
    }
    return this.fail("invalid boolean literal");
  }

  private parseNull(): JsonValue | null {
    if (this.pos + 4 <= this.len && this.src.slice(this.pos, this.pos + 4) == "null") {
      this.pos += 4;
      return JsonValue.nullValue();
    }
    return this.fail("invalid null literal");
  }

  private parseString(): string | null {
    // Consume opening quote.
    this.pos++;
    const parts = new Array<string>();
    let segStart = this.pos;

    while (this.pos < this.len) {
      const c = this.src.charCodeAt(this.pos);
      if (c == 0x22) {
        if (this.pos > segStart) {
          parts.push(this.src.slice(segStart, this.pos));
        }
        this.pos++;
        return parts.length == 0 ? "" : parts.length == 1 ? parts[0] : parts.join("");
      }
      if (c < 0x20) {
        this.fail("unescaped control character in string");
        return null;
      }
      if (c == 0x5c) {
        if (this.pos > segStart) {
          parts.push(this.src.slice(segStart, this.pos));
        }
        this.pos++;
        if (this.pos >= this.len) {
          this.fail("unterminated escape sequence");
          return null;
        }
        const esc = this.src.charCodeAt(this.pos);
        this.pos++;
        if (esc == 0x22) parts.push('"');
        else if (esc == 0x5c) parts.push("\\");
        else if (esc == 0x2f) parts.push("/");
        else if (esc == 0x62) parts.push("\b");
        else if (esc == 0x66) parts.push("\f");
        else if (esc == 0x6e) parts.push("\n");
        else if (esc == 0x72) parts.push("\r");
        else if (esc == 0x74) parts.push("\t");
        else if (esc == 0x75) {
          if (this.pos + 4 > this.len) {
            this.fail("incomplete unicode escape");
            return null;
          }
          let code: i32 = 0;
          for (let j = 0; j < 4; j++) {
            const h = hexVal(this.src.charCodeAt(this.pos + j));
            if (h < 0) {
              this.fail("invalid hex digit in unicode escape");
              return null;
            }
            code = (code << 4) | h;
          }
          this.pos += 4;
          parts.push(String.fromCharCode(code));
        } else {
          this.fail("invalid escape sequence");
          return null;
        }
        segStart = this.pos;
      } else {
        this.pos++;
      }
    }
    this.fail("unterminated string");
    return null;
  }

  private parseNumber(): JsonValue | null {
    const start = this.pos;
    let isNeg = false;
    if (this.src.charCodeAt(this.pos) == 0x2d) {
      isNeg = true;
      this.pos++;
    }
    if (this.pos >= this.len) {
      return this.fail("invalid number");
    }

    const first = this.src.charCodeAt(this.pos);
    const intStart = this.pos;
    if (first == 0x30) {
      this.pos++;
      if (this.pos < this.len) {
        const next = this.src.charCodeAt(this.pos);
        if (next >= 0x30 && next <= 0x39) {
          return this.fail("leading zero in number");
        }
      }
    } else if (first >= 0x31 && first <= 0x39) {
      while (this.pos < this.len) {
        const c = this.src.charCodeAt(this.pos);
        if (c >= 0x30 && c <= 0x39) this.pos++;
        else break;
      }
    } else {
      return this.fail("invalid number");
    }
    const intEnd = this.pos;

    let hasFraction = false;
    if (this.pos < this.len && this.src.charCodeAt(this.pos) == 0x2e) {
      hasFraction = true;
      this.pos++;
      if (this.pos >= this.len) return this.fail("incomplete fraction in number");
      const d = this.src.charCodeAt(this.pos);
      if (d < 0x30 || d > 0x39) return this.fail("invalid fraction in number");
      while (this.pos < this.len) {
        const c = this.src.charCodeAt(this.pos);
        if (c >= 0x30 && c <= 0x39) this.pos++;
        else break;
      }
    }

    let hasExponent = false;
    if (this.pos < this.len) {
      const e = this.src.charCodeAt(this.pos);
      if (e == 0x65 || e == 0x45) {
        hasExponent = true;
        this.pos++;
        if (this.pos < this.len) {
          const sign = this.src.charCodeAt(this.pos);
          if (sign == 0x2b || sign == 0x2d) this.pos++;
        }
        if (this.pos >= this.len) return this.fail("incomplete exponent in number");
        const d = this.src.charCodeAt(this.pos);
        if (d < 0x30 || d > 0x39) return this.fail("invalid exponent in number");
        while (this.pos < this.len) {
          const c = this.src.charCodeAt(this.pos);
          if (c >= 0x30 && c <= 0x39) this.pos++;
          else break;
        }
      }
    }

    if (!hasFraction && !hasExponent) {
      // Accumulate in negative i64 space to handle i64.MIN_VALUE safely.
      let acc: i64 = 0;
      const limit: i64 = isNeg ? i64.MIN_VALUE : -i64.MAX_VALUE;
      const mulLimit: i64 = limit / 10;
      let overflow = false;
      for (let i = intStart; i < intEnd; i++) {
        const d: i64 = <i64>(this.src.charCodeAt(i) - 0x30);
        if (acc < mulLimit) {
          overflow = true;
          break;
        }
        acc *= 10;
        if (acc < limit + d) {
          overflow = true;
          break;
        }
        acc -= d;
      }
      if (!overflow) {
        return JsonValue.int(isNeg ? acc : -acc);
      }
    }

    const f = f64.parse(this.src.slice(start, this.pos));
    if (isNaN(f) || !isFinite(f)) {
      return this.fail("number out of range");
    }
    return JsonValue.float(f);
  }

  private parseArray(depth: i32): JsonValue | null {
    this.pos++; // '['
    const items = new Array<JsonValue>();
    this.skipWs();
    if (this.pos < this.len && this.src.charCodeAt(this.pos) == 0x5d) {
      this.pos++;
      return JsonValue.array(items);
    }
    while (true) {
      const elem = this.parseValue(depth);
      if (elem === null) return null;
      items.push(elem);
      this.skipWs();
      if (this.pos >= this.len) {
        return this.fail("unterminated array");
      }
      const c = this.src.charCodeAt(this.pos);
      if (c == 0x5d) {
        this.pos++;
        return JsonValue.array(items);
      }
      if (c != 0x2c) {
        return this.fail("expected ',' or ']' in array");
      }
      this.pos++;
    }
  }

  private parseObject(depth: i32): JsonValue | null {
    this.pos++; // '{'
    const obj = JsonValue.object();
    this.skipWs();
    if (this.pos < this.len && this.src.charCodeAt(this.pos) == 0x7d) {
      this.pos++;
      return obj;
    }
    while (true) {
      this.skipWs();
      if (this.pos >= this.len || this.src.charCodeAt(this.pos) != 0x22) {
        return this.fail("expected string key in object");
      }
      const key = this.parseString();
      if (key === null) return null;
      this.skipWs();
      if (this.pos >= this.len || this.src.charCodeAt(this.pos) != 0x3a) {
        return this.fail("expected ':' after object key");
      }
      this.pos++;
      const val = this.parseValue(depth);
      if (val === null) return null;
      obj.set(key, val);
      this.skipWs();
      if (this.pos >= this.len) {
        return this.fail("unterminated object");
      }
      const c = this.src.charCodeAt(this.pos);
      if (c == 0x7d) {
        this.pos++;
        return obj;
      }
      if (c != 0x2c) {
        return this.fail("expected ',' or '}' in object");
      }
      this.pos++;
    }
  }
}

function hexVal(c: i32): i32 {
  if (c >= 0x30 && c <= 0x39) return c - 0x30;
  if (c >= 0x61 && c <= 0x66) return c - 0x61 + 10;
  if (c >= 0x41 && c <= 0x46) return c - 0x41 + 10;
  return -1;
}

/** Static JSON parse/stringify helpers. */
export namespace Json {
  /** Parses a JSON string, returning `null` if invalid (see `Json.lastError()`). */
  export function parse(input: string): JsonValue | null {
    const parser = new JsonParser(input);
    const result = parser.parseRoot();
    _lastParseError = parser.error;
    return result;
  }

  /** Serializes a `JsonValue` to compact JSON text. */
  export function stringify(value: JsonValue): string {
    return value.stringify();
  }

  /** Returns the parse error message from the most recent `Json.parse` call, if any. */
  export function lastError(): string | null {
    return _lastParseError;
  }
}
