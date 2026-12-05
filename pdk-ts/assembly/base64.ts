const ALPHABET: string = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/** Encodes raw bytes to standard Base64 with `=` padding. */
export function base64Encode(bytes: Uint8Array): string {
  const len = bytes.length;
  if (len == 0) return "";
  const out = new Array<string>();
  let i: i32 = 0;
  while (i < len) {
    const b0 = <u32>unchecked(bytes[i++]);
    const hasB1 = i < len;
    const b1 = hasB1 ? <u32>unchecked(bytes[i++]) : 0;
    const hasB2 = i < len;
    const b2 = hasB2 ? <u32>unchecked(bytes[i++]) : 0;

    const triple = (b0 << 16) | (b1 << 8) | b2;
    out.push(ALPHABET.charAt((triple >> 18) & 0x3f));
    out.push(ALPHABET.charAt((triple >> 12) & 0x3f));
    out.push(hasB1 ? ALPHABET.charAt((triple >> 6) & 0x3f) : "=");
    out.push(hasB2 ? ALPHABET.charAt(triple & 0x3f) : "=");
  }
  return out.join("");
}

function decodeChar(c: i32): i32 {
  if (c >= 0x41 && c <= 0x5a) return c - 0x41;
  if (c >= 0x61 && c <= 0x7a) return c - 0x61 + 26;
  if (c >= 0x30 && c <= 0x39) return c - 0x30 + 52;
  if (c == 0x2b) return 62;
  if (c == 0x2f) return 63;
  return -1;
}

/** Decodes standard Base64 with `=` padding, returning `null` on invalid input. */
export function base64Decode(input: string): Uint8Array | null {
  const len = input.length;
  if (len == 0) return new Uint8Array(0);
  if ((len & 3) != 0) return null;

  let padding: i32 = 0;
  if (input.charCodeAt(len - 1) == 0x3d) padding++;
  if (input.charCodeAt(len - 2) == 0x3d) padding++;

  const outLen = (len >> 2) * 3 - padding;
  const out = new Uint8Array(outLen);
  let outPos: i32 = 0;

  for (let i = 0; i < len; i += 4) {
    const c0 = decodeChar(input.charCodeAt(i));
    const c1 = decodeChar(input.charCodeAt(i + 1));
    if (c0 < 0 || c1 < 0) return null;

    const ch2 = input.charCodeAt(i + 2);
    const ch3 = input.charCodeAt(i + 3);
    const isLast = i + 4 == len;

    if (ch2 == 0x3d) {
      if (!isLast || ch3 != 0x3d || (c1 & 0x0f) != 0) return null;
      unchecked((out[outPos++] = <u8>((c0 << 2) | (c1 >> 4))));
      break;
    }

    const c2 = decodeChar(ch2);
    if (c2 < 0) return null;

    if (ch3 == 0x3d) {
      if (!isLast || (c2 & 0x03) != 0) return null;
      unchecked((out[outPos++] = <u8>((c0 << 2) | (c1 >> 4))));
      unchecked((out[outPos++] = <u8>(((c1 & 0x0f) << 4) | (c2 >> 2))));
      break;
    }

    const c3 = decodeChar(ch3);
    if (c3 < 0) return null;
    unchecked((out[outPos++] = <u8>((c0 << 2) | (c1 >> 4))));
    unchecked((out[outPos++] = <u8>(((c1 & 0x0f) << 4) | (c2 >> 2))));
    unchecked((out[outPos++] = <u8>(((c2 & 0x03) << 6) | c3)));
  }

  return out;
}
