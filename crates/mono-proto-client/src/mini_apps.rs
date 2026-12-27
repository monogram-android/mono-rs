//! Mini Apps (`messages.requestWebView`, `messages.requestSimpleWebView`,
//! `messages.requestAppWebView`, `messages.getBotApp`, `messages.sendWebViewData`).

use mono_proto::latest::api::{
    DataJson, DataJsonConstructor, InputBotApp, InputPeer, InputUser,
    MessagesRequestAppWebViewRequest, MessagesRequestSimpleWebViewRequest,
    MessagesRequestWebViewRequest, True, TrueConstructor, WebViewResult,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebViewLaunchDto {
    pub url: String,
    pub query_id: Option<i64>,
    pub fullsize: bool,
    pub fullscreen: bool,
}

pub fn build_theme_params_json(
    bg_color: &str,
    text_color: &str,
    hint_color: &str,
    link_color: &str,
    button_color: &str,
    button_text_color: &str,
    secondary_bg_color: &str,
) -> String {
    format!(
        "{{\"bg_color\":\"{bg_color}\",\"text_color\":\"{text_color}\",\"hint_color\":\"{hint_color}\",\"link_color\":\"{link_color}\",\"button_color\":\"{button_color}\",\"button_text_color\":\"{button_text_color}\",\"secondary_bg_color\":\"{secondary_bg_color}\"}}"
    )
}

pub fn build_request_web_view(
    peer: InputPeer,
    bot: InputUser,
    url: Option<String>,
    start_param: Option<String>,
    theme_params_json: Option<String>,
    platform: &str,
    from_bot_menu: bool,
    fullscreen: bool,
) -> MessagesRequestWebViewRequest {
    let mut flags = 0;
    if from_bot_menu {
        flags |= MessagesRequestWebViewRequest::FROM_BOT_MENU_FLAG;
    }
    if fullscreen {
        flags |= MessagesRequestWebViewRequest::FULLSCREEN_FLAG;
    }
    if url.is_some() {
        flags |= MessagesRequestWebViewRequest::URL_FLAG;
    }
    if start_param.is_some() {
        flags |= MessagesRequestWebViewRequest::START_PARAM_FLAG;
    }
    if theme_params_json.is_some() {
        flags |= MessagesRequestWebViewRequest::THEME_PARAMS_FLAG;
    }
    MessagesRequestWebViewRequest {
        flags,
        from_bot_menu: from_bot_menu.then(|| Box::new(True::True(TrueConstructor {}))),
        silent: None,
        compact: None,
        fullscreen: fullscreen.then(|| Box::new(True::True(TrueConstructor {}))),
        peer: Box::new(peer),
        bot: Box::new(bot),
        url,
        start_param,
        theme_params: theme_params_json
            .map(|data| Box::new(DataJson::DataJson(DataJsonConstructor { data }))),
        platform: platform.to_owned(),
        reply_to: None,
        send_as: None,
    }
}

pub fn build_request_simple_web_view(
    bot: InputUser,
    url: Option<String>,
    start_param: Option<String>,
    theme_params_json: Option<String>,
    platform: &str,
    from_side_menu: bool,
    fullscreen: bool,
) -> MessagesRequestSimpleWebViewRequest {
    let mut flags = 0;
    if from_side_menu {
        flags |= MessagesRequestSimpleWebViewRequest::FROM_SIDE_MENU_FLAG;
    }
    if fullscreen {
        flags |= MessagesRequestSimpleWebViewRequest::FULLSCREEN_FLAG;
    }
    if url.is_some() {
        flags |= MessagesRequestSimpleWebViewRequest::URL_FLAG;
    }
    if start_param.is_some() {
        flags |= MessagesRequestSimpleWebViewRequest::START_PARAM_FLAG;
    }
    if theme_params_json.is_some() {
        flags |= MessagesRequestSimpleWebViewRequest::THEME_PARAMS_FLAG;
    }
    MessagesRequestSimpleWebViewRequest {
        flags,
        from_switch_webview: None,
        from_side_menu: from_side_menu.then(|| Box::new(True::True(TrueConstructor {}))),
        compact: None,
        fullscreen: fullscreen.then(|| Box::new(True::True(TrueConstructor {}))),
        bot: Box::new(bot),
        url,
        start_param,
        theme_params: theme_params_json
            .map(|data| Box::new(DataJson::DataJson(DataJsonConstructor { data }))),
        platform: platform.to_owned(),
    }
}

pub fn build_request_app_web_view(
    peer: InputPeer,
    app: InputBotApp,
    start_param: Option<String>,
    theme_params_json: Option<String>,
    platform: &str,
    write_allowed: bool,
    fullscreen: bool,
) -> MessagesRequestAppWebViewRequest {
    let mut flags = 0;
    if write_allowed {
        flags |= MessagesRequestAppWebViewRequest::WRITE_ALLOWED_FLAG;
    }
    if fullscreen {
        flags |= MessagesRequestAppWebViewRequest::FULLSCREEN_FLAG;
    }
    if start_param.is_some() {
        flags |= MessagesRequestAppWebViewRequest::START_PARAM_FLAG;
    }
    if theme_params_json.is_some() {
        flags |= MessagesRequestAppWebViewRequest::THEME_PARAMS_FLAG;
    }
    MessagesRequestAppWebViewRequest {
        flags,
        write_allowed: write_allowed.then(|| Box::new(True::True(TrueConstructor {}))),
        compact: None,
        fullscreen: fullscreen.then(|| Box::new(True::True(TrueConstructor {}))),
        peer: Box::new(peer),
        app: Box::new(app),
        start_param,
        theme_params: theme_params_json
            .map(|data| Box::new(DataJson::DataJson(DataJsonConstructor { data }))),
        platform: platform.to_owned(),
    }
}

pub fn map_web_view_result(result: WebViewResult) -> WebViewLaunchDto {
    let WebViewResult::WebViewResultUrl(r) = result;
    WebViewLaunchDto {
        url: r.url,
        query_id: r.query_id,
        fullsize: r.fullsize.is_some(),
        fullscreen: r.fullscreen.is_some(),
    }
}

#[cfg(test)]
mod tests {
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
}
