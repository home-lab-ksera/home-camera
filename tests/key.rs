use home_camera::key::sanitize_camera_id;

#[test]
fn camera_id_is_s3_key_safe() {
    for input in [
        "",
        "   ",
        "camera",
        "cam/era",
        "../../etc/passwd",
        "日本語カメラ",
        "a b\tc",
        "CAM_01-2",
        "01234567890123456789012345678901",
        "a/b\\c:d*e?f\"g<h>i|j",
    ] {
        let out = sanitize_camera_id(input);
        assert!(!out.is_empty(), "input: {input:?}");
        assert!(!out.contains('/'), "input: {input:?}, out: {out:?}");
        assert!(
            out.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "input: {input:?}, out: {out:?}"
        );
    }
    assert_eq!(sanitize_camera_id("  "), "camera");
    assert_eq!(sanitize_camera_id("cam/era"), "cam_era");
    assert_eq!(sanitize_camera_id("CAM_01-2"), "CAM_01-2");
    assert_eq!(sanitize_camera_id(" a-b_c "), "a-b_c");
}
