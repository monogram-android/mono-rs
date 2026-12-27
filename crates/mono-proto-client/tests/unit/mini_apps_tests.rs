use super::*;
use mono_proto::latest::api::{
    InputBotAppShortNameConstructor, InputPeerEmptyConstructor, InputUserConstructor,
    WebViewResultUrlConstructor,
};

#[test]
fn builds_webview_request_flags_and_maps_result() {
    let req = build_request_web_view(
        InputPeer::InputPeerEmpty(InputPeerEmptyConstructor {}),
        InputUser::InputUser(InputUserConstructor {
            user_id: 10,
            access_hash: 20,
        }),
        Some("https://example.app".into()),
        Some("ref".into()),
        Some(build_theme_params_json(
            "#ffffff", "#000000", "#999999", "#2aabee", "#2aabee", "#ffffff", "#f1f1f1",
        )),
        "tdesktop",
        true,
        true,
    );
    let expected = MessagesRequestWebViewRequest::FROM_BOT_MENU_FLAG
        | MessagesRequestWebViewRequest::FULLSCREEN_FLAG
        | MessagesRequestWebViewRequest::URL_FLAG
        | MessagesRequestWebViewRequest::START_PARAM_FLAG
        | MessagesRequestWebViewRequest::THEME_PARAMS_FLAG;
    assert_eq!(req.flags, expected);

    let app_req = build_request_app_web_view(
        InputPeer::InputPeerEmpty(InputPeerEmptyConstructor {}),
        InputBotApp::InputBotAppShortName(InputBotAppShortNameConstructor {
            bot_id: Box::new(InputUser::InputUser(InputUserConstructor {
                user_id: 10,
                access_hash: 20,
            })),
            short_name: "demo".into(),
        }),
        None,
        None,
        "tdesktop",
        true,
        false,
    );
    assert_eq!(
        app_req.flags,
        MessagesRequestAppWebViewRequest::WRITE_ALLOWED_FLAG
    );

    let mapped = map_web_view_result(WebViewResult::WebViewResultUrl(
        WebViewResultUrlConstructor {
            flags: 0,
            fullsize: None,
            fullscreen: None,
            same_origin: None,
            query_id: Some(77),
            url: "https://example.app/#tgWebAppData=x".into(),
        },
    ));
    assert_eq!(mapped.query_id, Some(77));
    assert!(mapped.url.starts_with("https://example.app/"));
}
