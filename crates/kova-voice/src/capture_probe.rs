use crate::capture::PipeWireCapture;
use std::{path::Path, time::Duration};

#[tokio::test]
#[ignore = "requires the private graph in scripts/test-playback-linux.sh"]
async fn isolated_microphone_recovery() {
    assert_eq!(std::env::var("KOVA_PRIVATE_AUDIO").as_deref(), Ok("1"));
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let stream = PipeWireCapture::spawn(Some("virtual-mic".into()), tx).unwrap();
    assert!(rx.try_recv().is_err(), "captured a different source");
    std::fs::write("/tmp/add-mic", b"").unwrap();
    let timeout = Duration::from_secs(10);
    let first = tokio::time::timeout(timeout, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!first.is_empty());
    std::fs::write("/tmp/restart-graph", b"").unwrap();
    tokio::time::timeout(timeout, async {
        while !Path::new("/tmp/graph-down").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    while rx.try_recv().is_ok() {}
    std::fs::write("/tmp/replace-graph", b"").unwrap();
    let resumed = tokio::time::timeout(timeout, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!resumed.is_empty());
    drop(stream);
    tokio::time::timeout(timeout, async { while rx.recv().await.is_some() {} })
        .await
        .unwrap();

    let mut aec = crate::capture::PipeWireAec::spawn(
        Path::new("/tmp/probe-aec.conf"),
        Some("virtual-mic"),
        Some("virtual-out"),
    )
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let stream = PipeWireCapture::spawn_with_aec(Some("virtual-mic".into()), &aec, tx).unwrap();
    assert!(
        tokio::time::timeout(timeout, rx.recv())
            .await
            .unwrap()
            .is_some()
    );
    let links = std::process::Command::new("pw-link")
        .arg("-l")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&links.stdout).contains("kova-aec-source:"));
    aec.shutdown();
    tokio::time::sleep(Duration::from_millis(500)).await;
    while rx.try_recv().is_ok() {}
    assert!(
        tokio::time::timeout(timeout, rx.recv())
            .await
            .unwrap()
            .is_some()
    );
    drop(stream);
}
