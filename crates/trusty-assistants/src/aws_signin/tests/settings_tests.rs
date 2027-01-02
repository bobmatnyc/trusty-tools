//! The `[aws_signin]` section and its two owner settings (Db3).

use crate::aws_signin::SignInError;
use crate::aws_signin::settings::{DEFAULT_SESSION_HOURS, SelfStart, load_from_home, parse};

const MINIMAL: &str = "[aws_signin]\nconfig_file = \"/isolated/aws/config\"\n\
    credentials_file = \"/isolated/keys/credentials\"\nprofile = \"assistants\"\n";

#[test]
fn the_defaults_are_seven_days_and_start_device_code() {
    let settings = parse(MINIMAL).expect("parses").expect("configured");
    assert_eq!(settings.session_hours, DEFAULT_SESSION_HOURS);
    assert_eq!(DEFAULT_SESSION_HOURS, 7 * 24);
    assert_eq!(settings.self_start, SelfStart::StartDeviceCode);
    assert_eq!(
        settings.credentials_path(),
        std::path::PathBuf::from("/isolated/keys/credentials")
    );
    for (text, mode) in [
        ("off", SelfStart::Off),
        ("notify", SelfStart::Notify),
        ("start-device-code", SelfStart::StartDeviceCode),
    ] {
        let toml = format!("{MINIMAL}self_start = \"{text}\"\nsession_hours = 720\n");
        let settings = parse(&toml).expect("parses").expect("configured");
        assert_eq!((settings.self_start, settings.session_hours), (mode, 720));
    }
}

#[test]
fn an_out_of_range_setting_is_refused() {
    let cases = [
        MINIMAL.replace("/isolated/aws/config", "relative/config"),
        MINIMAL.replace("\"assistants\"", "\"default\""),
        // No default credentials file: an old key file beside the config is
        // never read unless it is named.
        MINIMAL.replace("credentials_file = \"/isolated/keys/credentials\"\n", ""),
        format!("{MINIMAL}session_hours = 0\n"),
        format!("{MINIMAL}session_hours = 2161\n"),
        format!("{MINIMAL}self_start = \"always\"\n"),
        format!("{MINIMAL}unknown_key = 1\n"),
    ];
    for text in cases {
        let result = parse(&text);
        assert!(
            matches!(result, Err(SignInError::Settings(_))),
            "{text}: {result:?}"
        );
    }
}

#[test]
fn a_missing_config_file_is_not_configured() {
    let home = tempfile::tempdir().expect("tempdir");
    assert_eq!(load_from_home(home.path()).expect("no file"), None);

    let dir = crate::assistants::app_dir(home.path());
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("config.toml"), "[okg]\n").expect("config");
    assert_eq!(load_from_home(home.path()).expect("no section"), None);

    std::fs::write(dir.join("config.toml"), MINIMAL).expect("config");
    assert!(load_from_home(home.path()).expect("section").is_some());
}
