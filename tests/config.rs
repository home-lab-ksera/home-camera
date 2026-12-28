use std::collections::HashMap;

use home_camera::config::AppConfig;

fn config(changes: &[(&str, Option<&str>)]) -> Result<AppConfig, home_camera::error::AppError> {
    let mut vars = HashMap::from([
        (
            "RTSP_URL".to_string(),
            "rtsp://camera.local/live".to_string(),
        ),
        (
            "API_HUB_URL".to_string(),
            "http://api-hub.sandbox.svc:3000".to_string(),
        ),
    ]);
    for (key, value) in changes {
        match value {
            Some(value) => vars.insert(key.to_string(), value.to_string()),
            None => vars.remove(*key),
        };
    }
    AppConfig::from_map(&vars)
}

/// 起動時に止めるべき設定。どれかが通ると、録画や送信が実行時に壊れる。
#[test]
fn invalid_settings_are_rejected() {
    for (key, value) in [
        ("RTSP_URL", None),
        ("API_HUB_URL", None),
        ("API_HUB_URL", Some("")),
        ("API_HUB_URL", Some("   ")),
        ("API_HUB_URL", Some("file:///tmp/api")),
        ("API_HUB_URL", Some("ftp://api-hub/path")),
        ("API_HUB_URL", Some("http://")),
        ("API_HUB_URL", Some("http://api-hub?key=x")),
        ("API_HUB_URL", Some("http://api-hub#fragment")),
        ("FFMPEG_VIDEO_CODEC", Some("   ")),
        ("FFMPEG_AUDIO_CODEC", Some("   ")),
        ("FFMPEG_AUDIO_BITRATE", Some("   ")),
        ("FFMPEG_CRF", Some("52")),
    ] {
        assert!(config(&[(key, value)]).is_err(), "{key}={value:?}");
    }
    for crf in ["0", "51"] {
        let parsed = config(&[("FFMPEG_CRF", Some(crf))]).unwrap();
        assert_eq!(parsed.ffmpeg_crf.to_string(), crf);
    }
}
