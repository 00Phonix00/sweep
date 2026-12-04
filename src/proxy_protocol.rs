//! The PROXY protocol (v1 text and v2 binary) that load balancers such as HAProxy,
//! nginx and TCPShield put in front of a connection to pass on the client's real address.
//! <https://www.haproxy.org/download/2.9/doc/proxy-protocol.txt>

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::{Context, Result, bail, ensure};
use tokio::io::{AsyncRead, AsyncReadExt};

const V2_SIGNATURE: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";
/// Longest v1 header, CRLF included.
const V1_MAX: usize = 107;

/// Reads the header at the start of `stream`, consuming exactly its bytes.
/// Returns the client's address, or `None` when the header carries none
/// (v1 `UNKNOWN`, v2 `LOCAL` health checks, or a non-TCP address family).
pub async fn read_header<R: AsyncRead + Unpin>(stream: &mut R) -> Result<Option<SocketAddr>> {
    // Every valid header is at least 12 bytes long ("PROXY UNKNOWN\r\n" is 15).
    let mut start = [0u8; 12];
    stream
        .read_exact(&mut start)
        .await
        .context("reading PROXY header")?;
    if start == V2_SIGNATURE {
        return read_v2(stream).await;
    }
    if !start.starts_with(b"PROXY ") {
        bail!("connection did not start with a PROXY protocol header");
    }
    let mut line = start.to_vec();
    while !line.ends_with(b"\r\n") {
        ensure!(line.len() < V1_MAX, "PROXY v1 header too long");
        line.push(stream.read_u8().await?);
    }
    parse_v1(&line[..line.len() - 2])
}

fn parse_v1(line: &[u8]) -> Result<Option<SocketAddr>> {
    let line = std::str::from_utf8(line).context("PROXY v1 header is not ASCII")?;
    let parts: Vec<&str> = line.split(' ').collect();
    match parts.get(1) {
        Some(&"UNKNOWN") => Ok(None),
        Some(&"TCP4") | Some(&"TCP6") => {
            ensure!(parts.len() == 6, "malformed PROXY v1 header");
            let ip: IpAddr = parts[2].parse().context("bad source address")?;
            let port: u16 = parts[4].parse().context("bad source port")?;
            Ok(Some(SocketAddr::new(ip, port)))
        }
        _ => bail!("unsupported PROXY v1 protocol"),
    }
}

async fn read_v2<R: AsyncRead + Unpin>(stream: &mut R) -> Result<Option<SocketAddr>> {
    let ver_cmd = stream.read_u8().await?;
    let family = stream.read_u8().await?;
    let len = stream.read_u16().await? as usize;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;

    ensure!(ver_cmd >> 4 == 2, "unsupported PROXY protocol version");
    match ver_cmd & 0x0F {
        0x0 => return Ok(None), // LOCAL: the balancer's own connection (health check)
        0x1 => {}
        _ => bail!("unknown PROXY v2 command"),
    }
    let addr = match family {
        // TCP over IPv4: src(4) dst(4) src_port(2) dst_port(2)
        0x11 => {
            ensure!(body.len() >= 12, "short PROXY v2 IPv4 address");
            let ip = Ipv4Addr::new(body[0], body[1], body[2], body[3]);
            let port = u16::from_be_bytes([body[8], body[9]]);
            SocketAddr::new(ip.into(), port)
        }
        // TCP over IPv6: src(16) dst(16) src_port(2) dst_port(2)
        0x21 => {
            ensure!(body.len() >= 36, "short PROXY v2 IPv6 address");
            let octets: [u8; 16] = body[..16].try_into().unwrap();
            let port = u16::from_be_bytes([body[32], body[33]]);
            SocketAddr::new(Ipv6Addr::from(octets).into(), port)
        }
        _ => return Ok(None), // UDP, unix sockets, unspecified
    };
    Ok(Some(addr))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn parse(bytes: &[u8]) -> (Result<Option<SocketAddr>>, Vec<u8>) {
        let mut r = bytes;
        let res = read_header(&mut r).await;
        (res, r.to_vec())
    }

    #[tokio::test]
    async fn v1_tcp4_stops_at_crlf() {
        let (addr, rest) = parse(b"PROXY TCP4 203.0.113.7 10.0.0.1 51234 25565\r\n\x10\x00").await;
        assert_eq!(addr.unwrap(), Some("203.0.113.7:51234".parse().unwrap()));
        assert_eq!(rest, [0x10, 0x00]);
    }

    #[tokio::test]
    async fn v1_tcp6_and_unknown() {
        let (addr, _) = parse(b"PROXY TCP6 2001:db8::1 2001:db8::2 4000 25565\r\n").await;
        assert_eq!(addr.unwrap(), Some("[2001:db8::1]:4000".parse().unwrap()));
        let (addr, _) = parse(b"PROXY UNKNOWN\r\n").await;
        assert_eq!(addr.unwrap(), None);
    }

    #[tokio::test]
    async fn v2_ipv4_and_local() {
        let mut h = V2_SIGNATURE.to_vec();
        h.extend([
            0x21, 0x11, 0, 12, 198, 51, 100, 9, 10, 0, 0, 1, 0x1F, 0x90, 0x63, 0xDD,
        ]);
        h.push(0xAA);
        let (addr, rest) = parse(&h).await;
        assert_eq!(addr.unwrap(), Some("198.51.100.9:8080".parse().unwrap()));
        assert_eq!(rest, [0xAA]);

        let mut h = V2_SIGNATURE.to_vec();
        h.extend([0x20, 0x00, 0, 0]);
        assert_eq!(parse(&h).await.0.unwrap(), None);
    }

    #[tokio::test]
    async fn rejects_plain_minecraft() {
        // A normal handshake (length, id 0, protocol...) must not be accepted.
        let (addr, _) = parse(&[
            0x10, 0x00, 0xFF, 0x05, 9, b'l', b'o', b'c', b'a', b'l', b'h', b'o', b's',
        ])
        .await;
        assert!(addr.is_err());
    }
}
