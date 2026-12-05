use super::*;

#[test]
fn jsonc_takeover_preserves_unrelated_bytes() {
    let jsonc = r#"{
            // comment line
            "$schema": "https://aka.ms/winget-settings.schema.json",
            /* block comment */
            "network": {
                "downloader": "do"
            }
        }"#;
    let jsonc = format!("\u{feff}{}", jsonc.replace('\n', "\r\n"));
    let tmp = std::env::temp_dir().join(format!("dev_accel_wg_{}.json", std::process::id()));
    std::fs::write(&tmp, &jsonc).unwrap();

    assert_eq!(get_winget_downloader(&tmp).unwrap().as_deref(), Some("do"));

    let entry = apply_winget_wininet(&tmp).unwrap();
    assert_eq!(entry.original_value.as_deref(), Some("do"));
    assert_eq!(
        get_winget_downloader(&tmp).unwrap().as_deref(),
        Some("wininet")
    );

    assert!(restore_winget_downloader(&tmp, &entry).unwrap());
    assert_eq!(get_winget_downloader(&tmp).unwrap().as_deref(), Some("do"));

    assert_eq!(std::fs::read_to_string(&tmp).unwrap(), jsonc);
    let _ = std::fs::remove_file(&tmp);
}
