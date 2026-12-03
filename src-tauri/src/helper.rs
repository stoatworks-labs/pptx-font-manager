//! A loopback listener that tells the PowerPoint add-in what is installed.
//!
//! The add-in's task pane is a webview, and on macOS that webview cannot see
//! any font that did not ship with the OS: measured on macOS 26.4 in a
//! WKWebView, Arial and Gill Sans answer the canvas probe and Aptos and
//! Segoe UI, sitting in /Library/Fonts, do not. Nothing a page can do gets
//! past that, so the pane asks this app, which reads the real font list.
//!
//! **Why the answer is a picture.** The pane is an https page and this is
//! plain http. WebKit refuses `fetch`, XHR and WebSocket from one to the other
//! as mixed content, loopback or not — but it still loads an *image*. So the
//! reply is a PNG whose pixels are the JSON: the pane draws it to a canvas and
//! reads the bytes back. That needs a CORS-approved image, which is also what
//! keeps the font list away from every other page — see `ALLOWED_ORIGINS`.
//!
//! Only std: one request per connection, a few hundred bytes of headers, and a
//! reply built in memory. An HTTP crate would be most of the code here.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use crate::fonts::{self, Inventory};

/// Fixed, because the add-in has to know it without being told.
pub const PORT: u16 = 47538;

/// The only pages that may read the reply: the hosted add-in, and its dev
/// server. Anything else gets a 403 and no font list — a page that could read
/// this would have a very good browser fingerprint.
const ALLOWED_ORIGINS: [&str; 2] = [
    "https://pptx-font-manager-addin.stoatworks-labs.com",
    "https://localhost:3000",
];

/// Bump when the reply's shape changes in a way an older pane cannot read.
const PROTOCOL: u32 = 1;

const MAX_HEAD: usize = 64 * 1024;
const MAX_WANTED: usize = 512;
const MAX_NAME: usize = 200;

/// Start listening, on its own thread. Never fatal: if the port is taken the
/// app runs as before and the add-in falls back to its own probe.
pub fn start() {
    thread::spawn(|| {
        if let Err(e) = serve() {
            eprintln!("add-in helper not started on 127.0.0.1:{PORT}: {e}");
        }
    });
}

/// Listen until the process ends. Loopback only — never reachable from the
/// network, whatever the firewall says.
pub fn serve() -> std::io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, PORT))?;
    for stream in listener.incoming().flatten() {
        thread::spawn(move || handle(stream));
    }
    Ok(())
}

fn handle(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
        if head.len() > MAX_HEAD {
            return;
        }
    }
    let reply = respond(&String::from_utf8_lossy(&head), &|wanted| fonts::inventory(wanted));
    let _ = stream.write_all(&reply);
    let _ = stream.flush();
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn plain(status: &str, extra: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
}

/// The whole request-to-reply decision, with the font list passed in so it can
/// be tested without one.
fn respond(head: &str, inventory: &dyn Fn(&[String]) -> Result<Inventory, String>) -> Vec<u8> {
    let mut parts = head.lines().next().unwrap_or("").split(' ');
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));

    // A page that is not us cannot make a browser send a different Host, so
    // this is what stops a DNS name pointed at 127.0.0.1 from being let in.
    let host = header(head, "host").unwrap_or("");
    if host != format!("127.0.0.1:{PORT}") && host != format!("localhost:{PORT}") {
        return plain("403 Forbidden", "");
    }
    let Some(origin) = header(head, "origin").filter(|o| ALLOWED_ORIGINS.contains(o)) else {
        return plain("403 Forbidden", "");
    };
    let cors = format!("Access-Control-Allow-Origin: {origin}\r\nVary: Origin\r\n");

    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/v1/inventory.png" {
        return plain("404 Not Found", &cors);
    }
    match method {
        "GET" => {}
        // Chromium asks before letting a public page reach a private address.
        "OPTIONS" => {
            return plain(
                "204 No Content",
                &format!("{cors}Access-Control-Allow-Methods: GET\r\nAccess-Control-Allow-Private-Network: true\r\n"),
            )
        }
        _ => return plain("405 Method Not Allowed", &cors),
    }

    let wanted: Vec<String> = query
        .split('&')
        .filter_map(|pair| pair.strip_prefix("wanted="))
        .map(percent_decode)
        .filter(|name| !name.is_empty() && name.chars().count() <= MAX_NAME)
        .take(MAX_WANTED)
        .collect();

    let json = match inventory(&wanted).and_then(|inv| serde_json::to_value(inv).map_err(|e| e.to_string())) {
        Ok(mut value) => {
            value["protocol"] = PROTOCOL.into();
            value
        }
        Err(e) => serde_json::json!({ "protocol": PROTOCOL, "error": e }),
    };
    let body = png(json.to_string().as_bytes());
    let mut reply = format!(
        "HTTP/1.1 200 OK\r\n{cors}Content-Type: image/png\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nCross-Origin-Resource-Policy: cross-origin\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    reply.extend_from_slice(&body);
    reply
}

/// `%XX` and `+` decoding for one query value. Bad escapes are kept as typed.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/* ------------------------------------------------------------------ */
/* Bytes as a picture                                                  */
/* ------------------------------------------------------------------ */

/// Pixels across. The pane does not depend on it — it reads width and height
/// off the image — so this only trades row count against row length.
const WIDTH: usize = 256;

/// Wrap `payload` in a PNG: 8-bit RGB, three payload bytes a pixel, preceded
/// by a 4-byte big-endian length and padded with zeros to fill the last row.
///
/// Opaque RGB on purpose. A canvas stores premultiplied alpha, so anything
/// carried in or beside an alpha channel does not survive the round trip.
/// Stored, not compressed: the reply is tens of kilobytes over loopback, and
/// this way there is no deflate implementation to get wrong.
fn png(payload: &[u8]) -> Vec<u8> {
    let mut data = (payload.len() as u32).to_be_bytes().to_vec();
    data.extend_from_slice(payload);
    let row = WIDTH * 3;
    let height = data.len().div_ceil(row).max(1);
    data.resize(height * row, 0);

    // Each scanline is prefixed with its filter type; 0 is "none".
    let mut raw = Vec::with_capacity(data.len() + height);
    for line in data.chunks(row) {
        raw.push(0);
        raw.extend_from_slice(line);
    }

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(WIDTH as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8 bits, RGB, deflate, no filter, no interlace

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &zlib_stored(&raw));
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// A zlib stream made only of stored blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut blocks = data.chunks(0xFFFF).peekable();
    if blocks.peek().is_none() {
        out.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(block) = blocks.next() {
        let len = block.len() as u16;
        out.push(u8::from(blocks.peek().is_none()));
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { crc >> 1 ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    b << 16 | a
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://pptx-font-manager-addin.stoatworks-labs.com";

    fn request(method: &str, target: &str, host: &str, origin: Option<&str>) -> String {
        let origin = origin.map(|o| format!("Origin: {o}\r\n")).unwrap_or_default();
        format!("{method} {target} HTTP/1.1\r\nhost: {host}\r\n{origin}\r\n")
    }

    fn fake(wanted: &[String]) -> Result<Inventory, String> {
        Ok(Inventory {
            families: vec!["Aptos".into(), "Ünïcode".into()],
            faces: wanted.to_vec(),
            family_files: vec![],
        })
    }

    fn status(reply: &[u8]) -> String {
        String::from_utf8_lossy(reply).lines().next().unwrap_or("").to_string()
    }

    /// Undo `png`: find IDAT, walk its stored blocks, drop the filter bytes.
    fn unpng(png: &[u8]) -> Vec<u8> {
        let at = png.windows(4).position(|w| w == b"IDAT").unwrap();
        let len = u32::from_be_bytes(png[at - 4..at].try_into().unwrap()) as usize;
        let z = &png[at + 4..at + 4 + len];
        let (mut raw, mut i) = (Vec::new(), 2);
        loop {
            let last = z[i] == 1;
            let n = u16::from_le_bytes([z[i + 1], z[i + 2]]) as usize;
            raw.extend_from_slice(&z[i + 5..i + 5 + n]);
            i += 5 + n;
            if last {
                break;
            }
        }
        assert_eq!(adler32(&raw).to_be_bytes(), z[i..i + 4]);
        let data: Vec<u8> = raw.chunks(WIDTH * 3 + 1).flat_map(|l| l[1..].to_vec()).collect();
        let n = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        data[4..4 + n].to_vec()
    }

    #[test]
    fn checksums_match_the_published_values() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn a_payload_survives_the_png() {
        for size in [0usize, 1, 763, 764, 765, 70_000, 200_000] {
            let payload: Vec<u8> = (0..size).map(|i| (i * 7 % 256) as u8).collect();
            assert_eq!(unpng(&png(&payload)), payload, "size {size}");
        }
    }

    #[test]
    fn the_add_in_gets_the_inventory() {
        let host = format!("127.0.0.1:{PORT}");
        let reply = respond(
            &request("GET", "/v1/inventory.png?wanted=Segoe%20UI%20Black&wanted=Gill+Sans&t=1", &host, Some(ORIGIN)),
            &fake,
        );
        assert_eq!(status(&reply), "HTTP/1.1 200 OK");
        let head_end = reply.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = String::from_utf8_lossy(&reply[..head_end]).to_string();
        assert!(head.contains(&format!("Access-Control-Allow-Origin: {ORIGIN}\r\n")));
        let json: serde_json::Value = serde_json::from_slice(&unpng(&reply[head_end..])).unwrap();
        assert_eq!(json["protocol"], 1);
        assert_eq!(json["families"], serde_json::json!(["Aptos", "Ünïcode"]));
        assert_eq!(json["faces"], serde_json::json!(["Segoe UI Black", "Gill Sans"]));
        assert!(json["familyFiles"].is_array());
    }

    #[test]
    fn nobody_else_does() {
        let host = format!("127.0.0.1:{PORT}");
        let target = "/v1/inventory.png";
        for origin in [None, Some("https://example.com"), Some("null"), Some("http://localhost:3000")] {
            assert_eq!(status(&respond(&request("GET", target, &host, origin), &fake)), "HTTP/1.1 403 Forbidden");
        }
        // A public name that resolves to 127.0.0.1 still sends its own Host.
        for host in ["evil.example:47538", "127.0.0.1", ""] {
            assert_eq!(status(&respond(&request("GET", target, host, Some(ORIGIN)), &fake)), "HTTP/1.1 403 Forbidden");
        }
    }

    #[test]
    fn other_paths_and_methods_are_refused() {
        let host = format!("localhost:{PORT}");
        assert_eq!(status(&respond(&request("GET", "/", &host, Some(ORIGIN)), &fake)), "HTTP/1.1 404 Not Found");
        assert_eq!(
            status(&respond(&request("POST", "/v1/inventory.png", &host, Some(ORIGIN)), &fake)),
            "HTTP/1.1 405 Method Not Allowed"
        );
        let preflight = respond(&request("OPTIONS", "/v1/inventory.png", &host, Some(ORIGIN)), &fake);
        assert_eq!(status(&preflight), "HTTP/1.1 204 No Content");
        assert!(String::from_utf8_lossy(&preflight).contains("Access-Control-Allow-Private-Network: true"));
    }

    #[test]
    fn a_failed_inventory_is_reported_not_dropped() {
        let host = format!("127.0.0.1:{PORT}");
        let reply = respond(&request("GET", "/v1/inventory.png", &host, Some(ORIGIN)), &|_| Err("no fonts".into()));
        let head_end = reply.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let json: serde_json::Value = serde_json::from_slice(&unpng(&reply[head_end..])).unwrap();
        assert_eq!(json["error"], "no fonts");
    }

    #[test]
    fn query_values_decode() {
        assert_eq!(percent_decode("Segoe%20UI+Black"), "Segoe UI Black");
        assert_eq!(percent_decode("%C3%9Cn%C3%AFcode"), "Ünïcode");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("a%zzb%4"), "a%zzb%4");
    }
}
