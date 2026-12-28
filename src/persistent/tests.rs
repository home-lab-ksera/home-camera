use super::*;
use axum::{
    Json,
    body::Bytes,
    extract::Query,
    response::{IntoResponse, Response},
    routing::post,
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn closed_list_waits_for_newline_and_rejects_reused_names() {
    let root = tempfile::tempdir().unwrap();
    let csv = root.path().join("segments.csv");
    fs::write(
        &csv,
        "segment-100-000000000.part,0.000000,10.000000\nsegment-100-000000001.part,10.000000,20",
    )
    .unwrap();
    assert_eq!(closed_segments(root.path()).unwrap().len(), 1);
    fs::write(
        &csv,
        "segment-100-000000000.part,0.000000,5909.261979\nsegment-100-000000000.part,5909.262370,7201.281315\n",
    )
    .unwrap();
    assert!(closed_segments(root.path()).is_err());
    fs::write(&csv, "../segment-100-000000000.part,0,1\n").unwrap();
    assert!(closed_segments(root.path()).is_err());
}

#[test]
fn numbered_segments_keep_timeline() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("segments.csv"), "segment-100-000000000.part,0.000000,10.250000\nsegment-100-000000001.part,10.250000,20.500000\n").unwrap();
    for (name, expected) in [
        ("segment-100-000000000.part", 100000),
        ("segment-100-000000001.mp4", 110250),
        ("segment-100-000000002.part", 120500),
    ] {
        let (start, _) = segment_start(&root.path().join(name)).unwrap();
        assert_eq!(start.as_millisecond(), expected);
    }
    assert!(segment_start(&root.path().join("segment-100.part")).is_err());
    assert!(segment_start(&root.path().join("segment-100-000000003.part")).is_err());
}

#[test]
fn ffmpeg_diagnostics_hide_rtsp_credentials() {
    let url = "rtsp://camera:secret-pass@192.0.2.1/stream";
    let output = redact_ffmpeg(&format!("Could not open {url}; password secret-pass"), url);
    assert!(!output.contains("secret-pass"));
    assert!(!output.contains(url));
    assert!(output.contains("Could not open"));
}

#[tokio::test]
async fn reviewed_quarantine_is_preserved_outside_the_active_queue() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join(".quarantine");
    fs::create_dir(&archive).unwrap();
    let file = archive.join("segment-100.corrupt");
    fs::write(&file, b"preserved evidence").unwrap();
    fs::write(archive.join("incident.json"), b"{\"reviewed\":true}").unwrap();
    assert!(manifests(root.path()).unwrap().is_empty());
    assert_eq!(recover(root.path(), "camera").await.unwrap(), 0);
    assert_eq!(stats(root.path()).unwrap().2, 0);
    assert_eq!(fs::read(file).unwrap(), b"preserved evidence");
}

#[tokio::test]
#[ignore = "requires FFMPEG_BIN and FFPROBE_BIN"]
async fn buffered_segments_have_unique_files_and_recover_after_stop() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join("burst");
    fs::create_dir(&session).unwrap();
    let input = root.path().join("input.mp4");
    fs::write(&input, include_bytes!("../../tests/fixtures/blue.mp4")).unwrap();
    let mut command = Command::new(env::var("FFMPEG_BIN").expect("FFMPEG_BIN required"));
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-stream_loop",
            "20",
            "-i",
        ])
        .arg(input)
        .args(["-map", "0:v:0", "-c", "copy", "-t", "12"]);
    segment_output(&mut command, &session, 1793560479, 1);
    let output = command.kill_on_drop(true).output().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = closed_segments(&session).unwrap();
    assert!(rows.len() >= 6);
    for row in &rows {
        assert!(session.join(&row.name).exists());
    }
    assert_eq!(
        recover(root.path(), "camera").await.unwrap() as usize,
        rows.len()
    );
    let files = manifests(root.path()).unwrap();
    assert_eq!(files.len(), rows.len());
    let mut keys = HashSet::new();
    for file in files {
        let segment = read_segment(&file).unwrap();
        assert!(keys.insert(segment.object_key));
        assert_eq!(
            checksum(&file.with_extension("mp4")).unwrap(),
            segment.checksum
        );
    }
    assert_eq!(stats(root.path()).unwrap().2, 0);
    assert_eq!(recover(root.path(), "camera").await.unwrap(), 0);
}

#[test]
fn recording_deadline_survives_reconnects_until_a_segment_completes() {
    let start = Instant::now();
    let deadline = Duration::from_secs(80);
    let mut progress = RecordingProgress::default();
    // 10秒おきの再接続でも録画成功の時計は進み続ける。
    for seconds in (0..=100).step_by(10) {
        let now = start + Duration::from_secs(seconds);
        progress.observe(true, false, now);
        assert_eq!(progress.stalled(now, deadline), seconds > 80);
    }
    let completed = start + Duration::from_secs(101);
    progress.completed(completed);
    assert!(!progress.stalled(completed, deadline));
    assert!(!progress.stalled(completed + deadline, deadline));
    assert!(progress.stalled(completed + deadline + Duration::from_secs(1), deadline));
}

#[test]
fn recording_window_and_capacity_stop_give_a_new_startup_grace() {
    let start = Instant::now();
    let deadline = Duration::from_secs(80);
    for (active_time, blocked) in [(false, false), (true, true)] {
        let mut progress = RecordingProgress::default();
        progress.observe(true, false, start);
        assert!(progress.stalled(start + Duration::from_secs(100), deadline));
        progress.observe(active_time, blocked, start + Duration::from_secs(101));
        assert!(!progress.stalled(start + Duration::from_secs(1000), deadline));
        // 停止時の回収segmentで、時間帯外の監視を再開しない。
        progress.completed(start + Duration::from_secs(1000));
        assert!(progress.since.is_none());
        let resumed = start + Duration::from_secs(2000);
        progress.observe(true, false, resumed);
        assert!(!progress.stalled(resumed + deadline, deadline));
        assert!(progress.stalled(resumed + deadline + Duration::from_secs(1), deadline));
    }
}

#[test]
fn recording_window_crosses_midnight_in_jst() {
    for (utc, expected) in [
        ("2026-10-24T09:59:00Z", false),
        ("2026-10-24T10:00:00Z", true),
        ("2026-10-24T23:59:00Z", true),
        ("2026-10-25T00:00:00Z", false),
    ] {
        assert_eq!(allowed(utc.parse().unwrap()), expected);
    }
}
#[test]
fn spool_has_one_writer() {
    let root = tempfile::tempdir().unwrap();
    let first = lock(root.path(), "recorder.lock").unwrap();
    assert!(lock(root.path(), "recorder.lock").is_err());
    drop(first);
    assert!(lock(root.path(), "recorder.lock").is_ok());
}

/// uploader が消したファイルは集計で無視し、それ以外の I/O 障害は隠さない。
#[test]
fn spool_statistics_tolerate_uploader_cleanup() {
    let root = tempfile::tempdir().unwrap();
    // 消失以外のI/O障害は隠さず、recorderの集計失敗メトリクスへ伝える。
    assert!(present::<File>(Err(std::io::ErrorKind::PermissionDenied.into())).is_err());
    assert!(
        present(File::open(root.path().join("removed.json")))
            .unwrap()
            .is_none()
    );
    assert!(
        present(fs::read_dir(root.path().join("removed-session")))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
#[ignore = "requires FFMPEG_BIN and FFPROBE_BIN"]
async fn segment_boundaries_keep_recording_with_pending_uploads() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join("continuous");
    fs::create_dir(&session).unwrap();
    let input = root.path().join("input.mp4");
    fs::write(&input, include_bytes!("../../tests/fixtures/blue.mp4")).unwrap();
    let mut command = Command::new(env::var("FFMPEG_BIN").expect("FFMPEG_BIN required"));
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-re",
            "-stream_loop",
            "-1",
            "-i",
        ])
        .arg(input)
        .args(["-map", "0:v:0", "-c", "copy"]);
    segment_output(&mut command, &session, Timestamp::now().as_second(), 1);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while manifests(root.path()).unwrap().len() < 2 && Instant::now() < deadline {
        assert!(child.try_wait().unwrap().is_none());
        if let Ok(csv) = fs::read_to_string(session.join("segments.csv")) {
            for line in csv.lines() {
                let path = session.join(line.split(',').next().unwrap().trim_matches('"'));
                if path.exists() {
                    finish(&path, "camera").await.unwrap();
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(manifests(root.path()).unwrap().len() >= 2);
    // 先のsegmentが未送信のままでも、同じffmpegが次のsegmentを記録している。
    assert!(child.try_wait().unwrap().is_none());
    stop(&mut child).await;
    recover(root.path(), "camera").await.unwrap();
    assert!(stats(root.path()).unwrap().0 > 0);
}

#[derive(Clone, Default)]
struct Mock {
    objects: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    uploads: Arc<AtomicUsize>,
    unavailable: Arc<std::sync::atomic::AtomicBool>,
    reject_motion: Arc<std::sync::atomic::AtomicBool>,
}
async fn head(State(mock): State<Mock>, Json(value): Json<Value>) -> Response {
    if mock.unavailable.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    match mock
        .objects
        .lock()
        .unwrap()
        .get(value["key"].as_str().unwrap())
    {
        Some(bytes) => Json(json!({"content_length":bytes.len(),"e_tag":"mock"})).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
async fn put(
    State(mock): State<Mock>,
    Query(query): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Response {
    if query["key"].ends_with(".motion.json") && mock.reject_motion.load(Ordering::SeqCst) {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    mock.objects
        .lock()
        .unwrap()
        .insert(query["key"].clone(), bytes.to_vec());
    mock.uploads.fetch_add(1, Ordering::SeqCst);
    Json(json!({"e_tag":"mock"})).into_response()
}

async fn mock_api_hub(mock: &Mock) -> (AppConfig, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/s3/head_object", post(head))
        .route("/s3/put_object_stream", post(put))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let vars = HashMap::from([
        ("RTSP_URL".into(), "rtsp://unused".into()),
        (
            "API_HUB_URL".into(),
            format!("http://{}", listener.local_addr().unwrap()),
        ),
    ]);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (AppConfig::from_map(&vars).unwrap(), server)
}

fn retry_now(manifest: &Path) -> Segment {
    let mut segment = read_segment(manifest).unwrap();
    segment.next_attempt_at = 0;
    atomic_json(manifest, &segment).unwrap();
    segment
}

#[tokio::test]
async fn motion_report_is_uploaded_and_never_blocks_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join("session");
    fs::create_dir(&session).unwrap();
    let mock = Mock::default();
    let (config, server) = mock_api_hub(&mock).await;
    let http = reqwest::Client::new();
    let params = crate::motion::Params::default();

    // 動画として読めないファイルでも、解析の失敗を結果として送り、spool を空ける。
    let broken = fixture(&session, 200);
    upload_one(root.path(), &config, &http, Some(&params))
        .await
        .unwrap();
    assert!(!broken.exists() && !broken.with_extension("mp4").exists());
    let report: Value =
        serde_json::from_slice(&mock.objects.lock().unwrap()["fixed/200.motion.json"]).unwrap();
    assert_eq!(report["version"], 1);
    assert!(report["error"].as_str().is_some_and(|e| !e.is_empty()));
    assert_eq!(mock.uploads.load(Ordering::SeqCst), 2);

    // 結果の送信が失敗したら録画を残して再試行する。録画自体は送り直さず、
    // 保存しておいた結果を使う。
    mock.reject_motion.store(true, Ordering::SeqCst);
    let pending = fixture(&session, 201);
    upload_one(root.path(), &config, &http, Some(&params))
        .await
        .unwrap();
    assert!(pending.exists() && pending.with_extension("motion").exists());
    assert_eq!(retry_now(&pending).motion_attempts, 1);
    mock.reject_motion.store(false, Ordering::SeqCst);
    upload_one(root.path(), &config, &http, Some(&params))
        .await
        .unwrap();
    assert!(!pending.exists() && !pending.with_extension("motion").exists());
    assert!(
        mock.objects
            .lock()
            .unwrap()
            .contains_key("fixed/201.motion.json")
    );
    assert_eq!(mock.uploads.load(Ordering::SeqCst), 4);

    // 送信が失敗し続けたら、決めた回数で諦めて spool を空ける。
    mock.reject_motion.store(true, Ordering::SeqCst);
    let dropped = fixture(&session, 202);
    for attempt in 1..MOTION_PUT_ATTEMPTS {
        upload_one(root.path(), &config, &http, Some(&params))
            .await
            .unwrap();
        assert_eq!(retry_now(&dropped).motion_attempts, attempt);
    }
    upload_one(root.path(), &config, &http, Some(&params))
        .await
        .unwrap();
    assert!(!dropped.exists() && !dropped.with_extension("motion").exists());
    assert!(
        !mock
            .objects
            .lock()
            .unwrap()
            .contains_key("fixed/202.motion.json")
    );
    assert_eq!(fs::read_dir(&session).unwrap().count(), 0);
    server.abort();
}

#[tokio::test]
#[ignore = "requires FFPROBE_BIN"]
async fn spool_survives_s3_outages() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join("fixture-session");
    fs::create_dir(&session).unwrap();
    let path = session.join(format!(
        "segment-{}-000000000.part",
        Timestamp::now().as_second()
    ));
    fs::write(&path, include_bytes!("../../tests/fixtures/blue.mp4")).unwrap();
    // 録画確定にDBは不要。再起動後も同じmanifestを使う。
    finish(&path, "camera").await.unwrap();
    recover(root.path(), "camera").await.unwrap();
    let manifest = path.with_extension("json");
    let segment: Segment = serde_json::from_reader(File::open(&manifest).unwrap()).unwrap();
    assert!(segment.size > 0);
    assert_eq!(segment.checksum.len(), 64);
    assert!(path.with_extension("mp4").exists());
    let vars = HashMap::from([
        ("RTSP_URL".into(), "rtsp://unused".into()),
        ("API_HUB_URL".into(), "http://127.0.0.1:1".into()),
    ]);
    let mut config = AppConfig::from_map(&vars).unwrap();
    let mock = Mock::default();
    mock.unavailable.store(true, Ordering::SeqCst);
    let app = Router::new()
        .route("/s3/head_object", post(head))
        .route("/s3/put_object_stream", post(put))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    config.api_hub_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let http = reqwest::Client::new();
    assert!(upload_one(root.path(), &config, &http, None).await.unwrap());
    assert!(manifest.exists());
    assert_eq!(mock.uploads.load(Ordering::SeqCst), 0);
    mock.unavailable.store(false, Ordering::SeqCst);
    let mut retry = read_segment(&manifest).unwrap();
    assert!(retry.next_attempt_at > 0);
    retry.next_attempt_at = 0;
    atomic_json(&manifest, &retry).unwrap();
    assert!(upload_one(root.path(), &config, &http, None).await.unwrap());
    assert_eq!(mock.uploads.load(Ordering::SeqCst), 1);
    assert!(!manifest.exists());
    assert!(!path.with_extension("mp4").exists());
    fs::write(session.join("segment-1-000000000.part"), b"interrupted").unwrap();
    recover(root.path(), "camera").await.unwrap();
    assert!(session.join("segment-1-000000000.corrupt").exists());
    assert_eq!(stats(root.path()).unwrap().2, 1);
    server.abort();
}
fn fixture(session: &Path, epoch: i64) -> PathBuf {
    let file = session.join(format!("segment-{epoch}-000000000.mp4"));
    fs::write(&file, b"video fixture").unwrap();
    let path = file.with_extension("json");
    let start = Timestamp::from_second(epoch).unwrap();
    atomic_json(
        &path,
        &Segment {
            id: format!("fixture-{epoch}"),
            camera_id: "camera".into(),
            actual_start_at: start.to_string(),
            actual_end_at: (start + SignedDuration::from_secs(1)).to_string(),
            file_name: file.file_name().unwrap().to_str().unwrap().into(),
            object_key: format!("fixed/{epoch}.mp4"),
            size: file.metadata().unwrap().len(),
            checksum: checksum(&file).unwrap(),
            attempts: 0,
            next_attempt_at: 0,
            motion_attempts: 0,
        },
    )
    .unwrap();
    path
}

#[tokio::test]
async fn invalid_manifests_do_not_block_upload_or_disappear_on_recovery() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join("session");
    fs::create_dir(&session).unwrap();
    let malformed = fixture(&session, 100);
    fs::write(&malformed, b"{broken").unwrap();
    let missing_field = fixture(&session, 101);
    fs::write(&missing_field, b"{}").unwrap();
    let invalid_time = fixture(&session, 102);
    let mut value: Value = serde_json::from_reader(File::open(&invalid_time).unwrap()).unwrap();
    value["actual_start_at"] = json!("not-a-date");
    atomic_json(&invalid_time, &value).unwrap();
    let normal = fixture(&session, 103);
    let before = stats(root.path()).unwrap();
    assert_eq!(before.3, 3);
    assert!(before.0 > 0 && before.1 > 0.0);
    let mock = Mock::default();
    let app = Router::new()
        .route("/s3/head_object", post(head))
        .route("/s3/put_object_stream", post(put))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let vars = HashMap::from([
        ("RTSP_URL".into(), "rtsp://unused".into()),
        (
            "API_HUB_URL".into(),
            format!("http://{}", listener.local_addr().unwrap()),
        ),
    ]);
    let config = AppConfig::from_map(&vars).unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let http = reqwest::Client::new();
    for _ in 0..2 {
        recover(root.path(), "camera").await.unwrap();
        upload_one(root.path(), &config, &http, None).await.unwrap();
        for path in [&malformed, &missing_field, &invalid_time] {
            assert!(path.exists() && path.with_extension("mp4").exists());
        }
        assert!(!normal.exists() && !normal.with_extension("mp4").exists());
        assert_eq!(stats(root.path()).unwrap().3, 3);
    }
    assert_eq!(mock.uploads.load(Ordering::SeqCst), 1);
    // manifestだけが残った削除途中はS3を照合し、再PUTせず解放。
    let half_deleted = fixture(&session, 104);
    let segment = read_segment(&half_deleted).unwrap();
    mock.objects
        .lock()
        .unwrap()
        .insert(segment.object_key, b"video fixture".to_vec());
    fs::remove_file(half_deleted.with_extension("mp4")).unwrap();
    upload_one(root.path(), &config, &http, None).await.unwrap();
    assert!(!half_deleted.exists());
    assert_eq!(mock.uploads.load(Ordering::SeqCst), 1);
    // 両方欠損、remoteサイズ不一致、checksum不一致は保持。他の転送は進める。
    let lost = fixture(&session, 105);
    fs::remove_file(lost.with_extension("mp4")).unwrap();
    let mismatch = fixture(&session, 106);
    mock.objects
        .lock()
        .unwrap()
        .insert("fixed/106.mp4".into(), vec![0]);
    let changed = fixture(&session, 107);
    fs::write(changed.with_extension("mp4"), b"changed").unwrap();
    let good = fixture(&session, 108);
    upload_one(root.path(), &config, &http, None).await.unwrap();
    assert!(lost.exists() && mismatch.exists() && changed.exists());
    assert!(!good.exists());
    assert_eq!(mock.uploads.load(Ordering::SeqCst), 2);
    for path in [&malformed, &missing_field, &invalid_time] {
        fs::remove_file(path).unwrap();
    }
    assert_eq!(stats(root.path()).unwrap().3, 0);
    server.abort();
}

#[tokio::test]
#[ignore = "requires FFMPEG_BIN"]
async fn stalled_rtsp_connection_times_out_on_each_reconnect() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("rtsp://{}/fixture", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut connections = Vec::new();
        loop {
            connections.push(listener.accept().await.unwrap());
        }
    });
    for _ in 0..2 {
        let mut command = rtsp_command(&url, 500_000);
        command
            .args(["-f", "null", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let status = tokio::time::timeout(Duration::from_secs(8), command.status())
            .await
            .unwrap()
            .unwrap();
        assert!(!status.success());
    }
    server.abort();
}

#[test]
fn motion_analysis_can_be_disabled_or_rejected_by_config() {
    let names = ["MOTION_ANALYSIS", "MOTION_THRESHOLD"];
    let saved: Vec<_> = names.iter().map(|n| (*n, env::var(n).ok())).collect();
    for n in names {
        // SAFETY: このテストだけが MOTION_* を読み書きする。
        unsafe {
            env::remove_var(n);
        }
    }
    let params = motion_params().unwrap();
    assert_eq!(params.fps, 2);
    assert_eq!(params.threshold, 0.03);
    assert_eq!(params.min_seconds, 3.0);
    assert!(params.masks.is_empty());

    unsafe {
        env::set_var("MOTION_ANALYSIS", "off");
    }
    assert!(motion_params().is_none());
    unsafe {
        env::remove_var("MOTION_ANALYSIS");
    }

    unsafe {
        env::set_var("MOTION_THRESHOLD", "0");
    }
    assert!(motion_params().is_none());
    for (name, value) in saved {
        match value {
            Some(value) => unsafe {
                env::set_var(name, value);
            },
            None => unsafe {
                env::remove_var(name);
            },
        }
    }
}

#[test]
fn segment_manifests_reject_each_invalid_field() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("segment-100-000000000.mp4");
    fs::write(&file, b"video").unwrap();
    let valid = Segment {
        id: "session-segment-100-000000000".into(),
        camera_id: "camera".into(),
        actual_start_at: "2026-01-01T00:00:00Z".into(),
        actual_end_at: "2026-01-01T00:00:01Z".into(),
        file_name: "segment-100-000000000.mp4".into(),
        object_key: "camera/2026/01/01/100-session-000000000.mp4".into(),
        size: 5,
        checksum: "a".repeat(64),
        attempts: 0,
        next_attempt_at: 0,
        motion_attempts: 0,
    };
    let path = file.with_extension("json");
    let write = |segment: &Segment| atomic_json(&path, segment).unwrap();
    write(&valid);
    assert!(read_segment(&path).is_ok());

    let cases: [fn(&mut Segment); 11] = [
        |s| s.id.clear(),
        |s| s.camera_id.clear(),
        |s| s.object_key.clear(),
        |s| s.size = 0,
        |s| s.actual_end_at = s.actual_start_at.clone(),
        |s| s.actual_end_at = "2025-12-31T23:59:59Z".into(),
        |s| s.checksum = "a".repeat(63),
        |s| s.checksum = format!("{}z", "a".repeat(63)),
        |s| s.file_name = "../segment-100-000000000.mp4".into(),
        |s| s.file_name = "other.mp4".into(),
        |s| s.next_attempt_at = -1,
    ];
    for mutate in cases {
        let mut segment = Segment {
            id: valid.id.clone(),
            camera_id: valid.camera_id.clone(),
            actual_start_at: valid.actual_start_at.clone(),
            actual_end_at: valid.actual_end_at.clone(),
            file_name: valid.file_name.clone(),
            object_key: valid.object_key.clone(),
            size: valid.size,
            checksum: valid.checksum.clone(),
            attempts: valid.attempts,
            next_attempt_at: valid.next_attempt_at,
            motion_attempts: valid.motion_attempts,
        };
        mutate(&mut segment);
        write(&segment);
        assert!(read_segment(&path).is_err(), "{segment:?}");
    }
    // 時刻が読めない manifest も拒否する。
    write(&valid);
    let mut value: Value = serde_json::from_reader(File::open(&path).unwrap()).unwrap();
    value["actual_start_at"] = json!("not-a-date");
    atomic_json(&path, &value).unwrap();
    assert!(read_segment(&path).is_err());
}

#[test]
fn closed_segments_validate_each_row() {
    let root = tempfile::tempdir().unwrap();
    let csv = root.path().join("segments.csv");
    for row in [
        "segment-100-000000000.part,0,1,extra\n",
        "segment-100-000000000.part,0\n",
        "other-100-000000000.part,0,1\n",
        "segment-100-000000000.mp4,0,1\n",
        "segment-100-000000000.part,-1,1\n",
        "segment-100-000000000.part,2,1\n",
        "segment-100-000000000.part,0,86401\n",
        "segment-100-000000000.part,NaN,1\n",
        "segment-100-000000000.part,0,inf\n",
        "segment-100-000000000.part,abc,1\n",
    ] {
        fs::write(&csv, row).unwrap();
        assert!(closed_segments(root.path()).is_err(), "{row}");
    }
    fs::write(&csv, "segment-100-000000000.part,0,86400\n").unwrap();
    assert_eq!(closed_segments(root.path()).unwrap().len(), 1);
}

#[test]
fn spool_root_and_stats_summarize_files() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("session");
    fs::create_dir(&session).unwrap();
    let old = Timestamp::now().as_second() - 100;
    let start = Timestamp::from_second(old).unwrap();
    let video = session.join("segment-100-000000000.mp4");
    fs::write(&video, b"1234567890").unwrap();
    atomic_json(
        &video.with_extension("json"),
        &Segment {
            id: "session-segment-100-000000000".into(),
            camera_id: "camera".into(),
            actual_start_at: start.to_string(),
            actual_end_at: (start + SignedDuration::from_secs(1)).to_string(),
            file_name: "segment-100-000000000.mp4".into(),
            object_key: "k".into(),
            size: 10,
            checksum: checksum(&video).unwrap(),
            attempts: 0,
            next_attempt_at: 0,
            motion_attempts: 0,
        },
    )
    .unwrap();
    fs::write(session.join("segment-100-000000001.corrupt"), b"corrupt").unwrap();
    fs::write(session.join("bad.json"), b"{}").unwrap();
    let (bytes, age, partial, invalid) = stats(dir.path()).unwrap();
    assert_eq!(bytes, 10 + 7);
    assert!((100.0..=110.0).contains(&age), "{age}");
    assert_eq!(partial, 1);
    assert_eq!(invalid, 1);

    let previous = env::var_os("SPOOL_DIR");
    // SAFETY: このテストだけが SPOOL_DIR を読み書きする。
    unsafe {
        env::remove_var("SPOOL_DIR");
    }
    assert_eq!(root(), PathBuf::from("/spool"));
    unsafe {
        env::set_var("SPOOL_DIR", dir.path());
    }
    assert_eq!(root(), dir.path());
    match previous {
        Some(value) => unsafe {
            env::set_var("SPOOL_DIR", value);
        },
        None => unsafe {
            env::remove_var("SPOOL_DIR");
        },
    }
}
