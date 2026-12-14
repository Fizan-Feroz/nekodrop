// SPDX-License-Identifier: GPL-2.0-only
//! Independent loopback-only ShareMe sender integration test for `nekodrop-xiaomi`
//! (replaces `scripts/test-xiaomi-interop.py`).

use base64::Engine as _;
use des::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyInit};
use des::TdesEde3;
use ecb::{Decryptor, Encryptor};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use rand::RngCore;
use serde_json::{json, Value};
use std::fs;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::sync::{Mutex, Notify};

const HOST: &str = "127.0.0.1";
const P_HEX: &str = "ad2da572b49028ecd6e5ac40eeaf0d0a834805ba11e0aaee1357f8177a2190a3";
const G_HEX: &str = "5c6a17022bddf71c64b656da3896a97753af89782888653e6491031f19e46b70";

fn der_integer(val: &BigUint) -> Vec<u8> {
    let mut b = val.to_bytes_be();
    if b.is_empty() || (b[0] & 0x80) != 0 {
        b.insert(0, 0);
    }
    let mut out = Vec::with_capacity(2 + b.len());
    out.push(0x02);
    out.push(b.len() as u8);
    out.extend_from_slice(&b);
    out
}

fn tlv(tag: u8, data: &[u8]) -> Vec<u8> {
    assert!(data.len() < 128);
    let mut out = Vec::with_capacity(2 + data.len());
    out.push(tag);
    out.push(data.len() as u8);
    out.extend_from_slice(data);
    out
}

fn encode_dh_spki(p: &BigUint, g: &BigUint, y: &BigUint) -> String {
    let mut pg = der_integer(p);
    pg.extend_from_slice(&der_integer(g));
    let mut alg_inner = hex::decode("06092a864886f70d010301").unwrap();
    alg_inner.extend_from_slice(&tlv(0x30, &pg));
    let alg = tlv(0x30, &alg_inner);

    let mut bit_inner = vec![0u8];
    bit_inner.extend_from_slice(&der_integer(y));
    let mut spki_inner = alg;
    spki_inner.extend_from_slice(&tlv(0x03, &bit_inner));
    base64::engine::general_purpose::STANDARD.encode(tlv(0x30, &spki_inner))
}

fn encode_param(obj: &Value) -> String {
    let raw = obj.to_string();
    utf8_percent_encode(&raw, NON_ALPHANUMERIC).to_string()
}

fn encrypt_packet(key24: &[u8; 24], obj: &Value) -> Vec<u8> {
    let plain = obj.to_string();
    let enc = Encryptor::<TdesEde3>::new(key24.into()).encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes());
    let mut b64 = base64::engine::general_purpose::STANDARD
        .encode(enc)
        .into_bytes();
    b64.push(b'\n');
    b64
}

fn decrypt_packet(key24: &[u8; 24], line: &str) -> Value {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(line.trim())
        .unwrap();
    let plain = Decryptor::<TdesEde3>::new(key24.into())
        .decrypt_padded_vec_mut::<Pkcs7>(&raw)
        .unwrap();
    serde_json::from_slice(&plain).unwrap()
}

async fn next_event(lines: &mut BufReader<tokio::process::ChildStdout>, kinds: &[&str]) -> Value {
    loop {
        let mut line = String::new();
        let n = lines.read_line(&mut line).await.unwrap();
        assert!(n > 0, "nekodrop-xiaomi stdout closed unexpectedly");
        let obj: Value = serde_json::from_str(&line).unwrap();
        if let Some(ev) = obj["event"].as_str() {
            if kinds.contains(&ev) {
                return obj;
            }
        }
    }
}

#[tokio::test]
async fn shareme_independent_sender_all_cases() {
    let exe = env!("CARGO_BIN_EXE_nekodrop-xiaomi");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();

    let p = BigUint::parse_bytes(P_HEX.as_bytes(), 16).unwrap();
    let g = BigUint::parse_bytes(G_HEX.as_bytes(), 16).unwrap();

    let mut proc = Command::new(exe)
        .args(["--address", HOST, "--folder"])
        .arg(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = proc.stdin.take().unwrap();
    let mut stdout = BufReader::new(proc.stdout.take().unwrap());

    let res = tokio::time::timeout(Duration::from_secs(40), async {
        let ready = next_event(&mut stdout, &["pairing_ready"]).await;
        let port = ready["port"].as_u64().unwrap() as u16;

        for case in ["accept", "decline", "bad-md5", "short", "oversize", "cancel"] {
            let mut body = vec![0u8; 262_145];
            rand::thread_rng().fill_bytes(&mut body);
            let body = Arc::new(body);
            let requests = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
            let blocked = Arc::new(Notify::new());

            let http_listener = TcpListener::bind((HOST, 0)).await.unwrap();
            let hp = http_listener.local_addr().unwrap().port();
            let stop_http = Arc::new(Notify::new());

            let body_srv = body.clone();
            let reqs_srv = requests.clone();
            let blocked_srv = blocked.clone();
            let stop_srv = stop_http.clone();
            let case_name = case.to_string();
            let http_task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = stop_srv.notified() => break,
                        accepted = http_listener.accept() => {
                            let Ok((mut sock, _)) = accepted else { break };
                            let body_c = body_srv.clone();
                            let reqs_c = reqs_srv.clone();
                            let blocked_c = blocked_srv.clone();
                            let case_c = case_name.clone();
                            tokio::spawn(async move {
                                let mut hdr = Vec::new();
                                let mut buf = [0u8; 1024];
                                while !hdr.windows(4).any(|w| w == b"\r\n\r\n") {
                                    let Ok(n) = sock.read(&mut buf).await else { return };
                                    if n == 0 { return; }
                                    hdr.extend_from_slice(&buf[..n]);
                                }
                                reqs_c.lock().await.push(hdr.clone());
                                let is_empty = hdr.windows(7).any(|w| w == b"/empty ");
                                let data: &[u8] = if is_empty { b"" } else { &body_c };
                                let head = format!(
                                    "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n",
                                    data.len()
                                );
                                let _ = sock.write_all(head.as_bytes()).await;
                                if case_c == "cancel" {
                                    let _ = sock.write_all(&data[..data.len().min(3)]).await;
                                    let _ = sock.flush().await;
                                    blocked_c.notify_one();
                                    let mut drain = [0u8; 64];
                                    let _ = sock.read(&mut drain).await;
                                } else if case_c == "short" && !data.is_empty() {
                                    let _ = sock.write_all(&data[..data.len() - 1]).await;
                                } else if case_c == "oversize" {
                                    let _ = sock.write_all(data).await;
                                    let _ = sock.write_all(b"!").await;
                                } else {
                                    let _ = sock.write_all(data).await;
                                }
                                let _ = sock.flush().await;
                                let _ = sock.shutdown().await;
                            });
                        }
                    }
                }
            });

            let stream = TcpStream::connect((HOST, port)).await.unwrap();
            let (rx_half, mut tx_half) = stream.into_split();
            let mut rx_lines = BufReader::new(rx_half);

            let mut priv_bytes = [0u8; 31];
            rand::thread_rng().fill_bytes(&mut priv_bytes);
            let private = BigUint::from_bytes_be(&priv_bytes) + 2u32;
            let pub_y = g.modpow(&private, &p);

            let send_pk = json!({
                "iq": {
                    "action": "send_pk",
                    "from": "测试手机",
                    "param": encode_param(&json!({"pk": encode_dh_spki(&p, &g, &pub_y)}))
                }
            });
            tx_half
                .write_all(format!("{send_pk}\n").as_bytes())
                .await
                .unwrap();

            let mut ack_line = String::new();
            rx_lines.read_line(&mut ack_line).await.unwrap();
            let ack: Value = serde_json::from_str(&ack_line).unwrap();
            assert_eq!(ack["iq"]["action"], "send_pk_ack");
            let ack_param_raw = percent_decode_str(ack["iq"]["param"].as_str().unwrap())
                .decode_utf8()
                .unwrap()
                .into_owned();
            let ack_param: Value = serde_json::from_str(&ack_param_raw).unwrap();
            let pk = base64::engine::general_purpose::STANDARD
                .decode(ack_param["pk"].as_str().unwrap())
                .unwrap();
            let start = 4 + pk[3] as usize;
            let peer_y = BigUint::from_bytes_be(&pk[start + 5..]);
            assert_eq!(
                encode_dh_spki(&p, &g, &peer_y),
                base64::engine::general_purpose::STANDARD.encode(&pk)
            );
            let mut shared = peer_y.modpow(&private, &p).to_bytes_be();
            while shared.len() < 32 {
                shared.insert(0, 0);
            }
            let mut key24 = [0u8; 24];
            key24[0..8].copy_from_slice(&shared[0..8]);
            key24[8..16].copy_from_slice(&shared[0..8]);
            key24[16..24].copy_from_slice(&shared[0..8]);

            tx_half
                .write_all(&encrypt_packet(&key24, &json!({"ping": {"id": 123}})))
                .await
                .unwrap();
            let mut pong_line = String::new();
            rx_lines.read_line(&mut pong_line).await.unwrap();
            let pong = decrypt_packet(&key24, &pong_line);
            assert_eq!(pong["pong"]["id"], 123);

            let md5_hex = if case == "bad-md5" {
                "0".repeat(32)
            } else {
                hex::encode(Md5::digest(&*body))
            };
            let files = json!([
                {"name": "测试.bin", "sze": body.len(), "uri": format!(":{hp}/file"), "md5": md5_hex},
                {"name": "empty", "sze": 0, "uri": format!("http://{HOST}:{hp}/empty")}
            ]);
            let offer = json!({
                "iq": {
                    "action": "send_files2",
                    "param": encode_param(&json!({"list": files}))
                }
            });
            tx_half.write_all(&encrypt_packet(&key24, &offer)).await.unwrap();

            let ask = next_event(&mut stdout, &["asked"]).await;
            assert!(requests.lock().await.is_empty(), "{case}: downloaded before consent");

            let ans = json!({"do": "answer", "id": ask["id"], "accept": case != "decline"});
            stdin
                .write_all(format!("{ans}\n").as_bytes())
                .await
                .unwrap();
            stdin.flush().await.unwrap();

            if case == "cancel" {
                blocked.notified().await;
                let cancel = json!({"do": "cancel", "id": ask["id"]});
                stdin
                    .write_all(format!("{cancel}\n").as_bytes())
                    .await
                    .unwrap();
                stdin.flush().await.unwrap();
            }

            let result = next_event(&mut stdout, &["stored", "lost"]).await;
            assert_eq!(result["id"], ask["id"]);
            if case == "accept" {
                assert_eq!(result["event"], "stored");
                assert_eq!(fs::read(root.join("测试.bin")).unwrap(), *body);
                assert_eq!(fs::read(root.join("empty")).unwrap(), b"");
                fs::remove_file(root.join("测试.bin")).unwrap();
                fs::remove_file(root.join("empty")).unwrap();
            } else {
                assert_eq!(result["event"], "lost", "{case}: {result}");
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                let mut left: Vec<String> = Vec::new();
                while std::time::Instant::now() < deadline {
                    left = fs::read_dir(&root)
                        .unwrap()
                        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                        .collect();
                    if left.is_empty() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert!(left.is_empty(), "{case}: leftover files in root: {left:?}");
                if case == "decline" {
                    assert!(requests.lock().await.is_empty());
                }
            }

            drop(tx_half);
            drop(rx_lines);
            stop_http.notify_one();
            let _ = http_task.await;
        }
    })
    .await;

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(4), proc.wait()).await;
    let _ = proc.kill().await;
    res.expect("xiaomi ShareMe interop test timed out");
}
