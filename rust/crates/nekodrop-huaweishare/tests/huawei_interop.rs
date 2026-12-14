// SPDX-License-Identifier: GPL-3.0-only
//! Loopback interop integration tests for `nekodrop-huaweishare`
//! (replaces `scripts/test-huawei-interop.py`).

use nekodrop_huaweishare::{files, identity::Identity, receive, send};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::future::pending;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use tokio::net::TcpListener;

fn sha256_file(path: &Path) -> String {
    hex::encode(Sha256::digest(fs::read(path).unwrap()))
}

async fn run_case(base: &Path, label: &str, accept: bool, src_files: &[PathBuf]) {
    let dst = base.join(label);
    fs::create_dir_all(&dst).unwrap();

    let rx_key = Identity::load(&base.join("rx.pem")).unwrap();
    let tx_key = Identity::load(&base.join("tx.pem")).unwrap();

    let rx_ip = Ipv4Addr::new(127, 0, 0, 2);
    let tx_ip = Ipv4Addr::LOCALHOST;

    let listener = TcpListener::bind((rx_ip, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let dst_rx = dst.clone();
    let label_rx = label.to_string();
    let rx_task = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        assert_eq!(addr.ip(), tx_ip);
        let job = receive::Job {
            me: &rx_key,
            name: "Rust Receiver",
            local: rx_ip,
            phone: tx_ip,
            folder: &dst_rx,
        };
        let mut asked = false;
        let got = receive::receive(
            &job,
            stream,
            pending(),
            |_count, _size| {
                asked = true;
                async move { accept }
            },
            |_, _| {},
        )
        .await
        .unwrap();
        assert!(asked, "{label_rx}: receiver did not prompt");
        assert_eq!(got.is_some(), accept, "{label_rx}: unexpected receive outcome");
    });

    let items = files::outgoing(src_files).unwrap();
    let tx_job = send::Job {
        me: &tx_key,
        name: "Rust Sender",
        local: tx_ip,
        to: SocketAddrV4::new(rx_ip, port),
        files: &items,
    };
    let sent = send::send(&tx_job, pending(), |_| {}).await.unwrap();
    assert_eq!(
        sent,
        if accept {
            send::Sent::Delivered
        } else {
            send::Sent::Declined
        },
        "{label}: unexpected send status"
    );

    rx_task.await.unwrap();

    let expected: BTreeMap<String, String> = if accept {
        src_files
            .iter()
            .map(|f| {
                (
                    f.file_name().unwrap().to_string_lossy().into_owned(),
                    sha256_file(f),
                )
            })
            .collect()
    } else {
        BTreeMap::new()
    };

    let got: BTreeMap<String, String> = fs::read_dir(&dst)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                sha256_file(&entry.path()),
            )
        })
        .collect();

    assert_eq!(got, expected, "{label}: destination mismatch");
}

#[tokio::test]
async fn huawei_loopback_accept_batch_decline_and_large() {
    let tmp = tempfile::Builder::new()
        .prefix("nekodrop-hw-interop-")
        .tempdir()
        .unwrap();
    let base = tmp.path();

    let single = base.join("test.bin");
    let unicode = base.join("照片 你好.jpg");
    let empty = base.join("empty.txt");
    let large = base.join("large.bin");

    let pattern: Vec<u8> = (0u8..=255).collect();
    fs::write(&single, pattern.repeat(5000)).unwrap();
    fs::write(&unicode, b"hello".repeat(25)).unwrap();
    fs::write(&empty, b"").unwrap();
    fs::write(&large, pattern.repeat(16384)).unwrap();

    run_case(base, "single-accept", true, &[single.clone()]).await;
    run_case(
        base,
        "batch-accept",
        true,
        &[single.clone(), unicode.clone(), empty.clone()],
    )
    .await;
    run_case(base, "single-decline", false, &[single.clone()]).await;
    run_case(base, "large-accept", true, &[large]).await;
}
