use super::*;
use serde_json::json;

#[tokio::test]
async fn the_cleanup_never_removes_a_kept_recording() {
    let dir = std::env::temp_dir().join(format!("bd-keep-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = RecorderConfig {
        enabled: true,
        recordings_dir: dir.clone(),
        max_storage_bytes: 0,
        max_age_secs: 60,
        max_count: 1000,
        audio: false,
        ffmpeg: None,
    };
    // Two old recordings, one of them kept; both are over the age and storage limits.
    let mut ids = Vec::new();
    for _ in 0..2 {
        let id = Uuid::new_v4();
        let rec = dir.join(id.to_string());
        std::fs::create_dir_all(&rec).unwrap();
        std::fs::write(rec.join("frames.jsonl"), b"x".repeat(100)).unwrap();
        let meta = serde_json::json!({
            "id": id, "session_id": Uuid::new_v4(), "profile": null, "node": "n",
            "started_at_secs": 1000, "ended_at_secs": 1010, "duration_seconds": 10,
            "frame_count": 1, "size_bytes": 100, "initial_url": null, "final_url": null,
            "title": null, "status": "completed"
        });
        std::fs::write(rec.join("meta.json"), meta.to_string()).unwrap();
        ids.push(id);
    }
    assert!(
        !list_recordings(&config).await.iter().any(|m| m.keep),
        "nothing is kept by default"
    );
    assert!(set_keep(&config, ids[0], true).await);
    assert!(!set_keep(&config, Uuid::new_v4(), true).await);
    assert_eq!(
        list_recordings(&config)
            .await
            .iter()
            .filter(|m| m.keep)
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec![ids[0]]
    );
    let plan = vacuum_recordings_with(&config, true).await;
    assert_eq!(plan.ids, vec![ids[1]], "a dry run names what would go");
    assert!(dir.join(ids[1].to_string()).exists(), "and removes nothing");
    let stats = vacuum_recordings(&config).await;
    assert_eq!(stats.vacuumed_count, 1);
    assert_eq!(stats.ids, vec![ids[1]]);
    assert!(dir.join(ids[0].to_string()).exists(), "the kept one stays");
    assert!(!dir.join(ids[1].to_string()).exists(), "the other one goes");
    // Not kept any more: the next cleanup takes it.
    assert!(set_keep(&config, ids[0], false).await);
    vacuum_recordings(&config).await;
    assert!(!dir.join(ids[0].to_string()).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_count_limit_keeps_the_newest_and_the_kept_ones() {
    let dir = std::env::temp_dir().join(format!("bd-count-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let config = RecorderConfig {
        enabled: true,
        recordings_dir: dir.clone(),
        max_storage_bytes: u64::MAX,
        max_age_secs: 86400 * 365,
        max_count: 3,
        audio: false,
        ffmpeg: None,
    };
    let mut ids = Vec::new();
    for i in 0..6u64 {
        let id = Uuid::new_v4();
        let rec = dir.join(id.to_string());
        std::fs::create_dir_all(&rec).unwrap();
        std::fs::write(rec.join("frames.jsonl"), b"x").unwrap();
        let meta = serde_json::json!({
            "id": id, "session_id": Uuid::new_v4(), "profile": null, "node": "n",
            "started_at_secs": now - 1000 + i, "ended_at_secs": now - 900 + i, "duration_seconds": 10,
            "frame_count": 1, "size_bytes": 1, "initial_url": null, "final_url": null,
            "title": null, "status": "completed"
        });
        std::fs::write(rec.join("meta.json"), meta.to_string()).unwrap();
        ids.push(id);
    }
    assert!(set_keep(&config, ids[0], true).await);
    vacuum_recordings(&config).await;
    let left: Vec<bool> = ids
        .iter()
        .map(|i| dir.join(i.to_string()).exists())
        .collect();
    // Limit 3: the kept one does not count, so the oldest two of the other five go.
    assert_eq!(left, [true, false, false, true, true, true]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn real_pages_come_first_and_extension_pages_are_not_recorded_first() {
    let pages = page_candidates(vec![
        json!({"type": "page", "url": "about:blank", "webSocketDebuggerUrl": "ws://x/1"}),
        json!({"type": "service_worker", "url": "https://a.test/sw.js", "webSocketDebuggerUrl": "ws://x/2"}),
        json!({"type": "page", "url": "https://a.test/", "webSocketDebuggerUrl": "ws://x/3"}),
    ]);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0]["url"], "https://a.test/");
}

#[test]
fn data_urls_become_icon_bytes() {
    let (mime, bytes) = parse_data_url("data:image/png;base64,AAEC").unwrap();
    assert_eq!((mime.as_str(), bytes), ("image/png", vec![0, 1, 2]));
    assert_eq!(
        parse_data_url("data:;base64,AAEC").unwrap().0,
        "image/x-icon"
    );
    assert!(parse_data_url("data:image/png;base64,").is_none());
    assert!(parse_data_url("https://a.test/i.png").is_none());
}

#[test]
fn only_plain_icons_are_stored() {
    assert_eq!(
        real_favicon(&json!({"faviconUrl": "https://a.test/i.png"})).as_deref(),
        Some("https://a.test/i.png")
    );
    assert!(real_favicon(&json!({"faviconUrl": ""})).is_none());
    assert!(real_favicon(&json!({"faviconUrl": "data:image/png;base64,AAAA"})).is_none());
    assert!(real_favicon(&json!({})).is_none());
}

#[tokio::test]
async fn merging_puts_recordings_one_after_the_other() {
    let dir = std::env::temp_dir().join(format!("bd-merge-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = RecorderConfig {
        enabled: true,
        recordings_dir: dir.clone(),
        max_storage_bytes: u64::MAX,
        max_age_secs: 86400,
        max_count: 100,
        audio: false,
        ffmpeg: None,
    };
    let mut ids = Vec::new();
    for (i, ts) in [[0u64, 1000], [0, 3000]].iter().enumerate() {
        let id = Uuid::new_v4();
        let rec = dir.join(id.to_string());
        std::fs::create_dir_all(&rec).unwrap();
        let frames: String = ts
            .iter()
            .map(|t| format!("{{\"t\":{t},\"data\":\"x{i}\"}}\n"))
            .collect();
        std::fs::write(rec.join("frames.jsonl"), frames).unwrap();
        let meta = json!({ "id": id, "session_id": id, "profile": null, "node": "n",
                "started_at_secs": 100 + i as u64, "ended_at_secs": 200, "duration_seconds": 2,
                "frame_count": 2, "size_bytes": 1, "initial_url": format!("https://{i}.test"),
                "final_url": null, "title": format!("t{i}"), "status": "completed" });
        std::fs::write(rec.join("meta.json"), meta.to_string()).unwrap();
        ids.push(id);
    }
    // Second one first; one of them is kept.
    std::fs::write(dir.join(ids[0].to_string()).join(KEEP_FILE), b"").unwrap();
    let order = [ids[1], ids[0]];
    let m = merge_recordings(&config, &order, true).await.unwrap();
    assert_eq!((m.duration_ms, m.duration_seconds), (5500, 5));
    assert!(m.keep && dir.join(m.id.to_string()).join(KEEP_FILE).exists());
    assert!(m.merged_at_secs.is_some());
    assert!(!dir.join(m.id.to_string()).join(MERGING_FILE).exists());
    assert_eq!(m.merged_from, order);
    assert_eq!((m.frame_count, m.title.as_deref()), (4, Some("t1")));
    assert_eq!(m.initial_url.as_deref(), Some("https://1.test"));
    let frames = std::fs::read_to_string(dir.join(m.id.to_string()).join("frames.jsonl")).unwrap();
    let ts: Vec<u64> = frames
        .lines()
        .map(|l| serde_json::from_str::<RecordingFrame>(l).unwrap().t)
        .collect();
    // 3 s of the first, then a gap of MERGE_GAP_MS.
    assert_eq!(ts, [0, 3000, 3500, 4500]);
    assert!(
        ids.iter().all(|id| !dir.join(id.to_string()).exists()),
        "originals deleted"
    );
    assert!(merge_recordings(&config, &[m.id], false).await.is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

fn cand(age: u64, size: u64) -> Candidate {
    Candidate {
        age_ref: age,
        size_bytes: size,
        active: false,
        keep: false,
        busy: false,
    }
}

#[test]
fn kept_recordings_do_not_eat_the_quota() {
    // 5 GB kept, quota 2 GB: the new recording is well within it.
    let gb = 1u64 << 30;
    let mut items = vec![cand(100, 5 * gb), cand(200, gb / 2), cand(300, gb / 2)];
    items[0].keep = true;
    assert!(select_for_removal(&items, 400, 10_000, 2 * gb, 100).is_empty());
    // An active recording is out of it too.
    items[2].active = true;
    items[2].size_bytes = 9 * gb;
    assert!(select_for_removal(&items, 400, 10_000, 2 * gb, 100).is_empty());
    // The others still go, oldest first, when they alone are over.
    items[1].size_bytes = 3 * gb;
    items.push(cand(350, gb));
    assert_eq!(select_for_removal(&items, 400, 10_000, 2 * gb, 100), [1]);
}

#[test]
fn age_and_count_limits_skip_kept_active_and_busy_ones() {
    let mut items = vec![cand(10, 1), cand(20, 1), cand(30, 1), cand(1000, 1)];
    items[0].keep = true;
    items[1].busy = true;
    // Older than 500 s at now=1100: 0 (kept) and 1 (busy) stay, 2 goes.
    assert_eq!(select_for_removal(&items, 1100, 500, u64::MAX, 100), [2]);
    // Count limit 2 with a busy oldest: the busy one is skipped, the next goes.
    let mut items = vec![cand(10, 1), cand(20, 1), cand(30, 1)];
    items[0].busy = true;
    assert_eq!(select_for_removal(&items, 40, 1000, u64::MAX, 2), [1]);
    // Limit 1: the busy one stays whatever, the others make room.
    assert_eq!(select_for_removal(&items, 40, 1000, u64::MAX, 1), [1, 2]);
}

#[test]
fn merged_recordings_start_after_each_other_with_a_gap() {
    assert_eq!(merge_plan(&[3000, 2500]), (vec![0, 3500], 6000));
    assert_eq!(merge_plan(&[1234]), (vec![0], 1234));
    assert_eq!(merge_plan(&[1500, 0, 700]), (vec![0, 2000, 2500], 3200));
}

#[test]
fn a_recordings_length_is_the_longer_of_its_clock_and_its_last_frame() {
    let mut m = serde_json::from_value::<RecordingMeta>(json!({
        "id": Uuid::nil(), "session_id": Uuid::nil(), "node": "n", "started_at_secs": 1,
        "duration_seconds": 2, "frame_count": 0, "size_bytes": 0, "status": "completed"
    }))
    .unwrap();
    // Recordings of older versions have whole seconds only.
    assert_eq!(m.length_ms(), 2000);
    m.duration_ms = 2750;
    assert_eq!(m.length_ms(), 2750);
    assert_eq!(merge_length(3100, &m), 3100);
    assert_eq!(merge_length(100, &m), 2750);
}

#[test]
fn frame_times_never_go_back() {
    assert_eq!(frame_time(900, 1000), 1000);
    assert_eq!(frame_time(1200, 1000), 1200);
}

#[tokio::test]
async fn a_torn_meta_is_rebuilt_from_the_frames() {
    let dir = std::env::temp_dir().join(format!("bd-meta-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = RecorderConfig {
        enabled: true,
        recordings_dir: dir.clone(),
        max_storage_bytes: u64::MAX,
        max_age_secs: u64::MAX,
        max_count: 100,
        audio: false,
        ffmpeg: None,
    };
    let id = Uuid::new_v4();
    let rec = dir.join(id.to_string());
    std::fs::create_dir_all(&rec).unwrap();
    // The last frame line is cut off by the crash.
    let frames = "{\"t\":0,\"url\":\"about:blank\",\"data\":\"a\"}\n\
            {\"t\":800,\"url\":\"https://a.test/\",\"title\":\"A\",\"data\":\"b\"}\n\
            {\"t\":2600,\"url\":\"https://a.test/x\",\"title\":\"B\",\"data\":\"c\"}\n\
            {\"t\":3000,\"da";
    std::fs::write(rec.join("frames.jsonl"), frames).unwrap();
    std::fs::write(rec.join("meta.json"), "{\"id\": \"torn").unwrap();
    let m = get_recording(&config, id).await.expect("rebuilt");
    assert_eq!((m.id, m.frame_count, m.duration_ms), (id, 3, 2600));
    assert_eq!(m.duration_seconds, 2);
    assert_eq!(m.status, "interrupted");
    assert_eq!(m.initial_url.as_deref(), Some("https://a.test/"));
    assert_eq!(m.final_url.as_deref(), Some("https://a.test/x"));
    assert_eq!(m.title.as_deref(), Some("B"));
    // Written back, and listed.
    assert_eq!(list_recordings(&config).await.len(), 1);
    let again: RecordingMeta =
        serde_json::from_slice(&std::fs::read(rec.join("meta.json")).unwrap()).unwrap();
    assert_eq!(again.frame_count, 3);
    // No frames, no recording.
    let empty = dir.join(Uuid::new_v4().to_string());
    std::fs::create_dir_all(&empty).unwrap();
    assert_eq!(list_recordings(&config).await.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn metadata_is_written_all_at_once() {
    let dir = std::env::temp_dir().join(format!("bd-atomic-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let meta = serde_json::from_value::<RecordingMeta>(json!({
        "id": Uuid::nil(), "session_id": Uuid::nil(), "node": "n", "started_at_secs": 1,
        "duration_seconds": 2, "frame_count": 0, "size_bytes": 0, "status": "completed"
    }))
    .unwrap();
    let path = dir.join("meta.json");
    write_meta(&path, &meta).await.unwrap();
    write_meta(&path, &meta).await.unwrap();
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, ["meta.json"]);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn busy_recordings_are_not_deleted_and_running_ones_not_merged() {
    let dir = std::env::temp_dir().join(format!("bd-busy-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = RecorderConfig {
        enabled: true,
        recordings_dir: dir.clone(),
        max_storage_bytes: u64::MAX,
        max_age_secs: u64::MAX,
        max_count: 100,
        audio: false,
        ffmpeg: None,
    };
    let id = Uuid::new_v4();
    let rec = dir.join(id.to_string());
    std::fs::create_dir_all(&rec).unwrap();
    std::fs::write(rec.join("frames.jsonl"), "{\"t\":0,\"data\":\"a\"}\n").unwrap();
    let busy = mark_busy(&[id]).unwrap();
    assert!(is_busy(id));
    assert!(
        !delete_recording(&config, id).await,
        "an export is reading it"
    );
    drop(busy);
    assert!(!is_busy(id));
    assert!(delete_recording(&config, id).await);

    // A running recorder: not busy-able, not mergeable.
    let session = Uuid::new_v4();
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let first = ActiveGuard::new(a, session, Arc::new(AtomicBool::new(false)));
    assert!(is_active(a) && mark_busy(&[a]).is_none());
    assert!(merge_recordings(&config, &[a, b], false).await.is_err());
    // A second recorder for the session stops the first.
    let second = ActiveGuard::new(b, session, Arc::new(AtomicBool::new(false)));
    assert!(first.stop.load(Ordering::SeqCst));
    assert!(!second.stop.load(Ordering::SeqCst));
    drop(first);
    assert!(
        is_active(b),
        "the first one going does not unregister the second"
    );
    drop(second);
    assert!(!is_active(a) && !is_active(b));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn proxied_frames_are_stamped_thinned_and_bounded() {
    let clock = Arc::new(RecordingClock::new());
    let (tx, mut rx) = tokio::sync::mpsc::channel(FRAME_QUEUE);
    let sender = FrameSender {
        tx,
        clock: clock.clone(),
        last: Arc::default(),
    };
    let frame = |d: &str| ProxyRecordingFrame {
        url: None,
        title: None,
        data: d.to_string(),
    };
    assert!(sender.send(frame("a")).is_ok());
    // Too soon after the last one, and unchanged later: dropped.
    assert!(sender.send(frame("b")).is_ok());
    assert!(rx.try_recv().is_ok());
    assert!(rx.try_recv().is_err());
    // While paused nothing is queued.
    clock.set_paused(true);
    assert!(sender.send(frame("c")).is_ok());
    assert!(rx.try_recv().is_err());
    clock.set_paused(false);
    // A full queue drops, it does not block or grow.
    for i in 0..(FRAME_QUEUE * 2) {
        *sender.last.lock().unwrap() = None;
        assert!(sender.send(frame(&format!("f{i}"))).is_ok());
    }
    let mut queued = 0;
    while rx.try_recv().is_ok() {
        queued += 1;
    }
    assert_eq!(queued, FRAME_QUEUE);
    // Once the recorder is gone the sender says so.
    drop(rx);
    *sender.last.lock().unwrap() = None;
    assert!(sender.send(frame("z")).is_err());
}

fn flight_frame(t: u64, size: usize) -> RecordingFrame {
    RecordingFrame {
        t,
        url: Some("https://example.org/".to_string()),
        title: Some("Page".to_string()),
        data: "x".repeat(size),
    }
}

#[test]
fn the_flight_ring_drops_frames_older_than_its_window() {
    let mut ring = FlightRing::new(10, usize::MAX);
    for t in [0, 3000, 6000, 9000, 12_000, 15_000] {
        ring.push(flight_frame(t, 10), t);
    }
    // The window starts at 5000: the frame at 3000 stays as the base, 0 is gone.
    let snap = ring.snapshot(15_000).unwrap();
    let times: Vec<u64> = snap.frames.iter().map(|f| f.t).collect();
    assert_eq!(times, vec![0, 1000, 4000, 7000, 10_000]);
    assert_eq!(snap.duration_ms, 10_000);
    assert_eq!(ring.len(), 5);
}

#[test]
fn a_quiet_page_keeps_its_last_frame_as_the_base() {
    let mut ring = FlightRing::new(10, usize::MAX);
    ring.push(flight_frame(1000, 10), 1000);
    // Minutes later, nothing changed: the one frame still shows the screen.
    let snap = ring.snapshot(600_000).unwrap();
    assert_eq!(snap.frames.len(), 1);
    assert_eq!(snap.frames[0].t, 0);
    assert_eq!(snap.duration_ms, 10_000);
    assert_eq!(ring.buffered_ms(600_000), 10_000);
}

#[test]
fn the_flight_ring_is_bounded_in_bytes_and_drops_the_oldest_first() {
    let one = frame_bytes_for_test();
    let mut ring = FlightRing::new(300, one * 3);
    for i in 0..10u64 {
        ring.push(flight_frame(i * 1000, 1000), i * 1000);
    }
    assert!(ring.bytes() <= one * 3);
    assert_eq!(ring.len(), 3);
    let snap = ring.snapshot(9000).unwrap();
    // The newest three stay; the save starts where the buffer starts.
    assert_eq!(
        snap.frames.iter().map(|f| f.t).collect::<Vec<_>>(),
        vec![0, 1000, 2000]
    );
    assert_eq!(snap.duration_ms, 2000);
}

fn frame_bytes_for_test() -> usize {
    let mut ring = FlightRing::new(60, usize::MAX);
    ring.push(flight_frame(0, 1000), 0);
    ring.bytes()
}

#[test]
fn a_frame_over_the_cap_alone_is_kept() {
    let mut ring = FlightRing::new(60, 10);
    ring.push(flight_frame(0, 1000), 0);
    assert_eq!(ring.len(), 1);
    assert!(ring.snapshot(0).is_some());
}

#[test]
fn an_empty_flight_ring_has_nothing_to_save() {
    let mut ring = FlightRing::new(60, 1000);
    assert!(ring.snapshot(5000).is_none());
    assert_eq!(ring.buffered_ms(5000), 0);
}

#[tokio::test]
async fn a_saved_flight_buffer_is_an_ordinary_recording() {
    let dir = std::env::temp_dir().join(format!("bd-flight-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = RecorderConfig {
        enabled: true,
        recordings_dir: dir.clone(),
        max_storage_bytes: u64::MAX,
        max_age_secs: u64::MAX / 2,
        max_count: 1000,
        audio: false,
        ffmpeg: None,
    };
    let mut ring = FlightRing::new(60, usize::MAX);
    ring.push(flight_frame(500, 100), 500);
    ring.push(flight_frame(2500, 100), 2500);
    let snap = ring.snapshot(4000).unwrap();
    let session = Uuid::new_v4();
    let id = write_flight_recording(&config, session, Some("p".into()), "n".into(), &snap)
        .await
        .unwrap();
    let meta = get_recording(&config, id).await.unwrap();
    assert_eq!(meta.session_id, session);
    assert_eq!(meta.status, "completed");
    assert_eq!(meta.frame_count, 2);
    assert_eq!(meta.duration_ms, 4000);
    assert_eq!(meta.initial_url.as_deref(), Some("https://example.org/"));
    assert_eq!(meta.title.as_deref(), Some("Flight recorder: Page"));
    let text = std::fs::read_to_string(dir.join(id.to_string()).join("frames.jsonl")).unwrap();
    let frames: Vec<RecordingFrame> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[1].t, 2500);
    assert_eq!(meta.size_bytes, text.len() as u64);
    let _ = std::fs::remove_dir_all(&dir);
}

fn test_config(name: &str) -> RecorderConfig {
    let dir = std::env::temp_dir().join(format!("bd-{name}-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    RecorderConfig {
        enabled: true,
        recordings_dir: dir,
        max_storage_bytes: u64::MAX,
        max_age_secs: 86400 * 365 * 100,
        max_count: 100,
        audio: false,
        ffmpeg: None,
    }
}

#[tokio::test]
async fn a_busy_browser_does_not_end_the_recording_but_a_dead_one_does() {
    let config = test_config("stall");
    // Takes connections and never answers, like a Chromium that is busy.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let start = || {
        start_recording(
            Uuid::new_v4(),
            Some(port),
            None,
            "n".into(),
            config.clone(),
            None,
            None,
        )
    };
    let handle = start();
    // Two requests in: the first one timed out.
    let mut held = Vec::new();
    for _ in 0..2 {
        let next = tokio::time::timeout(Duration::from_secs(10), listener.accept());
        held.push(next.await.expect("asks again").unwrap());
    }
    assert!(!handle.is_ended(), "a timeout is not the end");
    // The browser dies: its port refuses.
    drop(listener);
    drop(held);
    tokio::time::timeout(Duration::from_secs(10), handle.ended())
        .await
        .expect("the recorder ends with its browser");
    assert!(handle.is_ended());
    let _ = std::fs::remove_dir_all(&config.recordings_dir);
}

#[tokio::test]
async fn the_recordings_list_follows_every_change_of_the_metadata() {
    let config = test_config("meta-cache");
    let mut ids = Vec::new();
    for n in 0..2u64 {
        let id = Uuid::new_v4();
        let rec = rec_dir_of(&config, id);
        std::fs::create_dir_all(&rec).unwrap();
        let meta = json!({
            "id": id, "session_id": Uuid::new_v4(), "profile": null, "node": "n",
            "started_at_secs": 1000 - n, "ended_at_secs": 1010, "duration_seconds": 10,
            "frame_count": 1, "size_bytes": 100, "initial_url": null, "final_url": null,
            "title": "old", "status": "completed"
        });
        std::fs::write(rec.join("meta.json"), meta.to_string()).unwrap();
        ids.push(id);
    }
    let titles = |list: Vec<RecordingMeta>| -> Vec<String> {
        list.into_iter().filter_map(|m| m.title).collect()
    };
    let cached = || META_CACHE.lock().unwrap()[&config.recordings_dir].clone();
    assert_eq!(titles(list_recordings(&config).await), ["old", "old"]);
    let first = cached();
    assert_eq!(titles(list_recordings(&config).await), ["old", "old"]);
    assert!(
        Arc::ptr_eq(&first, &cached()),
        "nothing changed: not read again"
    );
    // Rewritten by the recorder, same length.
    let path = rec_dir_of(&config, ids[0]).join("meta.json");
    let mut meta = get_recording(&config, ids[0]).await.unwrap();
    meta.title = Some("new".into());
    write_meta(&path, &meta).await.unwrap();
    assert_eq!(titles(list_recordings(&config).await), ["new", "old"]);
    // Edited in place by somebody else.
    let raw = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, raw.replace("new", "edited")).unwrap();
    assert_eq!(titles(list_recordings(&config).await), ["edited", "old"]);
    // Kept, and not any more.
    for keep in [true, false] {
        assert!(set_keep(&config, ids[0], keep).await);
        assert_eq!(list_recordings(&config).await[0].keep, keep);
    }
    // Deleted.
    assert!(delete_recording(&config, ids[0]).await);
    assert_eq!(titles(list_recordings(&config).await), ["old"]);
    assert_eq!(cached().len(), 1);
    let _ = std::fs::remove_dir_all(&config.recordings_dir);
}

#[test]
fn a_lost_screenshot_is_asked_for_again_ever_more_patiently() {
    let mut shots = Shots::default();
    let t0 = Instant::now();
    let secs = |n| t0 + Duration::from_secs(n);
    let first = shots.next(t0).unwrap();
    assert!(shots.next(secs(1)).is_none(), "one at a time");
    let second = shots.next(secs(3)).expect("taken for lost");
    assert!(shots.next(secs(8)).is_none(), "twice as patient");
    let third = shots.next(secs(9)).unwrap();
    assert!(first < second && second < third);
    // A slow browser answers an old one: the last is still to come.
    shots.answered(first);
    assert!(shots.next(secs(10)).is_none());
    shots.answered(third);
    assert!(shots.next(secs(10)).is_some());
    assert!(shots.next(secs(13)).is_some(), "patience starts over");
    // A browser that never answers is asked rarely, not never.
    let mut shots = Shots::default();
    let asked = (0..3600).filter(|n| shots.next(secs(*n)).is_some()).count();
    assert!((60..90).contains(&asked), "{asked} in an hour");
}

#[tokio::test]
async fn a_grabber_that_ended_is_started_again_but_not_at_once() {
    let grab = DisplayGrab {
        ffmpeg: "false".into(),
        display: ":0".into(),
        size: (800, 600),
    };
    let (area, t0) = ((0, 87, 800, 512), Instant::now());
    let mut slot = GrabberSlot::default();
    slot.keep_running(&grab, area, t0);
    if let Some(g) = slot.running.as_mut() {
        g.child.wait().await.unwrap();
    }
    slot.keep_running(&grab, area, t0 + GRABBER_RETRY / 2);
    assert_eq!(slot.started, Some((area, t0)));
    let later = t0 + GRABBER_RETRY;
    slot.keep_running(&grab, area, later);
    assert_eq!(slot.started, Some((area, later)), "started again");
    // One that runs is left alone, unless the area changes.
    slot.running = Some(Grabber {
        child: tokio::process::Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .unwrap(),
        latest: Arc::default(),
    });
    let much_later = later + GRABBER_RETRY * 10;
    slot.keep_running(&grab, area, much_later);
    assert_eq!(slot.started, Some((area, later)));
    let other = (0, 87, 640, 480);
    slot.keep_running(&grab, other, much_later);
    assert_eq!(slot.started, Some((other, much_later)));
}

#[test]
fn a_picture_that_was_dropped_is_taken_when_it_comes_again() {
    let (sender, mut taken) = test_frame_sender();
    let send = |d: &str| {
        if let Some((at, _)) = sender.last.lock().unwrap().as_mut() {
            *at = Instant::now().checked_sub(RECORD_FRAME_INTERVAL).unwrap();
        }
        let frame = ProxyRecordingFrame {
            url: None,
            title: None,
            data: d.into(),
        };
        sender.send(frame).unwrap();
    };
    for i in 0..FRAME_QUEUE {
        send(&i.to_string());
    }
    send("still"); // the queue is full
    while taken().is_some() {}
    send("still");
    assert_eq!(taken().unwrap().data, "still");
    send("still");
    assert!(taken().is_none(), "shown already");
}

fn frame_line(t: u64, data: &str) -> String {
    format!("{{\"t\":{t},\"data\":\"{data}\"}}\n")
}

fn write_recording(config: &RecorderConfig, frames: Option<&str>) -> Uuid {
    let id = Uuid::new_v4();
    let dir = rec_dir_of(config, id);
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(frames) = frames {
        std::fs::write(dir.join("frames.jsonl"), frames).unwrap();
    }
    let meta = json!({ "id": id, "session_id": id, "profile": null, "node": "n",
        "started_at_secs": 100, "ended_at_secs": 200, "duration_seconds": 1,
        "frame_count": 1, "size_bytes": 1, "initial_url": null, "final_url": null,
        "title": null, "status": "completed" });
    std::fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
    id
}

#[tokio::test]
async fn a_merge_never_deletes_what_it_could_not_read() {
    let config = test_config("merge-unread");
    let good = write_recording(&config, Some(&frame_line(0, "a")));
    let exists = |id: Uuid| rec_dir_of(&config, id).join("meta.json").exists();
    // Without its frames the merge fails, and leaves everything as it was.
    let no_frames = write_recording(&config, None);
    let err = merge_recordings(&config, &[good, no_frames], true)
        .await
        .unwrap_err();
    assert!(err.contains(&no_frames.to_string()), "{err}");
    assert!(exists(good) && exists(no_frames));
    assert_eq!(
        std::fs::read_dir(&config.recordings_dir).unwrap().count(),
        2
    );
    // With a damaged one the rest is merged, and only the whole source goes.
    let damaged = format!("{}garbage\n{}", frame_line(0, "b"), frame_line(5, "c"));
    let damaged = write_recording(&config, Some(&damaged));
    let merged = merge_recordings(&config, &[good, damaged], true)
        .await
        .unwrap();
    assert_eq!(merged.frame_count, 3);
    assert!(!exists(good) && exists(damaged));
    let _ = std::fs::remove_dir_all(&config.recordings_dir);
}

#[tokio::test]
async fn a_full_disk_ends_the_recording_and_counts_no_frame() {
    let config = test_config("full");
    let id = write_recording(&config, None);
    let dir = rec_dir_of(&config, id);
    let mut meta = load_meta(&config, id).await.unwrap();
    let mut writer = Some(
        crate::persist::private_append(Path::new("/dev/full"))
            .await
            .unwrap(),
    );
    let (mut total, mut last_t) = (0, 0);
    write_single_frame(
        &mut writer,
        None,
        &mut meta,
        &dir.join("meta.json"),
        &dir,
        &mut total,
        &mut Instant::now(),
        &RecordingClock::new(),
        &mut last_t,
        &mut None,
        &mut None,
        "x".into(),
        None,
        None,
        None,
    )
    .await;
    assert!(writer.is_none(), "the loop ends without a file");
    assert_eq!(total, 0);
    let _ = std::fs::remove_dir_all(&config.recordings_dir);
}

#[test]
fn small_files_are_read_again_only_when_they_changed() {
    let config = test_config("file-cache");
    let dir = config.recordings_dir.join("one");
    std::fs::create_dir(&dir).unwrap();
    let cache = FileCache::new();
    let reads = std::cell::Cell::new(0);
    let look = || {
        cache.read_all(files_of_recordings(&config.recordings_dir, "x"), |_, b| {
            reads.set(reads.get() + 1);
            (!b.is_empty()).then_some(b.len())
        })
    };
    assert!(look().is_empty());
    std::fs::write(dir.join("x"), "abc").unwrap();
    assert_eq!(look()["recording/one"], 3);
    assert_eq!(look()["recording/one"], 3);
    assert_eq!(reads.get(), 1);
    std::fs::write(dir.join("x"), "abcd").unwrap();
    assert_eq!(look()["recording/one"], 4);
    // Nothing of interest in it: remembered as well.
    std::fs::write(dir.join("x"), "").unwrap();
    assert!(look().is_empty() && look().is_empty());
    assert_eq!(reads.get(), 3);
    std::fs::remove_file(dir.join("x")).unwrap();
    assert!(look().is_empty());
    assert!(cache.0.lock().unwrap().is_empty(), "forgotten");
    let _ = std::fs::remove_dir_all(&config.recordings_dir);
}
