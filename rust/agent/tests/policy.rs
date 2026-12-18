use deck_agent::platform::{dispatch, status};
use serde_json::json;

#[test]
fn no_implicit_permissions_or_effects() {
    let empty = json!({});
    let caps = status(&empty);
    for field in ["volume", "playback", "muted", "active_app", "obs"] {
        assert!(caps[field].is_null());
    }
    for value in [
        json!({"type":"volume_set","volume":10}),
        json!({"type":"app_launch","app_id":"missing"}),
        json!({"type":"obs_scene","scene":"unlisted"}),
        json!({"type":"obs_hotkey","id":"x"}),
        json!({"type":"combo","keys":["ctrl","c"]}),
        json!({"type":"test_echo","extra":true}),
    ] {
        assert_eq!(dispatch(&empty, &value), Err((403, "not_allowed")));
    }
    let policy = json!({"apps":{"editor":{"path":"relative.exe","label":"Editor"}},"audio":true});
    assert_eq!(
        dispatch(
            &policy,
            &json!({"type":"app_launch","app_id":"editor","args":["unsafe"]})
        ),
        Err((403, "not_allowed"))
    );
    assert_eq!(
        dispatch(&policy, &json!({"type":"volume_set","volume":101})),
        Err((400, "invalid_action"))
    );
    assert_eq!(
        dispatch(&policy, &json!({"type":"volume_set","volume":false})),
        Err((400, "invalid_action"))
    );
}
