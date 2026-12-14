// SPDX-License-Identifier: GPL-2.0-only
//! Independent MTA v2 loopback peer integration tests
//! (replaces `scripts/test-mta-interop.py`).

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use base64::Engine as _;
use p256::ecdh::EphemeralSecret;
use p256::pkcs8::{DecodePublicKey, EncodePublicKey};
use p256::PublicKey;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, ServerConfig, ServerConnection,
    SignatureScheme, StreamOwned,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;
use tungstenite::Message;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const HOST: &str = "127.0.0.1";
const IV: &[u8; 16] = b"0102030405060708";

fn test_files() -> Vec<(&'static str, Vec<u8>)> {
    let mut large = Vec::with_capacity(256 * 8193);
    let block: Vec<u8> = (0u8..=255).collect();
    for _ in 0..8193 {
        large.extend_from_slice(&block);
    }
    vec![
        ("测试文件.txt", "互传".as_bytes().to_vec()),
        ("empty.bin", Vec::new()),
        ("large.dat", large),
    ]
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn public_b64(secret: &EphemeralSecret) -> String {
    let der = secret.public_key().to_public_key_der().unwrap();
    base64::engine::general_purpose::STANDARD.encode(der.as_bytes())
}

fn derive_aes_key(secret: &EphemeralSecret, peer: &Value) -> [u8; 16] {
    let der = base64::engine::general_purpose::STANDARD
        .decode(peer["key"].as_str().unwrap())
        .unwrap();
    let remote = PublicKey::from_public_key_der(&der).unwrap();
    let shared = secret.diffie_hellman(&remote);
    let b64 = base64::engine::general_purpose::STANDARD.encode(shared.raw_secret_bytes());
    let mut key = [0u8; 16];
    key.copy_from_slice(&b64.as_bytes()[..16]);
    key
}

fn aes_encrypt(key: &[u8; 16], text: &str) -> String {
    let ct = cbc::Encryptor::<aes::Aes128>::new(key.into(), IV.into())
        .encrypt_padded_vec_mut::<Pkcs7>(text.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(ct)
}

fn aes_decrypt(key: &[u8; 16], b64_text: &str) -> String {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64_text)
        .unwrap();
    let pt = cbc::Decryptor::<aes::Aes128>::new(key.into(), IV.into())
        .decrypt_padded_vec_mut::<Pkcs7>(&raw)
        .unwrap();
    String::from_utf8(pt).unwrap()
}

#[derive(Debug)]
struct NoVerify;
impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    #[allow(deprecated)]
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[allow(deprecated)]
fn tls_client_config() -> Arc<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify))
            .with_no_client_auth(),
    )
}

#[allow(deprecated)]
fn tls_server_config() -> Arc<ServerConfig> {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into(), HOST.into()]).unwrap();
    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap(),
    )
}

fn https_get_bytes(port: u16, path: &str) -> Vec<u8> {
    let tcp = TcpStream::connect((HOST, port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    let name = ServerName::try_from(HOST.to_string()).unwrap();
    let conn = ClientConnection::new(tls_client_config(), name).unwrap();
    let mut tls = StreamOwned::new(conn, tcp);
    let req = format!("GET {path} HTTP/1.1\r\nHost: {HOST}:{port}\r\nConnection: close\r\n\r\n");
    tls.write_all(req.as_bytes()).unwrap();
    tls.flush().unwrap();
    let mut resp = Vec::new();
    let _ = tls.read_to_end(&mut resp);
    let split = resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&resp[..split]);
    assert!(head.lines().next().unwrap().contains(" 200 "), "{head}");
    let body = &resp[split + 4..];
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        decode_chunked(body)
    } else {
        body.to_vec()
    }
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let pos = data.windows(2).position(|w| w == b"\r\n").unwrap();
        let len_str = std::str::from_utf8(&data[..pos]).unwrap().trim();
        let len = usize::from_str_radix(len_str, 16).unwrap();
        data = &data[pos + 2..];
        if len == 0 {
            break;
        }
        out.extend_from_slice(&data[..len]);
        data = &data[len + 2..];
    }
    out
}

fn peer_receive(
    to_rust: &mpsc::Sender<Value>,
    from_rust: &mpsc::Receiver<Value>,
    files: &[(&str, Vec<u8>)],
    accept: bool,
    phone: &str,
) {
    let secret = EphemeralSecret::random(&mut rand::rngs::OsRng);
    to_rust
        .send(json!({
            "state": 0,
            "key": public_b64(&secret),
            "version": "10014",
            "pv": 4,
            "isFast": 0
        }))
        .unwrap();

    let init = from_rust.recv_timeout(Duration::from_secs(15)).unwrap();
    let offer = from_rust.recv_timeout(Duration::from_secs(15)).unwrap();
    let aes_key = derive_aes_key(&secret, &init);
    assert_eq!(aes_decrypt(&aes_key, init["device_name"].as_str().unwrap()), "电脑");
    assert_eq!(
        aes_decrypt(&aes_key, init["number"].as_str().unwrap())
            .parse::<usize>()
            .unwrap(),
        files.len()
    );
    assert_eq!(aes_decrypt(&aes_key, offer["ip"].as_str().unwrap()), HOST);
    let port: u16 = aes_decrypt(&aes_key, offer["port"].as_str().unwrap())
        .parse()
        .unwrap();

    let udp = UdpSocket::bind((HOST, port + 1)).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();

    let tcp = TcpStream::connect((HOST, port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    let name = ServerName::try_from(HOST.to_string()).unwrap();
    let conn = ClientConnection::new(tls_client_config(), name).unwrap();
    let tls = StreamOwned::new(conn, tcp);
    let url = format!("wss://{HOST}:{port}/websocket");
    let (mut ws, _) = tungstenite::client(url, tls).unwrap();

    let msg0 = ws.read().unwrap().into_text().unwrap();
    assert!(msg0.starts_with("action:0:wlanBandwidth?"), "{msg0}");
    if phone != "silent" {
        let mut pkt = [0u8; 2048];
        for _ in 0..50 {
            let n = udp.recv(&mut pkt).unwrap();
            assert_eq!(n, 1400);
        }
        ws.send(Message::Text(
            r#"ack:0:wlanBandwidth?{"speed":"1.23"}"#.into(),
        ))
        .unwrap();
    }
    let msg1 = ws.read().unwrap().into_text().unwrap();
    assert!(msg1.starts_with("action:1:versionNegotiation?"), "{msg1}");
    ws.send(Message::Text(
        r#"ack:1:versionNegotiation?{"version":1,"threadLimit":1}"#.into(),
    ))
    .unwrap();

    let msg2 = ws.read().unwrap().into_text().unwrap();
    let (header, body) = msg2.split_once('?').unwrap();
    assert_eq!(header, "action:2:sendRequest");
    let req: Value = serde_json::from_str(body).unwrap();
    let task = req["id"].as_str().unwrap();
    let total: usize = files.iter().map(|(_, d)| d.len()).sum();
    assert_eq!(req["totalSize"].as_u64().unwrap() as usize, total);

    if accept {
        if phone != "silent" {
            ws.send(Message::Text("ack:2:sendRequest".into())).unwrap();
        }
        let zip_bytes = https_get_bytes(port, &format!("/download?taskId={task}"));
        let mut archive = ZipArchive::new(Cursor::new(zip_bytes)).unwrap();
        assert_eq!(archive.len(), files.len());
        let expected: BTreeMap<&str, &[u8]> =
            files.iter().map(|(n, d)| (*n, d.as_slice())).collect();
        for i in 0..archive.len() {
            let mut f = archive.by_index(i).unwrap();
            let mut got = Vec::new();
            f.read_to_end(&mut got).unwrap();
            let want = expected[f.name()];
            assert_eq!(sha256_hex(&got), sha256_hex(want));
        }
    }

    let status_type = if accept { 1 } else { 3 };
    ws.send(Message::Text(
        format!(
            "action:101:status?{}",
            json!({"taskId": task, "type": status_type})
        )
        .into(),
    ))
    .unwrap();
    let ack = ws.read().unwrap().into_text().unwrap();
    assert!(ack.starts_with("ack:101:status"), "{ack}");
    let _ = ws.close(None);
}

fn build_zip(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut z = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in files {
            z.start_file(*name, opts).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
    }
    cursor.into_inner()
}

fn peer_send(
    to_rust: &mpsc::Sender<Value>,
    from_rust: &mpsc::Receiver<Value>,
    files: &[(&str, Vec<u8>)],
    root: &Path,
    accept: bool,
    phone: &str,
) {
    let secret = EphemeralSecret::random(&mut rand::rngs::OsRng);
    let listener = TcpListener::bind((HOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server_cfg = tls_server_config();

    let downloaded = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let zip_bytes = Arc::new(build_zip(files));
    let file_count = files.len();
    let first_name = files[0].0.to_string();
    let total_size: usize =
        files.iter().map(|(_, d)| d.len()).sum::<usize>() + usize::from(phone == "chunked");
    let phone_owned = phone.to_string();
    let downloaded_srv = downloaded.clone();
    let done_srv = done.clone();
    let (ws_done_tx, ws_done_rx) = mpsc::channel::<Result<(), String>>();

    listener.set_nonblocking(true).unwrap();
    let srv_thread = thread::spawn(move || {
        let mut workers = Vec::new();
        while !done_srv.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((tcp, _)) => {
                    tcp.set_nonblocking(false).unwrap();
                    tcp.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
                    let cfg = server_cfg.clone();
                    let zip_b = zip_bytes.clone();
                    let dl = downloaded_srv.clone();
                    let ph = phone_owned.clone();
                    let first = first_name.clone();
                    let tx_done = ws_done_tx.clone();
                    workers.push(thread::spawn(move || {
                        let conn = ServerConnection::new(cfg).unwrap();
                        let mut tls = StreamOwned::new(conn, tcp);
                        // Peek the first HTTP request line by reading into a buffer
                        let mut head = Vec::new();
                        let mut b = [0u8; 1];
                        while !head.ends_with(b"\r\n\r\n") {
                            if tls.read_exact(&mut b).is_err() {
                                return;
                            }
                            head.push(b[0]);
                        }
                        let req_str = String::from_utf8_lossy(&head).into_owned();
                        let first_line = req_str.lines().next().unwrap_or("");
                        if first_line.starts_with("GET /websocket ") {
                            let ws_key = req_str
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("sec-websocket-key")
                                        .then(|| v.trim().to_string())
                                })
                                .unwrap();
                            let accept_hdr =
                                tungstenite::handshake::derive_accept_key(ws_key.as_bytes());
                            let resp = format!(
                                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept_hdr}\r\n\r\n"
                            );
                            tls.write_all(resp.as_bytes()).unwrap();
                            tls.flush().unwrap();
                            let mut ws = tungstenite::WebSocket::from_raw_socket(
                                tls,
                                tungstenite::protocol::Role::Server,
                                None,
                            );
                            let res: Result<(), String> = (|| {
                                let m0 = ws.read().map_err(|e| e.to_string())?.into_text().map_err(|e| e.to_string())?;
                                if !m0.starts_with("ack:0:wlanBandwidth?") {
                                    return Err(format!("unexpected {m0}"));
                                }
                                ws.send(Message::Text(
                                    r#"action:1:versionNegotiation?{"versions":[1],"version":1}"#.into(),
                                ))
                                .map_err(|e| e.to_string())?;
                                let m1 = ws.read().map_err(|e| e.to_string())?.into_text().map_err(|e| e.to_string())?;
                                if !m1.starts_with("ack:1:versionNegotiation?") {
                                    return Err(format!("unexpected {m1}"));
                                }
                                let req = json!({
                                    "taskId": "task01234",
                                    "fileName": first,
                                    "fileCount": file_count,
                                    "totalSize": total_size,
                                    "mimeType": "*/*"
                                });
                                ws.send(Message::Text(format!("action:2:sendRequest?{req}").into()))
                                    .map_err(|e| e.to_string())?;
                                if accept {
                                    let m2 = ws.read().map_err(|e| e.to_string())?.into_text().map_err(|e| e.to_string())?;
                                    if m2 != "ack:2:sendRequest" {
                                        return Err(format!("expected ack:2:sendRequest, got {m2}"));
                                    }
                                }
                                let m3 = ws.read().map_err(|e| e.to_string())?.into_text().map_err(|e| e.to_string())?;
                                let (h, b) = m3.split_once('?').ok_or("missing ? in status")?;
                                if !h.ends_with(":status") {
                                    return Err(format!("expected :status, got {h}"));
                                }
                                let body: Value = serde_json::from_str(b).map_err(|e| e.to_string())?;
                                let want_type = if accept { 1 } else { 3 };
                                if body["type"].as_i64() != Some(want_type) {
                                    return Err(format!("unexpected status body: {body}"));
                                }
                                Ok(())
                            })();
                            let _ = tx_done.send(res);
                        } else if first_line.starts_with("GET /download?taskId=task01234 ") {
                            assert!(accept);
                            dl.store(true, Ordering::Release);
                            if ph == "chunked" {
                                tls.write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                                )
                                .unwrap();
                                for chunk in zip_b.chunks(60_000) {
                                    let hdr = format!("{:x}\r\n", chunk.len());
                                    tls.write_all(hdr.as_bytes()).unwrap();
                                    tls.write_all(chunk).unwrap();
                                    tls.write_all(b"\r\n").unwrap();
                                }
                                tls.write_all(b"0\r\n\r\n").unwrap();
                            } else {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    zip_b.len()
                                );
                                tls.write_all(hdr.as_bytes()).unwrap();
                                tls.write_all(&zip_b).unwrap();
                            }
                            tls.flush().unwrap();
                        }
                    }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        for w in workers {
            let _ = w.join();
        }
    });

    let state = from_rust.recv_timeout(Duration::from_secs(15)).unwrap();
    let aes_key = derive_aes_key(&secret, &state);
    to_rust
        .send(json!({
            "key": public_b64(&secret),
            "device_name": aes_encrypt(&aes_key, "手机"),
            "number": aes_encrypt(&aes_key, &files.len().to_string()),
            "version": aes_encrypt(&aes_key, "10014"),
            "type": aes_encrypt(&aes_key, "*/*"),
            "pv": 4
        }))
        .unwrap();
    to_rust
        .send(json!({
            "wlan": "wlan",
            "ip": aes_encrypt(&aes_key, HOST),
            "port": aes_encrypt(&aes_key, &port.to_string())
        }))
        .unwrap();

    ws_done_rx
        .recv_timeout(Duration::from_secs(20))
        .unwrap()
        .unwrap();
    done.store(true, Ordering::Release);
    srv_thread.join().unwrap();

    assert_eq!(downloaded.load(Ordering::Acquire), accept);
    let saved = root.join("saved");
    if accept {
        for (name, data) in files {
            assert_eq!(sha256_hex(&fs::read(saved.join(name)).unwrap()), sha256_hex(data));
        }
    } else {
        assert!(!saved.exists());
    }
}

fn check_case(send: bool, accept: bool, phone: &str) {
    let files = test_files();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut paths = Vec::new();
    for (name, data) in &files {
        let p = root.join(name);
        fs::write(&p, data).unwrap();
        paths.push(p);
    }

    let (to_rust_tx, to_rust_rx) = mpsc::channel::<Value>();
    let (from_rust_tx, from_rust_rx) = mpsc::channel::<Value>();

    let saved = root.join("saved");
    let rust_thread = thread::spawn(move || {
        nekodrop_mta::selftest::interop_with_io(
            send,
            accept,
            saved,
            paths,
            move || to_rust_rx.recv_timeout(Duration::from_secs(15)).map_err(Into::into),
            move |line| {
                let v: Value = serde_json::from_str(&line)?;
                from_rust_tx.send(v)?;
                Ok(())
            },
        )
    });

    if send {
        peer_receive(&to_rust_tx, &from_rust_rx, &files, accept, phone);
    } else {
        peer_send(&to_rust_tx, &from_rust_rx, &files, &root, accept, phone);
    }
    rust_thread.join().unwrap().unwrap();
}

#[test]
fn mta_independent_peer_all_scenarios() {
    for send in [true, false] {
        for accept in [true, false] {
            check_case(send, accept, "normal");
        }
    }
    // A phone that answers neither the bandwidth test nor the request, only downloads.
    check_case(true, true, "silent");
    // OnePlus: chunked transfer encoding with no Content-Length.
    check_case(false, true, "chunked");
}
