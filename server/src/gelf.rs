//! GELF input, so Docker's built-in `gelf` log driver can send every container's stdout and stderr here with no agent.
//! On when KLEPSYDRA_GELF_ADDR is set (e.g. 0.0.0.0:12201): it listens on UDP and TCP at that address and stores the
//! logs in the project named by KLEPSYDRA_GELF_PROJECT (an id or a name). GELF has no authentication: keep the port
//! on a private network.

use crate::logs::{line, record, store, text, time, LogRow};
use crate::AppState;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;
use uuid::Uuid;

const MAX: u64 = 1 << 20; // one message, unzipped

pub async fn start(st: AppState) {
    let Some(addr) = std::env::var("KLEPSYDRA_GELF_ADDR").ok().filter(|s| !s.trim().is_empty()) else { return };
    let name = std::env::var("KLEPSYDRA_GELF_PROJECT").unwrap_or_default();
    let project: Option<Uuid> = sqlx::query_scalar("SELECT id FROM projects WHERE id::text = $1 OR name = $1 LIMIT 1")
        .bind(name.trim()).fetch_optional(&st.db).await.expect("cannot read projects");
    let Some(project) = project else {
        panic!("KLEPSYDRA_GELF_ADDR is set, but KLEPSYDRA_GELF_PROJECT ({name:?}) names no project: give a project id or name");
    };
    let udp = tokio::net::UdpSocket::bind(&addr).await.expect("cannot bind the GELF UDP address");
    let tcp = tokio::net::TcpListener::bind(&addr).await.expect("cannot bind the GELF TCP address");
    eprintln!("GELF logs on {addr} (udp, tcp) into project {project}");
    let (tx, rx) = mpsc::channel::<LogRow>(100_000);
    tokio::spawn(batches(st, project, rx));
    tokio::spawn(read_udp(udp, tx.clone()));
    tokio::spawn(async move {
        while let Ok((conn, _)) = tcp.accept().await {
            tokio::spawn(read_tcp(conn, tx.clone()));
        }
    });
}

/// One ClickHouse insert a second (or per 5000 lines): many small inserts would slow ClickHouse down.
async fn batches(st: AppState, project: Uuid, mut rx: mpsc::Receiver<LogRow>) {
    while let Some(first) = rx.recv().await {
        let mut rows = vec![first];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while rows.len() < 5000 {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(r)) => rows.push(r),
                _ => break,
            }
        }
        let n = rows.len();
        if let Err(e) = store(&st, project, rows).await {
            eprintln!("GELF: dropped {n} logs: {}", e.1);
        }
    }
}

async fn read_udp(sock: tokio::net::UdpSocket, tx: mpsc::Sender<LogRow>) {
    let mut buf = vec![0u8; 65536];
    // chunked messages: id -> (first seen, parts)
    #[allow(clippy::type_complexity)]
    let mut chunks: HashMap<[u8; 8], (Instant, Vec<Option<Vec<u8>>>)> = HashMap::new();
    loop {
        let Ok((n, _)) = sock.recv_from(&mut buf).await else { continue };
        let d = &buf[..n];
        let whole = if n > 12 && d[0] == 0x1e && d[1] == 0x0f {
            let (id, seq, total) = (d[2..10].try_into().unwrap(), d[10] as usize, d[11] as usize);
            if total == 0 || total > 128 || seq >= total {
                continue;
            }
            chunks.retain(|_, (t, _)| t.elapsed() < Duration::from_secs(5));
            let parts = &mut chunks.entry(id).or_insert_with(|| (Instant::now(), vec![None; total])).1;
            if parts.len() != total {
                continue;
            }
            parts[seq] = Some(d[12..].to_vec());
            if parts.iter().any(Option::is_none) {
                continue;
            }
            chunks.remove(&id).unwrap().1.into_iter().flatten().flatten().collect()
        } else {
            d.to_vec()
        };
        if let Some(r) = decode(&whole) {
            let _ = tx.try_send(r); // full: drop rather than slow the sender
        }
    }
}

/// GELF over TCP: uncompressed JSON messages, each ended by a zero byte.
async fn read_tcp(conn: tokio::net::TcpStream, tx: mpsc::Sender<LogRow>) {
    use tokio::io::AsyncReadExt;
    let mut rd = tokio::io::BufReader::new(conn);
    let mut msg = Vec::new();
    loop {
        msg.clear();
        match (&mut rd).take(MAX).read_until(0, &mut msg).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if msg.last() == Some(&0) {
            msg.pop();
        }
        if let Some(r) = decode(&msg) {
            if tx.send(r).await.is_err() {
                return;
            }
        }
    }
}

fn decode(b: &[u8]) -> Option<LogRow> {
    let mut out = Vec::new();
    match b {
        [0x1f, 0x8b, ..] => { flate2::read::GzDecoder::new(b).take(MAX).read_to_end(&mut out).ok()?; }
        [0x78, ..] => { flate2::read::ZlibDecoder::new(b).take(MAX).read_to_end(&mut out).ok()?; }
        _ => out = b.to_vec(),
    }
    row(serde_json::from_slice(&out).ok()?)
}

/// A GELF message as a log line. A container that prints JSON lines keeps its own fields; a plain line gets its level
/// from its first words, else from the stream (Docker sends stderr as level 3, stdout as 6).
fn row(v: Value) -> Option<LogRow> {
    let Value::Object(mut o) = v else { return None };
    let msg = o.remove("short_message").map(|m| text(&m))?;
    let ts = o.remove("timestamp").and_then(|t| time(&t));
    let stream_level = match o.remove("level").and_then(|l| l.as_u64()) {
        Some(0..=2) => "fatal", Some(3) => "error", Some(4) => "warn", Some(7) => "debug", _ => "info",
    };
    let service = ["_container_name", "_tag", "host"].iter()
        .find_map(|k| o.get(*k).and_then(Value::as_str).map(|s| s.trim_start_matches('/').to_string()))
        .unwrap_or_default();
    o.remove("version");
    let mut r = match msg.trim_start().starts_with('{').then(|| serde_json::from_str::<Value>(msg.trim())) {
        Some(Ok(j @ Value::Object(_))) => record(j),
        _ => line(msg.trim_end(), Some(stream_level)),
    };
    r.ts = r.ts.or(ts);
    if r.service.is_empty() {
        r.service = service;
    }
    for (k, v) in o {
        let k = k.strip_prefix('_').map(str::to_string).unwrap_or(k);
        r.attributes.entry(k).or_insert(v);
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_docker_gelf() {
        let plain = br#"{"version":"1.1","host":"h1","short_message":"INFO: started\n","timestamp":1700000000.5,"level":3,"_container_name":"/web","_image_name":"nginx"}"#;
        let r = decode(plain).unwrap();
        assert_eq!((r.level.as_str(), r.service.as_str(), r.message.as_str()), ("info", "web", "INFO: started"));
        assert_eq!(r.attributes["image_name"], "nginx");
        assert_eq!(r.ts.unwrap().timestamp_millis(), 1_700_000_000_500);

        let stderr = br#"{"short_message":"Traceback (most recent call last):","level":3,"_container_name":"api"}"#;
        assert_eq!(decode(stderr).unwrap().level, "error");

        let json_line = br#"{"short_message":"{\"msg\":\"paid\",\"level\":\"warn\",\"order\":42}","level":6,"_container_name":"shop"}"#;
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut z, json_line).unwrap();
        let r = decode(&z.finish().unwrap()).unwrap();
        assert_eq!((r.level.as_str(), r.service.as_str(), r.message.as_str()), ("warn", "shop", "paid"));
        assert_eq!(r.attributes["order"], 42);
    }
}
