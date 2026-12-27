//! Mini Apps (`messages.requestWebView`, `messages.requestSimpleWebView`,
//! `messages.requestAppWebView`, `messages.getBotApp`, `messages.sendWebViewData`).

use mono_proto::latest::api::{
    BotApp, DataJson, DataJsonConstructor, InputBotApp, InputBotAppShortNameConstructor, InputPeer,
    InputUser, InputUserConstructor, MessagesBotApp, MessagesGetBotAppRequest,
    MessagesRequestAppWebViewRequest, MessagesRequestSimpleWebViewRequest,
    MessagesRequestWebViewRequest, MessagesSendWebViewDataRequest, True, TrueConstructor, Updates,
    WebViewResult,
};
use mono_proto_messages::peers::{input_peer_from_cached, require_usable_peer};
use mono_proto_runtime::api_invoke;
use mono_proto_types::MtprotoError;

use crate::access::with_client_mut;
use crate::media_download::with_peer_refresh;
use crate::session::call_with_migrate;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebViewLaunchDto {
    pub url: String,
    pub query_id: Option<i64>,
    pub fullsize: bool,
    pub fullscreen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotAppDto {
    pub id: i64,
    pub access_hash: i64,
    pub short_name: String,
    pub title: String,
    pub description: String,
    pub write_allowed: bool,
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

#[allow(clippy::too_many_arguments)]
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

pub fn map_bot_app_result(result: MessagesBotApp) -> Option<BotAppDto> {
    let MessagesBotApp::MessagesBotApp(msg_app) = result;
    let write_allowed = msg_app.inactive.is_none() && msg_app.request_write_access.is_none();
    match *msg_app.app {
        BotApp::BotApp(app) => Some(BotAppDto {
            id: app.id,
            access_hash: app.access_hash,
            short_name: app.short_name,
            title: app.title,
            description: app.description,
            write_allowed,
        }),
        BotApp::BotAppNotModified(_) => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn request_web_view(
    handle: u64,
    peer_id: i64,
    bot_id: i64,
    url: Option<String>,
    start_param: Option<String>,
    theme_params_json: Option<String>,
    from_bot_menu: bool,
    fullscreen: bool,
) -> Result<WebViewLaunchDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, peer_id, |state| {
                let peer = input_peer_from_cached(require_usable_peer(&state.peers, peer_id)?);
                let bot_cached = require_usable_peer(&state.peers, bot_id)?;
                let bot = InputUser::InputUser(InputUserConstructor {
                    user_id: bot_cached.id,
                    access_hash: bot_cached.access_hash,
                });
                let req = build_request_web_view(
                    peer,
                    bot,
                    url.clone(),
                    start_param.clone(),
                    theme_params_json.clone(),
                    "tdesktop",
                    from_bot_menu,
                    fullscreen,
                );
                let resp: WebViewResult =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(map_web_view_result(resp))
            })
        })
    })
}

pub fn request_simple_web_view(
    handle: u64,
    bot_id: i64,
    url: Option<String>,
    start_param: Option<String>,
    theme_params_json: Option<String>,
    from_side_menu: bool,
    fullscreen: bool,
) -> Result<WebViewLaunchDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, bot_id, |state| {
                let bot_cached = require_usable_peer(&state.peers, bot_id)?;
                let bot = InputUser::InputUser(InputUserConstructor {
                    user_id: bot_cached.id,
                    access_hash: bot_cached.access_hash,
                });
                let req = build_request_simple_web_view(
                    bot,
                    url.clone(),
                    start_param.clone(),
                    theme_params_json.clone(),
                    "tdesktop",
                    from_side_menu,
                    fullscreen,
                );
                let resp: WebViewResult =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(map_web_view_result(resp))
            })
        })
    })
}

pub fn request_app_web_view(
    handle: u64,
    peer_id: i64,
    bot_id: i64,
    short_name: String,
    start_param: Option<String>,
    theme_params_json: Option<String>,
    write_allowed: bool,
    fullscreen: bool,
) -> Result<WebViewLaunchDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, peer_id, |state| {
                let peer = input_peer_from_cached(require_usable_peer(&state.peers, peer_id)?);
                let bot_cached = require_usable_peer(&state.peers, bot_id)?;
                let app = InputBotApp::InputBotAppShortName(InputBotAppShortNameConstructor {
                    bot_id: Box::new(InputUser::InputUser(InputUserConstructor {
                        user_id: bot_cached.id,
                        access_hash: bot_cached.access_hash,
                    })),
                    short_name: short_name.clone(),
                });
                let req = build_request_app_web_view(
                    peer,
                    app,
                    start_param.clone(),
                    theme_params_json.clone(),
                    "tdesktop",
                    write_allowed,
                    fullscreen,
                );
                let resp: WebViewResult =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(map_web_view_result(resp))
            })
        })
    })
}

pub fn get_bot_app(
    handle: u64,
    bot_id: i64,
    short_name: String,
) -> Result<Option<BotAppDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, bot_id, |state| {
                let bot_cached = require_usable_peer(&state.peers, bot_id)?;
                let app = InputBotApp::InputBotAppShortName(InputBotAppShortNameConstructor {
                    bot_id: Box::new(InputUser::InputUser(InputUserConstructor {
                        user_id: bot_cached.id,
                        access_hash: bot_cached.access_hash,
                    })),
                    short_name: short_name.clone(),
                });
                let req = MessagesGetBotAppRequest {
                    app: Box::new(app),
                    hash: 0,
                };
                let resp: MessagesBotApp =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(map_bot_app_result(resp))
            })
        })
    })
}

pub fn send_web_view_data(
    handle: u64,
    bot_id: i64,
    random_id: i64,
    button_text: String,
    data: String,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, bot_id, |state| {
                let bot_cached = require_usable_peer(&state.peers, bot_id)?;
                let req = MessagesSendWebViewDataRequest {
                    bot: Box::new(InputUser::InputUser(InputUserConstructor {
                        user_id: bot_cached.id,
                        access_hash: bot_cached.access_hash,
                    })),
                    random_id,
                    button_text: button_text.clone(),
                    data: data.clone(),
                };
                let _resp: Updates =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(())
            })
        })
    })
}

#[cfg(test)]
#[path = "../tests/unit/mini_apps_tests.rs"]
mod tests;
