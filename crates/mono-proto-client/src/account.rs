//! Account settings RPCs: two-step verification, account deletion and TTL,
//! phone-number change, session termination, sign-up, themes, per-chat
//! theme/wallpaper and history import.
//! https://core.telegram.org/api/srp
//! https://core.telegram.org/method/account.updatePasswordSettings
//! https://core.telegram.org/method/account.deleteAccount
//! https://core.telegram.org/method/account.changePhone
//! https://core.telegram.org/method/auth.resetAuthorizations
//! https://core.telegram.org/method/auth.signUp
//! https://core.telegram.org/api/themes
//! https://core.telegram.org/api/import

pub use crate::feature_rpc::account::{
    get_notify_settings, report_not_spam, report_read_metrics, report_sim_bind_diagnostics,
    update_notify_settings,
};

use std::io::Read;

use mono_proto::latest::api::{
    AccountChangePhoneRequest, AccountChatThemes, AccountCreateThemeRequest, AccountDaysTtl,
    AccountDaysTtlConstructor, AccountDeleteAccountRequest, AccountGetAccountTtlRequest,
    AccountGetChatThemesRequest, AccountGetPasswordRequest, AccountGetPasswordSettingsRequest,
    AccountGetThemesRequest, AccountInstallThemeRequest, AccountPassword,
    AccountPasswordInputSettings, AccountPasswordInputSettingsConstructor, AccountPasswordSettings,
    AccountSaveThemeRequest, AccountSendChangePhoneCodeRequest, AccountSetAccountTtlRequest,
    AccountThemes, AccountUpdatePasswordSettingsRequest, AuthAuthorization,
    AuthResetAuthorizationsRequest, AuthSentCode, AuthSignUpRequest, BaseTheme,
    BaseThemeDayConstructor, BaseThemeNightConstructor, Bool, BoolFalseConstructor,
    BoolTrueConstructor, ChatTheme, CodeSettings, CodeSettingsConstructor, InputChatTheme,
    InputChatThemeConstructor, InputChatThemeEmptyConstructor, InputChatThemeUniqueGiftConstructor,
    InputCheckPasswordEmptyConstructor, InputCheckPasswordSrp, InputFile, InputFileBigConstructor,
    InputFileConstructor, InputTheme, InputThemeConstructor, InputThemeSettings,
    InputThemeSettingsConstructor, InputWallPaper, InputWallPaperConstructor,
    MessagesCheckHistoryImportPeerRequest, MessagesCheckHistoryImportRequest,
    MessagesHistoryImport, MessagesHistoryImportParsed, MessagesInitHistoryImportRequest,
    MessagesSetChatThemeRequest, MessagesSetChatWallPaperRequest,
    MessagesStartHistoryImportRequest, PasswordKdfAlgo, StarGift, Theme, True, TrueConstructor,
    Updates, UploadSaveBigFilePartRequest, UploadSaveFilePartRequest, User, Vector,
    VectorConstructor,
};
use mono_proto_runtime::api_invoke::invoke_api;
use mono_proto_types::peers::{input_peer_from_cached, require_usable_peer, vector_boxed_items};

use crate::access::with_client_mut;
use crate::auth::complete_sign_in;
use crate::media_download::with_peer_refresh;
use crate::session::call_with_migrate;
use crate::state::ClientState;
use mono_proto_types::auth::{AuthCodeSent, AuthSignedIn};

use crate::MtprotoError;

#[derive(Clone, Debug)]
pub struct TwoStepStateDto {
    pub has_password: bool,
    pub hint: Option<String>,
    pub has_recovery: bool,
    pub email_unconfirmed_pattern: Option<String>,
    pub login_email_pattern: Option<String>,
    pub pending_reset_date: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct ThemeDto {
    pub id: i64,
    pub access_hash: i64,
    pub slug: String,
    pub title: String,
    pub emoticon: Option<String>,
    pub installs_count: Option<i32>,
    pub creator: bool,
    pub is_default: bool,
    pub for_chat: bool,
    pub accent_color: Option<i32>,
    pub dark: bool,
}

/// One entry of the server chat-theme catalog: either an emoticon theme or
/// a unique-gift theme (identified by the gift slug).
#[derive(Clone, Debug)]
pub struct ChatThemeDto {
    pub emoticon: Option<String>,
    pub gift_slug: Option<String>,
    pub gift_title: Option<String>,
}

/// Theme document format for the calling platform (`android`, `ios`,
/// `tdesktop`, `macos`); the server keys theme files by it.
fn theme_format(format: &str) -> Result<String, MtprotoError> {
    let format = format.trim();
    if format.is_empty() || format.len() > 32 || !format.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(MtprotoError::Message("invalid theme format".into()));
    }
    Ok(format.to_ascii_lowercase())
}

fn bool_result(result: Bool, what: &str) -> Result<(), MtprotoError> {
    match result {
        Bool::BoolTrue(_) => Ok(()),
        _ => Err(MtprotoError::Message(format!("{what} failed"))),
    }
}

fn get_password(
    state: &mut ClientState,
) -> Result<mono_proto::latest::api::AccountPasswordConstructor, MtprotoError> {
    let pwd: AccountPassword = invoke_api(
        &mut state.snapshot,
        state.api_id,
        AccountGetPasswordRequest {},
    )?;
    let AccountPassword::AccountPassword(pwd) = pwd;
    Ok(pwd)
}

/// SRP proof for the current cloud password, or the empty proof when the
/// account has none. `current` must be present exactly when a password exists.
fn current_proof(
    pwd: &mono_proto::latest::api::AccountPasswordConstructor,
    current: Option<&str>,
) -> Result<InputCheckPasswordSrp, MtprotoError> {
    if pwd.has_password.is_none() {
        return Ok(InputCheckPasswordSrp::InputCheckPasswordEmpty(
            InputCheckPasswordEmptyConstructor {},
        ));
    }
    let password = current
        .filter(|value| !value.is_empty())
        .ok_or_else(|| MtprotoError::Message("current password required".into()))?;
    let algo = pwd
        .current_algo
        .as_deref()
        .ok_or_else(|| MtprotoError::Message("no current password algo".into()))?;
    let PasswordKdfAlgo::PasswordKdfAlgoSha256sha256pbkdf2hmacsha512iter100000Sha256ModPow(algo) =
        algo
    else {
        return Err(MtprotoError::Message(
            "unsupported password KDF (client outdated?)".into(),
        ));
    };
    let srp_b = pwd
        .srp_b
        .as_deref()
        .ok_or_else(|| MtprotoError::Message("missing srp_B".into()))?;
    let srp_id = pwd
        .srp_id
        .ok_or_else(|| MtprotoError::Message("missing srp_id".into()))?;
    mono_proto_runtime::srp::input_check_password(password, algo, srp_b, srp_id)
        .map_err(MtprotoError::Message)
}

pub fn get_two_step_state(handle: u64) -> Result<TwoStepStateDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let pwd = get_password(state)?;
            Ok(TwoStepStateDto {
                has_password: pwd.has_password.is_some(),
                hint: pwd.hint,
                has_recovery: pwd.has_recovery.is_some(),
                email_unconfirmed_pattern: pwd.email_unconfirmed_pattern,
                login_email_pattern: pwd.login_email_pattern,
                pending_reset_date: pwd.pending_reset_date,
            })
        })
    })
}

/// Recovery email currently stored server-side; needs the current password.
pub fn get_two_step_email(
    handle: u64,
    current_password: String,
) -> Result<Option<String>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let pwd = get_password(state)?;
            let proof = current_proof(&pwd, Some(&current_password))?;
            let settings: AccountPasswordSettings = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountGetPasswordSettingsRequest {
                    password: Box::new(proof),
                },
            )?;
            let AccountPasswordSettings::AccountPasswordSettings(settings) = settings;
            Ok(settings.email)
        })
    })
}

/// New-password KDF with client entropy appended to the server salt, plus
/// the password hash under that salt. The server salt alone must not decide
/// the stored verifier.
fn salted_new_password(
    new_algo: &PasswordKdfAlgo,
    password: &str,
    entropy: &[u8; 32],
) -> Result<(PasswordKdfAlgo, Vec<u8>), MtprotoError> {
    let PasswordKdfAlgo::PasswordKdfAlgoSha256sha256pbkdf2hmacsha512iter100000Sha256ModPow(
        algo_ctor,
    ) = new_algo
    else {
        return Err(MtprotoError::Message(
            "unsupported new password KDF (client outdated?)".into(),
        ));
    };
    let mut algo_ctor = algo_ctor.clone();
    algo_ctor.salt1.extend_from_slice(entropy);
    let hash = mono_proto_runtime::srp::new_password_hash(password, &algo_ctor)
        .map_err(MtprotoError::Message)?;
    Ok((
        PasswordKdfAlgo::PasswordKdfAlgoSha256sha256pbkdf2hmacsha512iter100000Sha256ModPow(
            algo_ctor,
        ),
        hash,
    ))
}

/// Set, change or remove the cloud password and/or recovery email.
/// `new_password`: `Some(non-empty)` sets/changes, `Some("")` removes,
/// `None` keeps the password and only updates the recovery email.
pub fn update_two_step(
    handle: u64,
    current_password: Option<String>,
    new_password: Option<String>,
    hint: String,
    email: Option<String>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let pwd = get_password(state)?;
            let proof = current_proof(&pwd, current_password.as_deref())?;
            let mut flags = 0_u32;
            let mut new_algo = None;
            let mut new_password_hash = None;
            let mut new_hint = None;
            match new_password.as_deref() {
                Some("") => {
                    flags |= AccountPasswordInputSettingsConstructor::NEW_ALGO_FLAG;
                    new_algo = Some(Box::new(PasswordKdfAlgo::PasswordKdfAlgoUnknown(
                        mono_proto::latest::api::PasswordKdfAlgoUnknownConstructor {},
                    )));
                    new_password_hash = Some(Vec::new());
                    new_hint = Some(String::new());
                }
                Some(password) => {
                    let mut entropy = [0_u8; 32];
                    mono_proto_crypto::fill_random(&mut entropy)
                        .map_err(|error| MtprotoError::Message(error.to_string()))?;
                    let (algo, hash) =
                        salted_new_password(pwd.new_algo.as_ref(), password, &entropy)?;
                    flags |= AccountPasswordInputSettingsConstructor::NEW_ALGO_FLAG;
                    new_algo = Some(Box::new(algo));
                    new_password_hash = Some(hash);
                    new_hint = Some(hint.clone());
                }
                None => {}
            }
            if email.is_some() {
                flags |= AccountPasswordInputSettingsConstructor::EMAIL_FLAG;
            }
            let result: Bool = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountUpdatePasswordSettingsRequest {
                    password: Box::new(proof),
                    new_settings: Box::new(
                        AccountPasswordInputSettings::AccountPasswordInputSettings(
                            AccountPasswordInputSettingsConstructor {
                                flags,
                                new_algo,
                                new_password_hash,
                                hint: new_hint,
                                email: email.clone(),
                                new_secure_settings: None,
                            },
                        ),
                    ),
                },
            )?;
            bool_result(result, "two-step update")
        })
    })
}

pub fn delete_account(
    handle: u64,
    reason: String,
    password: Option<String>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let pwd = get_password(state)?;
            let (flags, proof) = if pwd.has_password.is_some() {
                (
                    AccountDeleteAccountRequest::PASSWORD_FLAG,
                    Some(Box::new(current_proof(&pwd, password.as_deref())?)),
                )
            } else {
                (0, None)
            };
            let result: Bool = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountDeleteAccountRequest {
                    flags,
                    reason: reason.clone(),
                    password: proof,
                },
            )?;
            bool_result(result, "account deletion")
        })
    })
}

pub fn get_account_ttl_days(handle: u64) -> Result<i32, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let ttl: AccountDaysTtl = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountGetAccountTtlRequest {},
            )?;
            let AccountDaysTtl::AccountDaysTtl(ttl) = ttl;
            Ok(ttl.days)
        })
    })
}

pub fn set_account_ttl_days(handle: u64, days: i32) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let result: Bool = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountSetAccountTtlRequest {
                    ttl: Box::new(AccountDaysTtl::AccountDaysTtl(AccountDaysTtlConstructor {
                        days,
                    })),
                },
            )?;
            bool_result(result, "account TTL update")
        })
    })
}

fn code_settings() -> Box<CodeSettings> {
    Box::new(CodeSettings::CodeSettings(CodeSettingsConstructor {
        flags: CodeSettingsConstructor::ALLOW_APP_HASH_FLAG,
        allow_flashcall: None,
        current_number: None,
        allow_app_hash: Some(Box::new(True::True(TrueConstructor {}))),
        allow_missed_call: None,
        allow_firebase: None,
        unknown_number: None,
        logout_tokens: None,
        token: None,
        app_sandbox: None,
    }))
}

pub fn send_change_phone_code(handle: u64, phone: String) -> Result<AuthCodeSent, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let sent: AuthSentCode = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountSendChangePhoneCodeRequest {
                    phone_number: phone.clone(),
                    settings: code_settings(),
                },
            )?;
            mono_proto_runtime::auth_rpc::sent_code_to_dto(phone.clone(), sent)
        })
    })
}

pub fn change_phone(
    handle: u64,
    phone: String,
    phone_code_hash: String,
    phone_code: String,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let user: User = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountChangePhoneRequest {
                    phone_number: phone.clone(),
                    phone_code_hash: phone_code_hash.clone(),
                    phone_code: phone_code.clone(),
                },
            )?;
            match user {
                User::User(_) => Ok(()),
                User::UserEmpty(_) => Err(MtprotoError::Message(
                    "FAILED: account.changePhone returned userEmpty".into(),
                )),
            }
        })
    })
}

/// Terminate every other session (`auth.resetAuthorizations`).
pub fn terminate_other_sessions(handle: u64) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let result: Bool = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AuthResetAuthorizationsRequest {},
            )?;
            bool_result(result, "session termination")
        })
    })
}

/// Finish registration for a phone number that has no account yet. The code
/// was already verified by `auth.signIn`, which answered
/// `auth.authorizationSignUpRequired`.
pub fn sign_up(
    handle: u64,
    phone: String,
    phone_code_hash: String,
    first_name: String,
    last_name: String,
) -> Result<AuthSignedIn, MtprotoError> {
    let signed = with_client_mut(handle, |state| {
        let signed = call_with_migrate(state, |state| {
            let auth: AuthAuthorization = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AuthSignUpRequest {
                    flags: 0,
                    no_joined_notifications: None,
                    phone_number: phone.clone(),
                    phone_code_hash: phone_code_hash.clone(),
                    first_name: first_name.clone(),
                    last_name: last_name.clone(),
                },
            )?;
            mono_proto_runtime::auth_rpc::authorization_to_signed(auth, state.snapshot.dc_id)
        })?;
        complete_sign_in(state, signed.user_id)?;
        Ok(signed)
    })?;
    crate::session::drop_updates_transport(handle);
    Ok(signed)
}

fn map_theme(theme: &Theme) -> Option<ThemeDto> {
    let Theme::Theme(theme) = theme;
    let settings = theme
        .settings
        .as_deref()
        .and_then(|settings| vector_boxed_items(settings).next());
    let (accent_color, dark) = match settings {
        Some(mono_proto::latest::api::ThemeSettings::ThemeSettings(settings)) => (
            Some(settings.accent_color),
            matches!(
                settings.base_theme.as_ref(),
                BaseTheme::BaseThemeNight(_) | BaseTheme::BaseThemeTinted(_)
            ),
        ),
        None => (None, false),
    };
    Some(ThemeDto {
        id: theme.id,
        access_hash: theme.access_hash,
        slug: theme.slug.clone(),
        title: theme.title.clone(),
        emoticon: theme.emoticon.clone(),
        installs_count: theme.installs_count,
        creator: theme.creator.is_some(),
        is_default: theme.default.is_some(),
        for_chat: theme.for_chat.is_some(),
        accent_color,
        dark,
    })
}

pub fn get_themes(handle: u64, format: String) -> Result<Vec<ThemeDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let result: AccountThemes = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountGetThemesRequest {
                    format: theme_format(&format)?,
                    hash: 0,
                },
            )?;
            match result {
                AccountThemes::AccountThemes(themes) => Ok(vector_boxed_items(&themes.themes)
                    .filter_map(map_theme)
                    .collect()),
                AccountThemes::AccountThemesNotModified(_) => Err(MtprotoError::Message(
                    "FAILED: account.getThemes returned themesNotModified for hash 0".into(),
                )),
            }
        })
    })
}

fn input_theme(id: i64, access_hash: i64) -> Box<InputTheme> {
    Box::new(InputTheme::InputTheme(InputThemeConstructor {
        id,
        access_hash,
    }))
}

pub fn install_theme(
    handle: u64,
    id: i64,
    access_hash: i64,
    dark: bool,
    format: String,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let mut flags =
                AccountInstallThemeRequest::THEME_FLAG | AccountInstallThemeRequest::FORMAT_FLAG;
            if dark {
                flags |= AccountInstallThemeRequest::DARK_FLAG;
            }
            let result: Bool = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountInstallThemeRequest {
                    flags,
                    dark: dark.then(|| Box::new(True::True(TrueConstructor {}))),
                    theme: Some(input_theme(id, access_hash)),
                    format: Some(theme_format(&format)?),
                    base_theme: None,
                },
            )?;
            bool_result(result, "theme install")
        })
    })
}

pub fn save_theme(
    handle: u64,
    id: i64,
    access_hash: i64,
    unsave: bool,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let result: Bool = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountSaveThemeRequest {
                    theme: input_theme(id, access_hash),
                    unsave: Box::new(if unsave {
                        Bool::BoolTrue(BoolTrueConstructor {})
                    } else {
                        Bool::BoolFalse(BoolFalseConstructor {})
                    }),
                },
            )?;
            bool_result(result, "theme save")
        })
    })
}

/// Create a server theme from editor values (accent colour + light/dark base)
/// and install it. No `.attheme` document is uploaded.
pub fn create_theme(
    handle: u64,
    title: String,
    slug: String,
    accent_color: i32,
    dark: bool,
) -> Result<ThemeDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let base_theme = if dark {
                BaseTheme::BaseThemeNight(BaseThemeNightConstructor {})
            } else {
                BaseTheme::BaseThemeDay(BaseThemeDayConstructor {})
            };
            let settings = InputThemeSettings::InputThemeSettings(InputThemeSettingsConstructor {
                flags: 0,
                message_colors_animated: None,
                base_theme: Box::new(base_theme),
                accent_color,
                outbox_accent_color: None,
                message_colors: None,
                wallpaper: None,
                wallpaper_settings: None,
            });
            let theme: Theme = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountCreateThemeRequest {
                    flags: AccountCreateThemeRequest::SETTINGS_FLAG,
                    slug: slug.clone(),
                    title: title.clone(),
                    document: None,
                    settings: Some(Box::new(Vector::Vector(VectorConstructor {
                        field_0: 1,
                        field_1: vec![Box::new(settings)],
                    }))),
                },
            )?;
            map_theme(&theme)
                .ok_or_else(|| MtprotoError::Message("unexpected theme constructor".into()))
        })
    })
}

/// Server chat-theme catalog (`account.getChatThemes`): emoticon themes and
/// unique-gift themes, neither dropped.
pub fn get_chat_themes(handle: u64) -> Result<Vec<ChatThemeDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let result: AccountChatThemes = invoke_api(
                &mut state.snapshot,
                state.api_id,
                AccountGetChatThemesRequest { hash: 0 },
            )?;
            match result {
                AccountChatThemes::AccountChatThemes(themes) => {
                    Ok(vector_boxed_items(&themes.themes)
                        .map(|theme| match theme {
                            ChatTheme::ChatTheme(theme) => ChatThemeDto {
                                emoticon: Some(theme.emoticon.clone()),
                                gift_slug: None,
                                gift_title: None,
                            },
                            ChatTheme::ChatThemeUniqueGift(theme) => {
                                let (slug, title) = match theme.gift.as_ref() {
                                    StarGift::StarGiftUnique(gift) => {
                                        (Some(gift.slug.clone()), Some(gift.title.clone()))
                                    }
                                    _ => (None, None),
                                };
                                ChatThemeDto {
                                    emoticon: None,
                                    gift_slug: slug,
                                    gift_title: title,
                                }
                            }
                        })
                        .collect())
                }
                AccountChatThemes::AccountChatThemesNotModified(_) => Err(MtprotoError::Message(
                    "FAILED: account.getChatThemes returned chatThemesNotModified for hash 0"
                        .into(),
                )),
            }
        })
    })
}

/// Per-chat theme; both `None` clears it back to the default. A unique-gift
/// theme is applied by gift slug and wins over the emoticon.
pub fn set_chat_theme(
    handle: u64,
    chat_id: i64,
    emoticon: Option<String>,
    gift_slug: Option<String>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                let peer = input_peer_from_cached(require_usable_peer(&state.peers, chat_id)?);
                let theme = match (&gift_slug, &emoticon) {
                    (Some(slug), _) => InputChatTheme::InputChatThemeUniqueGift(
                        InputChatThemeUniqueGiftConstructor { slug: slug.clone() },
                    ),
                    (None, Some(emoticon)) => {
                        InputChatTheme::InputChatTheme(InputChatThemeConstructor {
                            emoticon: emoticon.clone(),
                        })
                    }
                    (None, None) => {
                        InputChatTheme::InputChatThemeEmpty(InputChatThemeEmptyConstructor {})
                    }
                };
                let _: Updates = invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    MessagesSetChatThemeRequest {
                        peer: Box::new(peer),
                        theme: Box::new(theme),
                    },
                )?;
                Ok(())
            })
        })
    })
}

/// Per-chat wallpaper from the server catalog; `revert` restores the default.
pub fn set_chat_wallpaper(
    handle: u64,
    chat_id: i64,
    wallpaper_id: i64,
    access_hash: i64,
    for_both: bool,
    revert: bool,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                let peer = input_peer_from_cached(require_usable_peer(&state.peers, chat_id)?);
                let mut flags = 0_u32;
                if for_both {
                    flags |= MessagesSetChatWallPaperRequest::FOR_BOTH_FLAG;
                }
                if revert {
                    flags |= MessagesSetChatWallPaperRequest::REVERT_FLAG;
                }
                let wallpaper = if revert {
                    None
                } else {
                    flags |= MessagesSetChatWallPaperRequest::WALLPAPER_FLAG;
                    Some(Box::new(InputWallPaper::InputWallPaper(
                        InputWallPaperConstructor {
                            id: wallpaper_id,
                            access_hash,
                        },
                    )))
                };
                let _: Updates = invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    MessagesSetChatWallPaperRequest {
                        flags,
                        for_both: for_both.then(|| Box::new(True::True(TrueConstructor {}))),
                        revert: revert.then(|| Box::new(True::True(TrueConstructor {}))),
                        peer: Box::new(peer),
                        wallpaper,
                        settings: None,
                        id: None,
                    },
                )?;
                Ok(())
            })
        })
    })
}

const IMPORT_PART_SIZE: usize = 512 * 1024;
const IMPORT_BIG_THRESHOLD: u64 = 10 * 1024 * 1024;

fn upload_import_file(state: &mut ClientState, path: &str) -> Result<InputFile, MtprotoError> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| MtprotoError::Message(format!("import file unreadable: {error}")))?;
    let size = file
        .metadata()
        .map_err(|error| MtprotoError::Message(format!("import file unreadable: {error}")))?
        .len();
    if size == 0 {
        return Err(MtprotoError::Message("import file is empty".into()));
    }
    let name = std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "history.txt".into());
    let mut id_bytes = [0_u8; 8];
    mono_proto_crypto::fill_random(&mut id_bytes)
        .map_err(|error| MtprotoError::Message(error.to_string()))?;
    let file_id = i64::from_le_bytes(id_bytes);
    let parts = size.div_ceil(IMPORT_PART_SIZE as u64) as i32;
    let big = size > IMPORT_BIG_THRESHOLD;
    let mut buffer = vec![0_u8; IMPORT_PART_SIZE];
    for part in 0..parts {
        let mut filled = 0_usize;
        while filled < IMPORT_PART_SIZE {
            let read = file
                .read(&mut buffer[filled..])
                .map_err(|error| MtprotoError::Message(format!("import read failed: {error}")))?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        let bytes = buffer[..filled].to_vec();
        let result: Bool = if big {
            invoke_api(
                &mut state.snapshot,
                state.api_id,
                UploadSaveBigFilePartRequest {
                    file_id,
                    file_part: part,
                    file_total_parts: parts,
                    bytes,
                },
            )?
        } else {
            invoke_api(
                &mut state.snapshot,
                state.api_id,
                UploadSaveFilePartRequest {
                    file_id,
                    file_part: part,
                    bytes,
                },
            )?
        };
        bool_result(result, "import upload")?;
    }
    Ok(if big {
        InputFile::InputFileBig(InputFileBigConstructor {
            id: file_id,
            parts,
            name,
        })
    } else {
        InputFile::InputFile(InputFileConstructor {
            id: file_id,
            parts,
            name,
            md5_checksum: String::new(),
        })
    })
}

/// Import a WhatsApp-style exported chat history file into `chat_id`:
/// check the head, check the peer, upload, init and start the import.
/// Media files are not uploaded (`media_count` 0).
pub fn import_history(
    handle: u64,
    chat_id: i64,
    file_path: String,
) -> Result<String, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                let peer = input_peer_from_cached(require_usable_peer(&state.peers, chat_id)?);
                let head = {
                    let mut file = std::fs::File::open(&file_path).map_err(|error| {
                        MtprotoError::Message(format!("import file unreadable: {error}"))
                    })?;
                    let mut buffer = vec![0_u8; 4096];
                    let read = file.read(&mut buffer).map_err(|error| {
                        MtprotoError::Message(format!("import read failed: {error}"))
                    })?;
                    String::from_utf8_lossy(&buffer[..read]).into_owned()
                };
                let parsed: MessagesHistoryImportParsed = invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    MessagesCheckHistoryImportRequest { import_head: head },
                )?;
                let MessagesHistoryImportParsed::MessagesHistoryImportParsed(parsed) = parsed;
                let peer_ok: Bool = invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    MessagesCheckHistoryImportPeerRequest {
                        peer: Box::new(peer.clone()),
                    },
                )?;
                bool_result(peer_ok, "history import peer check")?;
                let file = upload_import_file(state, &file_path)?;
                let import: MessagesHistoryImport = invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    MessagesInitHistoryImportRequest {
                        peer: Box::new(peer.clone()),
                        file: Box::new(file),
                        media_count: 0,
                    },
                )?;
                let MessagesHistoryImport::MessagesHistoryImport(import) = import;
                let _: Updates = invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    MessagesStartHistoryImportRequest {
                        peer: Box::new(peer),
                        import_id: import.id,
                    },
                )?;
                Ok(parsed.title.unwrap_or_default())
            })
        })
    })
}

#[cfg(test)]
#[path = "../tests/unit/account_tests.rs"]
mod tests;
