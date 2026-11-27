//! The Cloudflare service validates the same upload shape the app sends.
//! services/telemetry/test/fixtures/upload-event-full.json is read by both
//! this test and the Worker's tests, so either side changing alone fails.
use limen_app::telemetry::UploadEvent;

#[test]
fn service_fixture_is_exactly_an_app_upload_event() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../services/telemetry/test/fixtures/upload-event-full.json"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let event: UploadEvent = serde_json::from_str(&text).unwrap();
    let original: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(serde_json::to_value(&event).unwrap(), original);
    assert!(event.compiler.is_some() && event.compiler_policy.is_some());
    assert!(event.performance.game_frame_times.is_some());
}
