//! Standard Base64 (RFC 4648) encoding and decoding without external dependencies.

use crate::abi::Error;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes arbitrary bytes as standard Base64 with `=` padding.
pub fn encode(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);

        out.push(ALPHABET[(b0 >> 2) as usize] as char);
        out.push(ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_char(b: u8) -> Result<u8, Error> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(Error::Base64("invalid base64 character")),
    }
}

/// Decodes a standard Base64 string (with `=` padding) into raw bytes.
pub fn decode(input: &str) -> Result<Vec<u8>, Error> {
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err(Error::Base64("base64 length must be a multiple of 4"));
    }

    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let last_chunk_start = bytes.len() - 4;
    for (offset, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = offset * 4 == last_chunk_start;
        let a = decode_char(chunk[0])?;
        let b = decode_char(chunk[1])?;
        let pad_c = chunk[2] == b'=';
        let pad_d = chunk[3] == b'=';

        if (pad_c || pad_d) && !is_last {
            return Err(Error::Base64("unexpected padding before end of input"));
        }
        if pad_c && !pad_d {
            return Err(Error::Base64("invalid base64 padding"));
        }

        out.push((a << 2) | (b >> 4));
        if !pad_c {
            let c = decode_char(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if !pad_d {
                let d = decode_char(chunk[3])?;
                out.push((c << 6) | d);
            } else if (c & 0x03) != 0 {
                return Err(Error::Base64("non-zero trailing padding bits"));
            }
        } else if (b & 0x0F) != 0 {
            return Err(Error::Base64("non-zero trailing padding bits"));
        }
    }
    Ok(out)
}
