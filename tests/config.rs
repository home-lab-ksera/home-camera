use std::collections::HashMap;

use home_camera::config::AppConfig;

fn base_env() -> HashMap<String, String> {
    HashMap::from([
        (
            "RTSP_URL".to_string(),
            "rtsp://camera.local/live".to_string(),
        ),
        (
            "API_HUB_BASE_URL".to_string(),
            "http://api-hub.sandbox.svc:3000".to_string(),
        ),
    ])
}

#[test]
fn missing_required_fields_fail() {
    let required = ["RTSP_URL", "API_HUB_BASE_URL"];

    for key in required {
        let mut vars = base_env();
        vars.remove(key);
        assert!(
            AppConfig::from_map(&vars).is_err(),
            "{key} should be required"
        );
    }
}

#[test]
fn empty_new_ffmpeg_settings_are_rejected() {
    for key in [
        "FFMPEG_VIDEO_CODEC",
        "FFMPEG_AUDIO_CODEC",
        "FFMPEG_AUDIO_BITRATE",
    ] {
        let mut vars = base_env();
        vars.insert(key.to_string(), "   ".to_string());
        assert!(AppConfig::from_map(&vars).is_err(), "{key} should fail");
    }
}

#[test]
fn invalid_api_hub_urls_are_rejected() {
    for url in [
        "",
        "   ",
        "file:///tmp/api",
        "http://",
        "http://api-hub?key=x",
        "http://api-hub#fragment",
    ] {
        let mut vars = base_env();
        vars.insert("API_HUB_BASE_URL".to_string(), url.to_string());
        assert!(AppConfig::from_map(&vars).is_err(), "{url} should fail");
    }
}

#[test]
fn ffmpeg_crf_accepts_0_to_51() {
    for (crf, ok) in [("0", true), ("51", true), ("52", false)] {
        let mut vars = base_env();
        vars.insert("FFMPEG_CRF".to_string(), crf.to_string());
        let result = AppConfig::from_map(&vars);
        assert_eq!(result.is_ok(), ok, "{crf}");
        if ok {
            assert_eq!(result.unwrap().ffmpeg_crf.to_string(), crf);
        }
    }
}
