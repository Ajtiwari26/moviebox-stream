use std::net::SocketAddr;
use std::process::Command;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::get;
use http_body_util::BodyExt;
use moviebox_stream_server::build_app;
use moviebox_stream_server::state::{AppState, StoragePaths};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send_json(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, json)
}

#[tokio::test]
async fn health_favorites_and_history_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let state = AppState::new(StoragePaths::in_root(tmp.path()));
    let app = build_app(state, None);

    let (status, health) = send_json(
        &app,
        Request::builder().uri("/api/health").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], "ok");
    assert_eq!(health["ffmpeg_available"], true);
    assert_eq!(health["ffprobe_available"], true);

    // Toggle favorite on -> true, again -> false
    let (status, fav1) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/favorites/toggle")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "moviebox",
                    "subject_id": "test-123",
                    "title": "Test Movie",
                    "is_series": false,
                    "release_year": "2026"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fav1["is_favorite"], true);

    let (status, fav_list) = send_json(
        &app,
        Request::builder().uri("/api/favorites").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fav_list.as_array().unwrap().len(), 1);
    assert_eq!(fav_list[0]["subject_id"], "test-123");

    // Record watch progress and verify continue watching filter
    let (status, _) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/history/progress")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "moviebox",
                    "subject_id": "test-123",
                    "title": "Test Movie",
                    "is_series": false,
                    "release_year": "2026",
                    "season": 0,
                    "episode": 0,
                    "progress_seconds": 120,
                    "duration_seconds": 1200,
                    "completed": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, hist) = send_json(
        &app,
        Request::builder().uri("/api/history").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hist["continue_watching"].as_array().unwrap().len(), 1);
    assert_eq!(hist["continue_watching"][0]["id"], "test-123");
}

#[tokio::test]
async fn live_tv_playlist_and_relay_rewrite_plus_ffmpeg_hls_seek() {
    let tmp = tempfile::tempdir().unwrap();
    let media_dir = tmp.path().join("media");
    std::fs::create_dir_all(&media_dir).unwrap();

    // Synthesize a local 4s dual-audio MKV fixture + SRT subtitle.
    let srt_path = media_dir.join("sub.srt");
    std::fs::write(&srt_path, "1\n00:00:00,100 --> 00:00:03,500\nDual audio web subtitle\n").unwrap();
    let mkv_path = media_dir.join("fixture.mkv");
    let ffmpeg_gen = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-f", "lavfi", "-i", "testsrc=duration=4:size=320x180:rate=24"])
        .args(["-f", "lavfi", "-i", "anullsrc=d=4"])
        .args(["-f", "lavfi", "-i", "anullsrc=d=4"])
        .arg("-i")
        .arg(&srt_path)
        .args([
            "-map", "0:v", "-map", "1:a", "-map", "2:a", "-map", "3:s",
            "-c:v", "libx264", "-preset", "ultrafast",
            "-c:a:0", "aac", "-c:a:1", "aac", "-c:s", "srt",
            "-metadata:s:a:0", "language=eng", "-metadata:s:a:0", "title=Original",
            "-metadata:s:a:1", "language=hin", "-metadata:s:a:1", "title=Hindi",
            "-metadata:s:s:0", "language=eng", "-metadata:s:s:0", "title=English",
        ])
        .arg(&mkv_path)
        .status()
        .unwrap();
    assert!(ffmpeg_gen.success());

    // Local upstream HTTP fixture server serving HLS manifest and MKV bytes.
    let mkv_bytes = std::fs::read(&mkv_path).unwrap();
    let mkv_serve_path = mkv_path.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr: SocketAddr = listener.local_addr().unwrap();
    let upstream_app = Router::new()
        .route(
            "/hls/index.m3u8",
            get(|| async { "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.ts\n#EXT-X-ENDLIST\n" }),
        )
        .route("/hls/seg0.ts", get(|| async { b"TSSEGMENTBYTES".to_vec() }))
        .route_service(
            "/fixture.mkv",
            tower_http::services::ServeFile::new(mkv_serve_path),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream_app).await;
    });

    // Write local M3U playlist and load via /api/tv/playlists + /api/tv/channels
    let m3u_path = tmp.path().join("playlist.m3u");
    std::fs::write(
        &m3u_path,
        format!(
            "#EXTM3U\n#EXTINF:-1 tvg-id=\"ch1\" group-title=\"TestGroup\",Test HLS\nhttp://{upstream_addr}/hls/index.m3u8\n"
        ),
    )
    .unwrap();

    let state = AppState::new_with_options(StoragePaths::in_root(tmp.path()), true, None);
    let app = build_app(state, None);

    let (status, _) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/tv/playlists")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "url": m3u_path.to_string_lossy() }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, ch_resp) = send_json(
        &app,
        Request::builder().uri("/api/tv/channels").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tv_relay_key = ch_resp["channels"][0]["tv_relay_key"].as_str().unwrap().to_string();

    // Prepare Live TV playback and fetch relayed manifest (verifies HLS segment rewriting).
    let (status, prep_tv) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/play/prepare")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "tv_relay_key": tv_relay_key }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(prep_tv["mode"], "shaka");
    let relay_manifest_url = prep_tv["play_url"].as_str().unwrap().to_string();

    let manifest_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&relay_manifest_url)
                .header("host", "127.0.0.1:3030")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let manifest_status = manifest_resp.status();
    let manifest_body = String::from_utf8(
        manifest_resp.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
    .unwrap();
    assert_eq!(manifest_status, StatusCode::OK, "manifest body: {manifest_body}");
    assert!(manifest_body.contains("/api/relay/"));
    assert!(!manifest_body.contains("http://127.0.0.1:3030/api/relay/"));
    assert!(manifest_body.contains("seg0.ts"));

    // Prepare MKV via ReleaseRegistry -> automatic multi-audio FFmpeg HLS + embedded sub + seek + delete.
    let state2 = AppState::new_with_options(StoragePaths::in_root(tmp.path()), true, None);
    state2
        .release_registry
        .register(moviebox_stream_server::state::RegisteredRelease {
            key: "mkv-rel-1".to_string(),
            subject_id: "sub-mkv".to_string(),
            title: "Dual Audio Sample".to_string(),
            season: 1,
            episode: 1,
            release: moviebox_tui::models::Release {
                provider: moviebox_tui::models::ProviderKind::Dramachi,
                filename: "fixture.mkv".to_string(),
                quality: Some("1080p".to_string()),
                codec: Some("H.264".to_string()),
                language: None,
                size_bytes: Some(mkv_bytes.len() as u64),
                season: Some(1),
                episode: Some(1),
                mirrors: vec![moviebox_tui::models::SourceMirror {
                    label: "LocalFixture".to_string(),
                    resolver_url: format!("http://{upstream_addr}/fixture.mkv"),
                    headers: vec![],
                    direct_file: true,
                }],
                resource_id: None,
            },
        })
        .await;
    let app2 = build_app(state2, None);

    let (status, prep_mkv) = send_json(
        &app2,
        Request::builder()
            .method("POST")
            .uri("/api/play/prepare")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "release_key": "mkv-rel-1", "start_secs": 2.0 }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(prep_mkv["mode"], "hls_transcode");
    assert_eq!(prep_mkv["audio_tracks"].as_array().unwrap().len(), 2);
    assert_eq!(prep_mkv["embedded_subtitles"].as_array().unwrap().len(), 1);

    let master_url = prep_mkv["play_url"].as_str().unwrap().to_string();
    let sid = prep_mkv["session_id"].as_str().unwrap().to_string();
    let master_resp = app2
        .clone()
        .oneshot(Request::builder().uri(&master_url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(master_resp.status(), StatusCode::OK);
    let master_txt = String::from_utf8(
        master_resp.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
    .unwrap();
    assert!(master_txt.contains("#EXT-X-MEDIA:TYPE=AUDIO"));

    // Serve extracted embedded VTT subtitle
    let vtt_url = prep_mkv["embedded_subtitles"][0]["vtt_url"].as_str().unwrap().to_string();
    let vtt_resp = app2
        .clone()
        .oneshot(Request::builder().uri(&vtt_url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(vtt_resp.status(), StatusCode::OK);
    let vtt_txt = String::from_utf8(
        vtt_resp.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
    .unwrap();
    assert!(vtt_txt.contains("Dual audio web subtitle"));

    assert!(master_txt.contains("stream_v360.m3u8"));
    assert!(!master_txt.contains("stream_v720.m3u8"));
    assert_eq!(prep_mkv["processing_mode"], "transcode");
    assert_eq!(prep_mkv["source_height"], 360);
    // Seeking before the generated range must restart even if the encode already finished.
    let (status, seek_resp) = send_json(
        &app2,
        Request::builder()
            .method("POST")
            .uri(format!("/api/player/{sid}/seek"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "seconds": 0.1 }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "seek_resp: {seek_resp}");
    assert_eq!(seek_resp["generation"], 2);
    assert!(seek_resp["master_url"].as_str().unwrap().contains("/g2/master.m3u8"));
    assert_eq!(seek_resp["start_offset_secs"], 0.1);
    // Even after FFmpeg has exited, a finished EVENT playlist is seekable.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (_, player) = send_json(
                &app2,
                Request::builder().uri(format!("/api/player/{sid}/status")).body(Body::empty()).unwrap(),
            ).await;
            if player["finished"] == true && player["child_exited"] == true {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }).await.expect("fixture should finish encoding");
    let (status, local) = send_json(
        &app2,
        Request::builder()
            .method("POST")
            .uri(format!("/api/player/{sid}/seek"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "seconds": 1.5 }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(local["action"], "local");
    assert_eq!(local["generation"], 2);

    let (status, _) = send_json(
        &app2,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/player/{sid}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn mirror_failover_skips_rate_limited_429_source() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr: SocketAddr = listener.local_addr().unwrap();
    let upstream_app = Router::new()
        .route(
            "/limited.mp4",
            get(|| async { (StatusCode::TOO_MANY_REQUESTS, "rate limited") }),
        )
        .route(
            "/healthy.mp4",
            get(|| async {
                (
                    StatusCode::PARTIAL_CONTENT,
                    [("content-type", "video/mp4"), ("content-range", "bytes 0-3/100")],
                    b"MP4!".to_vec(),
                )
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream_app).await;
    });

    let state = AppState::new_with_options(StoragePaths::in_root(tmp.path()), true, None);
    state
        .release_registry
        .register(moviebox_stream_server::state::RegisteredRelease {
            key: "rel-429".to_string(),
            subject_id: "sub-sv".to_string(),
            title: "Mirror 1 (429)".to_string(),
            season: 3,
            episode: 3,
            release: moviebox_tui::models::Release {
                provider: moviebox_tui::models::ProviderKind::MovieBox,
                filename: "sv-480p.mp4".to_string(),
                quality: Some("480p".to_string()),
                codec: Some("h264".to_string()),
                language: None,
                size_bytes: Some(100),
                season: Some(3),
                episode: Some(3),
                mirrors: vec![moviebox_tui::models::SourceMirror {
                    label: "Mirror429".to_string(),
                    resolver_url: format!("http://{upstream_addr}/limited.mp4"),
                    headers: vec![],
                    direct_file: true,
                }],
                resource_id: None,
            },
        })
        .await;
    state
        .release_registry
        .register(moviebox_stream_server::state::RegisteredRelease {
            key: "rel-ok".to_string(),
            subject_id: "sub-sv".to_string(),
            title: "Mirror 2 (Healthy)".to_string(),
            season: 3,
            episode: 3,
            release: moviebox_tui::models::Release {
                provider: moviebox_tui::models::ProviderKind::MovieBox,
                filename: "sv-backup.mp4".to_string(),
                quality: Some("480p".to_string()),
                codec: Some("h264".to_string()),
                language: None,
                size_bytes: Some(100),
                season: Some(3),
                episode: Some(3),
                mirrors: vec![moviebox_tui::models::SourceMirror {
                    label: "HealthyBackup".to_string(),
                    resolver_url: format!("http://{upstream_addr}/healthy.mp4"),
                    headers: vec![],
                    direct_file: true,
                }],
                resource_id: None,
            },
        })
        .await;

    let app = build_app(state, None);
    let (status, prep) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/play/prepare")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "release_key": "rel-429" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "expected auto failover 200, got {prep}");
    assert_eq!(prep["active_release_key"], "rel-ok");
    assert_eq!(prep["source_label"], "HealthyBackup");
    assert!(prep["play_url"].as_str().unwrap().contains("/healthy.mp4"));
    assert!(prep["fallback_notice"].as_str().unwrap().contains("HealthyBackup"));
}

#[tokio::test]
async fn moviebox_bcdn_cdn_header_negotiation_streams_206() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr: SocketAddr = listener.local_addr().unwrap();

    // Emulate bcdn6/bcdn7 CDN rules: Referer -> 429, Chrome/Mozilla/missing UA -> 428, player UA -> 206.
    let upstream_app = Router::new().route(
        "/resource/silicon-valley-s03e03.mp4",
        get(|headers: HeaderMap| async move {
            if headers.contains_key("referer") {
                return StatusCode::TOO_MANY_REQUESTS.into_response_compat(b"no referer");
            }
            let ua = headers
                .get("user-agent")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if ua.is_empty() || ua.contains("Chrome/") || ua.starts_with("Mozilla/") {
                return StatusCode::PRECONDITION_REQUIRED.into_response_compat(b"no browser ua");
            }
            axum::response::Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header("content-type", "video/mp4")
                .header("content-range", "bytes 0-5/6")
                .body(Body::from(b"MP4OK!".to_vec()))
                .unwrap()
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream_app).await;
    });

    // Verify DASH manifests (.mpd) still retain Referer/Cookie intact.
    let manifest_hdrs = moviebox_stream_server::relay::normalize_stream_headers(
        true,
        "https://sbcdn3.hakunaymatata.com/resource/1/index.mpd?sign=abc",
        &[
            ("Referer".into(), "https://sportslive.wine".into()),
            ("Cookie".into(), "mb=1".into()),
        ],
    );
    assert!(
        manifest_hdrs
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("referer"))
    );
    assert!(
        manifest_hdrs
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("cookie"))
    );

    let state = AppState::new_with_options(StoragePaths::in_root(tmp.path()), true, None);
    state
        .release_registry
        .register(moviebox_stream_server::state::RegisteredRelease {
            key: "rel-bcdn-mock".to_string(),
            subject_id: "506471152806682632".to_string(),
            title: "480p h264".to_string(),
            season: 3,
            episode: 3,
            release: moviebox_tui::models::Release {
                provider: moviebox_tui::models::ProviderKind::MovieBox,
                filename: "Silicon.Valley.S03E03.mp4".to_string(),
                quality: Some("480p".to_string()),
                codec: Some("h264".to_string()),
                language: None,
                size_bytes: Some(123_456_789),
                season: Some(3),
                episode: Some(3),
                mirrors: vec![moviebox_tui::models::SourceMirror {
                    label: "480p h264".to_string(),
                    resolver_url: format!(
                        "http://{upstream_addr}/resource/silicon-valley-s03e03.mp4"
                    ),
                    headers: vec![
                        ("Referer".to_string(), "https://sportslive.wine".to_string()),
                        (
                            "User-Agent".to_string(),
                            moviebox_tui::net::DEFAULT_BROWSER_USER_AGENT.to_string(),
                        ),
                    ],
                    direct_file: true,
                }],
                resource_id: None,
            },
        })
        .await;

    let app = build_app(state, None);
    let (status, prep) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/play/prepare")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "release_key": "rel-bcdn-mock" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "expected healthy 200, got {prep}");

    let play_url = prep["play_url"].as_str().unwrap();
    let stream_resp = app
        .oneshot(
            Request::builder()
                .uri(play_url)
                .header("range", "bytes=0-5")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stream_resp.status(), StatusCode::PARTIAL_CONTENT);
    let body = stream_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"MP4OK!");
}

#[tokio::test]
async fn hls_startup_failure_fails_over_cleanly_without_404_master() {
    let tmp = tempfile::tempdir().unwrap();
    let good_mkv = tmp.path().join("healthy_sample.mkv");
    let fixture_status = tokio::process::Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-f", "lavfi", "-i", "testsrc=duration=2:size=320x180:rate=24"])
        .args(["-f", "lavfi", "-i", "anullsrc=d=2"])
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac"])
        .arg(&good_mkv)
        .status()
        .await
        .expect("ffmpeg must run");
    assert!(fixture_status.success(), "fixture mkv failed");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr: SocketAddr = listener.local_addr().unwrap();
    let upstream_app = Router::new().route(
        "/quota-broken.mkv",
        get(|headers: HeaderMap| async move {
            if headers.contains_key("range") {
                return axum::response::Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header("content-type", "video/x-matroska")
                    .header("content-range", "bytes 0-3/100")
                    .body(Body::from(b"EBM!".to_vec()))
                    .unwrap();
            }
            StatusCode::FORBIDDEN.into_response_compat(b"downloadQuotaExceeded")
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream_app).await;
    });

    let state = AppState::new_with_options(StoragePaths::in_root(tmp.path()), true, None);
    state
        .release_registry
        .register(moviebox_stream_server::state::RegisteredRelease {
            key: "rel-mkv-403".to_string(),
            subject_id: "arrival-test".to_string(),
            title: "Arrival Broken Worker".to_string(),
            season: 0,
            episode: 0,
            release: moviebox_tui::models::Release {
                provider: moviebox_tui::models::ProviderKind::Dramachi,
                filename: "Arrival.2016.2160p.mkv".to_string(),
                quality: Some("2160p".to_string()),
                codec: Some("H.265".to_string()),
                language: Some("English".to_string()),
                size_bytes: Some(100),
                season: None,
                episode: None,
                mirrors: vec![moviebox_tui::models::SourceMirror {
                    label: "QuotaWorkers".to_string(),
                    resolver_url: format!("http://{upstream_addr}/quota-broken.mkv"),
                    headers: vec![],
                    direct_file: true,
                }],
                resource_id: None,
            },
        })
        .await;
    state
        .release_registry
        .register(moviebox_stream_server::state::RegisteredRelease {
            key: "rel-mkv-good".to_string(),
            subject_id: "arrival-test".to_string(),
            title: "Arrival Healthy Mirror".to_string(),
            season: 0,
            episode: 0,
            release: moviebox_tui::models::Release {
                provider: moviebox_tui::models::ProviderKind::Dramachi,
                filename: "Arrival.2016.1080p.mkv".to_string(),
                quality: Some("1080p".to_string()),
                codec: Some("H.264".to_string()),
                language: Some("English".to_string()),
                size_bytes: Some(5000),
                season: None,
                episode: None,
                mirrors: vec![moviebox_tui::models::SourceMirror {
                    label: "HealthyLocal".to_string(),
                    resolver_url: good_mkv.to_string_lossy().to_string(),
                    headers: vec![],
                    direct_file: true,
                }],
                resource_id: None,
            },
        })
        .await;

    let app = build_app(state, None);
    let (status, prep) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/play/prepare")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "release_key": "rel-mkv-403",
                    "fallback_release_keys": ["rel-mkv-good"]
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "expected HLS failover 200, got {prep}");
    assert_eq!(prep["active_release_key"], "rel-mkv-good");

    let master_url = prep["play_url"].as_str().unwrap().to_string();
    let master_resp = app
        .clone()
        .oneshot(Request::builder().uri(&master_url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(master_resp.status(), StatusCode::OK);

    let sid = prep["session_id"].as_str().unwrap();
    let _ = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/player/{sid}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
}

#[tokio::test]
async fn ssrf_and_api_token_auth_guards() {
    let tmp = tempfile::tempdir().unwrap();
    let state = AppState::new_with_options(
        StoragePaths::in_root(tmp.path()),
        false,
        Some("test-secret-token".to_string()),
    );
    let app = build_app(state, None);

    // Health remains unauthenticated
    let (status, _) = send_json(
        &app,
        Request::builder().uri("/api/health").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Protected route rejects missing token
    let (status, _) = send_json(
        &app,
        Request::builder().uri("/api/favorites").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Auth status is public and reports auth_required=true, authenticated=false when logged out
    let (status, auth_status) = send_json(
        &app,
        Request::builder().uri("/api/auth/status").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(auth_status["auth_required"], true);
    assert_eq!(auth_status["authenticated"], false);

    // Login rejects wrong token and accepts matching token with HttpOnly SameSite=Lax Secure cookie
    let (status, _) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "token": "wrong-token" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header("content-type", "application/json")
                .header("x-forwarded-proto", "https")
                .body(Body::from(json!({ "token": "test-secret-token" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let set_cookie = login_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("moviebox_session=test-secret-token"));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    assert!(set_cookie.contains("Secure"));
    let cookie_pair = set_cookie.split(';').next().unwrap();

    // Protected route accepts valid session cookie
    let (status, _) = send_json(
        &app,
        Request::builder()
            .uri("/api/favorites")
            .header("cookie", cookie_pair)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Protected route accepts matching Bearer token
    let (status, _) = send_json(
        &app,
        Request::builder()
            .uri("/api/favorites")
            .header("authorization", "Bearer test-secret-token")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Loopback playlist URL blocked by SSRF policy when allow_private_net is false
    let (status, body) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/tv/playlists")
            .header("authorization", "Bearer test-secret-token")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "url": "http://127.0.0.1:9999/list.m3u" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
}

#[tokio::test]
async fn vod_1080p_and_2160p_adaptive_and_original_copy_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let mkv_1080 = tmp.path().join("sample_1080p.mkv");
    let mkv_2160 = tmp.path().join("sample_2160p.mkv");

    let gen_1080 = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-f", "lavfi", "-i", "testsrc=duration=2:size=1920x1080:rate=24"])
        .args(["-f", "lavfi", "-i", "anullsrc=d=2"])
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .arg(&mkv_1080)
        .status()
        .unwrap();
    assert!(gen_1080.success(), "1080p fixture failed");

    let gen_2160 = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-f", "lavfi", "-i", "color=c=black:size=3840x2160:duration=2:rate=24"])
        .args(["-f", "lavfi", "-i", "anullsrc=d=2"])
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .arg(&mkv_2160)
        .status()
        .unwrap();
    assert!(gen_2160.success(), "2160p fixture failed");

    let state = AppState::new_with_options(StoragePaths::in_root(tmp.path()), true, None);
    state
        .release_registry
        .register(moviebox_stream_server::state::RegisteredRelease {
            key: "rel-1080".to_string(),
            subject_id: "sub-hd".to_string(),
            title: "HD Test".to_string(),
            season: 0,
            episode: 0,
            release: moviebox_tui::models::Release {
                provider: moviebox_tui::models::ProviderKind::Dramachi,
                filename: "HD.Test.1080p.mkv".to_string(),
                quality: Some("1080p".to_string()),
                codec: Some("H.264".to_string()),
                language: Some("English".to_string()),
                size_bytes: Some(1000),
                season: None,
                episode: None,
                mirrors: vec![moviebox_tui::models::SourceMirror {
                    label: "Local1080".to_string(),
                    resolver_url: mkv_1080.to_string_lossy().to_string(),
                    headers: vec![],
                    direct_file: true,
                }],
                resource_id: None,
            },
        })
        .await;
    state
        .release_registry
        .register(moviebox_stream_server::state::RegisteredRelease {
            key: "rel-2160".to_string(),
            subject_id: "sub-uhd".to_string(),
            title: "UHD Test".to_string(),
            season: 0,
            episode: 0,
            release: moviebox_tui::models::Release {
                provider: moviebox_tui::models::ProviderKind::Dramachi,
                filename: "UHD.Test.2160p.mkv".to_string(),
                quality: Some("2160p".to_string()),
                codec: Some("H.264".to_string()),
                language: Some("English".to_string()),
                size_bytes: Some(2000),
                season: None,
                episode: None,
                mirrors: vec![moviebox_tui::models::SourceMirror {
                    label: "Local2160".to_string(),
                    resolver_url: mkv_2160.to_string_lossy().to_string(),
                    headers: vec![],
                    direct_file: true,
                }],
                resource_id: None,
            },
        })
        .await;

    let app = build_app(state, None);

    // 1080p adaptive must include 360p, 720p, and 1080p renditions.
    let (status, prep_1080) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/play/prepare")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "release_key": "rel-1080" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "1080 adaptive failed: {prep_1080}");
    assert_eq!(prep_1080["source_height"], 1080);
    assert_eq!(prep_1080["hls_heights"], json!([360, 720, 1080]));
    assert_eq!(prep_1080["quality_mode"], "adaptive");
    let master_1080 = String::from_utf8(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(prep_1080["play_url"].as_str().unwrap())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(master_1080.contains("stream_v360.m3u8"), "master: {master_1080}");
    assert!(master_1080.contains("stream_v720.m3u8"), "master: {master_1080}");
    assert!(master_1080.contains("stream_v1080.m3u8"), "master: {master_1080}");
    assert!(master_1080.contains("RESOLUTION=1920x1080"), "master: {master_1080}");
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/player/{}", prep_1080["session_id"].as_str().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await;

    // 2160p adaptive keeps default encode <= 1080p while advertising source_height=2160.
    let (status, prep_2160_auto) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/play/prepare")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "release_key": "rel-2160" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "2160 adaptive failed: {prep_2160_auto}");
    assert_eq!(prep_2160_auto["source_height"], 2160);
    assert_eq!(prep_2160_auto["hls_heights"], json!([360, 720, 1080]));
    assert_eq!(prep_2160_auto["quality_mode"], "adaptive");
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/player/{}", prep_2160_auto["session_id"].as_str().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await;

    // Explicit original quality delivers true 2160p via H.264 stream-copy.
    let (status, prep_2160_orig) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/play/prepare")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "release_key": "rel-2160", "quality_mode": "original" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "2160 original failed: {prep_2160_orig}");
    assert_eq!(prep_2160_orig["source_height"], 2160);
    assert_eq!(prep_2160_orig["hls_heights"], json!([2160]));
    assert_eq!(prep_2160_orig["quality_mode"], "original");
    assert_eq!(prep_2160_orig["processing_mode"], "copy");
    let master_2160 = String::from_utf8(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(prep_2160_orig["play_url"].as_str().unwrap())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(master_2160.contains("RESOLUTION=3840x2160"), "master: {master_2160}");
    let _ = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/player/{}", prep_2160_orig["session_id"].as_str().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
}

trait StatusResponseExt {
    fn into_response_compat(self, msg: &'static [u8]) -> axum::response::Response;
}

impl StatusResponseExt for StatusCode {
    fn into_response_compat(self, msg: &'static [u8]) -> axum::response::Response {
        axum::response::Response::builder()
            .status(self)
            .body(Body::from(msg.to_vec()))
            .unwrap()
    }
}
