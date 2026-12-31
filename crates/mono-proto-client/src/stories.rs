//! Stories backend (`stories.*`): feed, per-peer stories, read marker,
//! story reactions and replies, and story media download. DTOs are plain
//! data for the desktop worker; media bytes move through the existing
//! download lanes without entering the message media index, where a story
//! id would collide with a message id of the same peer.

use mono_proto::latest::api::{
    Bool, BoolFalseConstructor, BoolTrueConstructor, Chat, ChatPhoto, Document, ExportedStoryLink,
    InputMedia, InputPeer, InputPrivacyRule, InputPrivacyValueAllowAllConstructor,
    InputPrivacyValueAllowCloseFriendsConstructor, InputPrivacyValueAllowContactsConstructor,
    InputPrivacyValueAllowUsersConstructor, InputReplyTo, InputReplyToStoryConstructor, InputUser,
    InputUserConstructor, MessageEntity, MessageMedia, MessagesSendMessageRequest, PeerStories,
    Photo, Reaction, ReactionCustomEmojiConstructor, ReactionEmojiConstructor,
    ReactionEmptyConstructor, StoriesActivateStealthModeRequest, StoriesAllStories,
    StoriesCanSendStoryCount, StoriesCanSendStoryRequest, StoriesDeleteStoriesRequest,
    StoriesEditStoryRequest, StoriesExportStoryLinkRequest, StoriesGetAlbumStoriesRequest,
    StoriesGetAllReadPeerStoriesRequest, StoriesGetAllStoriesRequest, StoriesGetPeerStoriesRequest,
    StoriesGetPinnedStoriesRequest, StoriesGetStoriesArchiveRequest, StoriesGetStoriesByIdRequest,
    StoriesGetStoriesViewsRequest, StoriesGetStoryViewsListRequest,
    StoriesIncrementStoryViewsRequest, StoriesPeerStories, StoriesReadStoriesRequest,
    StoriesSendReactionRequest, StoriesSendStoryRequest, StoriesStealthMode, StoriesStories,
    StoriesStoryViews, StoriesStoryViewsList, StoriesToggleAllStoriesHiddenRequest,
    StoriesTogglePeerStoriesHiddenRequest, StoriesTogglePinnedRequest, StoryItem, StoryView, True,
    TrueConstructor, Updates, User, UserProfilePhoto, Vector, VectorConstructor,
};
use mono_proto_types::MtprotoError;
use mono_proto_types::message_entities::input_entities_from_json;
use mono_proto_types::peers::{
    CachedPeer, PeerKind, input_peer_from_cached, peer_chat_id, require_usable_peer,
    vector_boxed_items, vector_items,
};

use crate::ReactionChoiceDto;
use crate::access::with_client_mut;
use crate::media_download::with_peer_refresh;
use crate::session::call_with_migrate;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoryMediaDto {
    Empty,
    Photo {
        photo_id: Option<i64>,
        width: Option<i32>,
        height: Option<i32>,
        file_size: Option<i64>,
    },
    Document {
        document_id: Option<i64>,
        mime_type: Option<String>,
        size: Option<i64>,
        width: Option<i32>,
        height: Option<i32>,
        duration_secs: Option<i32>,
    },
    /// Live story: a group-call video stream (`messageMediaVideoStream`),
    /// not a downloadable file. Watching needs group-call join + stream
    /// channels, which this library does not implement.
    LiveStream {
        rtmp: bool,
    },
    Unsupported,
}

impl StoryMediaDto {
    pub fn is_video(&self) -> bool {
        matches!(
            self,
            Self::Document {
                mime_type: Some(mime),
                ..
            } if mime.starts_with("video/")
        )
    }
}

#[derive(Debug, Clone)]
pub struct StoryDto {
    pub id: i32,
    /// Unix seconds; absent for a deleted placeholder.
    pub date: Option<i32>,
    pub expire_date: Option<i32>,
    pub caption: Option<String>,
    pub pinned: bool,
    pub public: bool,
    pub close_friends: bool,
    pub out: bool,
    pub edited: bool,
    pub noforwards: bool,
    pub live: bool,
    pub deleted: bool,
    /// Server withheld the body (`storyItemSkipped`); fetch by id to expand.
    pub skipped: bool,
    pub from_chat_id: Option<i64>,
    pub media: StoryMediaDto,
    pub views_count: Option<i32>,
    pub reactions_count: Option<i32>,
    pub sent_reaction: Option<ReactionChoiceDto>,
}

#[derive(Debug, Clone)]
pub struct PeerStoriesDto {
    pub chat_id: i64,
    pub title: Option<String>,
    pub username: Option<String>,
    /// `avatar:{peer}:{photo}[:video]` key for the ribbon avatar poster.
    pub avatar_cache_key: Option<String>,
    pub max_read_id: Option<i32>,
    pub stories: Vec<StoryDto>,
}

#[derive(Debug, Clone)]
pub struct AllStoriesDto {
    pub not_modified: bool,
    pub has_more: bool,
    pub count: i32,
    /// Pass back as `state` (with `next`) to page or to poll for changes.
    pub state: String,
    pub peers: Vec<PeerStoriesDto>,
    pub stealth_active_until: Option<i32>,
    pub stealth_cooldown_until: Option<i32>,
}

/// View counters for one story (`stories.getStoriesViews`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoryViewsDto {
    pub views_count: i32,
    pub forwards_count: Option<i32>,
    pub reactions_count: Option<i32>,
    pub has_viewers: bool,
    pub recent_viewers: Vec<i64>,
}

/// One viewer row (`stories.getStoryViewsList`).
#[derive(Debug, Clone)]
pub struct StoryViewerDto {
    pub user_id: i64,
    pub date: i32,
    pub reaction: Option<ReactionChoiceDto>,
    pub blocked: bool,
    /// Display name from the response's user list, when present.
    pub title: Option<String>,
    pub username: Option<String>,
    /// `avatar:{peer}:{photo}[:video]` key for the viewer row poster.
    pub avatar_cache_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StoryViewsListDto {
    pub count: i32,
    pub views_count: i32,
    pub forwards_count: i32,
    pub reactions_count: i32,
    pub viewers: Vec<StoryViewerDto>,
    pub next_offset: Option<String>,
}

/// Audience rule for `stories.sendStory` / `stories.editStory`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoryPrivacyDto {
    Everyone,
    Contacts,
    CloseFriends,
    SelectedUsers(Vec<i64>),
}

/// Options for `stories.sendStory`. Media areas (stickers/location), music
/// and album assignment on send are omitted in this slice.
#[derive(Debug, Clone)]
pub struct SendStoryOptionsDto {
    pub pinned: bool,
    pub noforwards: bool,
    /// Lifetime in seconds: 6h (21600), 12h (43200), 24h (86400), 48h (172800).
    pub period: Option<i32>,
    pub caption: Option<String>,
    pub entities_json: Option<String>,
    pub privacy: StoryPrivacyDto,
    pub random_id: i64,
}

/// Options for `stories.editStory`.
#[derive(Debug, Clone)]
pub struct EditStoryOptionsDto {
    pub caption: Option<String>,
    pub entities_json: Option<String>,
    pub privacy: Option<StoryPrivacyDto>,
}

/// Valid Telegram story lifetimes in seconds (6/12/24/48 hours).
pub const ALLOWED_STORY_PERIODS: &[i32] = &[6 * 3600, 12 * 3600, 24 * 3600, 48 * 3600];

/// `stories.canSendStory`: remaining story slots for `chat_id` (own user or channel).
pub fn can_send_story(handle: u64, chat_id: i64) -> Result<i32, MtprotoError> {
    if chat_id == 0 {
        return Err(MtprotoError::Message("a peer is required".into()));
    }
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: StoriesCanSendStoryCount =
                    mono_proto_runtime::api_invoke::invoke_api(
                        &mut client.snapshot,
                        client.api_id,
                        StoriesCanSendStoryRequest {
                            peer: Box::new(peer),
                        },
                    )?;
                Ok(parse_can_send_story_count(&response))
            })
        })
    })
}

/// Upload a photo or video through the existing staging pipeline and post it
/// via `stories.sendStory`.
pub fn send_story(
    handle: u64,
    chat_id: i64,
    item: &crate::UploadItemDto,
    options: &SendStoryOptionsDto,
) -> Result<(), MtprotoError> {
    send_story_with_progress(handle, chat_id, item, options, None)
}

/// Same as [`send_story`], reporting `(uploaded_parts, total_parts)` during upload.
pub fn send_story_with_progress(
    handle: u64,
    chat_id: i64,
    item: &crate::UploadItemDto,
    options: &SendStoryOptionsDto,
    on_progress: Option<&mut dyn FnMut(i32, i32)>,
) -> Result<(), MtprotoError> {
    validate_send_story_inputs(chat_id, item, options)?;
    let input_file = crate::dispatch::stage_story_item(handle, item, on_progress)?;
    let media = mono_proto_messages::upload_rpc::input_media(item, input_file)?;
    let options = options.clone();
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let request =
                    build_send_story_request(peer, media.clone(), &options, &client.peers)?;
                let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    request,
                )?;
                crate::management::cache_response_peers(client, &response);
                crate::management::enqueue_response(client.snapshot.dc_id, &response)
            })
        })
    })
}

/// `stories.editStory`: update caption/entities and/or privacy rules.
pub fn edit_story(
    handle: u64,
    chat_id: i64,
    story_id: i32,
    options: &EditStoryOptionsDto,
) -> Result<(), MtprotoError> {
    if chat_id == 0 || story_id <= 0 {
        return Err(MtprotoError::Message(
            "a peer and positive story id are required".into(),
        ));
    }
    if options.caption.is_none() && options.entities_json.is_none() && options.privacy.is_none() {
        return Err(MtprotoError::Message(
            "at least one story field to edit is required".into(),
        ));
    }
    let options = options.clone();
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let request = build_edit_story_request(peer, story_id, &options, &client.peers)?;
                let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    request,
                )?;
                crate::management::cache_response_peers(client, &response);
                crate::management::enqueue_response(client.snapshot.dc_id, &response)
            })
        })
    })
}

fn validate_story_period(period: Option<i32>) -> Result<(), MtprotoError> {
    if let Some(secs) = period
        && !ALLOWED_STORY_PERIODS.contains(&secs)
    {
        return Err(MtprotoError::Message(format!(
            "unsupported story period {secs}s (expected 6/12/24/48h)"
        )));
    }
    Ok(())
}

fn validate_send_story_inputs(
    chat_id: i64,
    item: &crate::UploadItemDto,
    options: &SendStoryOptionsDto,
) -> Result<(), MtprotoError> {
    if chat_id == 0 {
        return Err(MtprotoError::Message("a peer is required".into()));
    }
    if options.random_id == 0 {
        return Err(MtprotoError::Message(
            "a non-zero random_id is required".into(),
        ));
    }
    if !matches!(item.kind.as_str(), "photo" | "video") {
        return Err(MtprotoError::Message(format!(
            "stories support photo or video only (got {})",
            item.kind
        )));
    }
    validate_story_period(options.period)?;
    if let StoryPrivacyDto::SelectedUsers(ids) = &options.privacy
        && ids.is_empty()
    {
        return Err(MtprotoError::Message(
            "selected users privacy requires at least one user".into(),
        ));
    }
    Ok(())
}

fn parse_can_send_story_count(response: &StoriesCanSendStoryCount) -> i32 {
    let StoriesCanSendStoryCount::StoriesCanSendStoryCount(body) = response;
    body.count_remains
}

fn build_privacy_rules(
    privacy: &StoryPrivacyDto,
    peers: &mono_proto_types::collections::HashMap<i64, CachedPeer>,
) -> Result<Box<Vector<Box<InputPrivacyRule>>>, MtprotoError> {
    let rule = match privacy {
        StoryPrivacyDto::Everyone => {
            InputPrivacyRule::InputPrivacyValueAllowAll(InputPrivacyValueAllowAllConstructor {})
        }
        StoryPrivacyDto::Contacts => InputPrivacyRule::InputPrivacyValueAllowContacts(
            InputPrivacyValueAllowContactsConstructor {},
        ),
        StoryPrivacyDto::CloseFriends => InputPrivacyRule::InputPrivacyValueAllowCloseFriends(
            InputPrivacyValueAllowCloseFriendsConstructor {},
        ),
        StoryPrivacyDto::SelectedUsers(ids) => {
            if ids.is_empty() {
                return Err(MtprotoError::Message(
                    "selected users privacy requires at least one user".into(),
                ));
            }
            let mut users = Vec::with_capacity(ids.len());
            for id in ids {
                let cached = require_usable_peer(peers, *id)?;
                if cached.kind != PeerKind::User || cached.id <= 0 {
                    return Err(MtprotoError::Message(
                        "selected story viewer must be a cached user".into(),
                    ));
                }
                users.push(Box::new(InputUser::InputUser(InputUserConstructor {
                    user_id: cached.id,
                    access_hash: cached.access_hash,
                })));
            }
            InputPrivacyRule::InputPrivacyValueAllowUsers(InputPrivacyValueAllowUsersConstructor {
                users: Box::new(Vector::Vector(VectorConstructor {
                    field_0: users.len() as u32,
                    field_1: users,
                })),
            })
        }
    };
    Ok(Box::new(Vector::Vector(VectorConstructor {
        field_0: 1,
        field_1: vec![Box::new(rule)],
    })))
}

fn empty_entities() -> Box<Vector<Box<MessageEntity>>> {
    Box::new(Vector::Vector(VectorConstructor {
        field_0: 0,
        field_1: Vec::new(),
    }))
}

fn build_send_story_request(
    peer: InputPeer,
    media: InputMedia,
    options: &SendStoryOptionsDto,
    peers: &mono_proto_types::collections::HashMap<i64, CachedPeer>,
) -> Result<StoriesSendStoryRequest, MtprotoError> {
    validate_story_period(options.period)?;
    let privacy_rules = build_privacy_rules(&options.privacy, peers)?;
    let caption = options
        .caption
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    let (_, entities) = input_entities_from_json(options.entities_json.as_deref(), peers)?;
    let entities = if caption.is_some() { entities } else { None };
    let flags = (u32::from(options.pinned) * StoriesSendStoryRequest::PINNED_FLAG)
        | (u32::from(options.noforwards) * StoriesSendStoryRequest::NOFORWARDS_FLAG)
        | (u32::from(caption.is_some()) * StoriesSendStoryRequest::CAPTION_FLAG)
        | (u32::from(entities.is_some()) * StoriesSendStoryRequest::ENTITIES_FLAG)
        | (u32::from(options.period.is_some()) * StoriesSendStoryRequest::PERIOD_FLAG);
    Ok(StoriesSendStoryRequest {
        flags,
        pinned: options
            .pinned
            .then(|| Box::new(True::True(TrueConstructor {}))),
        noforwards: options
            .noforwards
            .then(|| Box::new(True::True(TrueConstructor {}))),
        fwd_modified: None,
        peer: Box::new(peer),
        media: Box::new(media),
        media_areas: None,
        caption,
        entities,
        privacy_rules,
        random_id: options.random_id,
        period: options.period,
        fwd_from_id: None,
        fwd_from_story: None,
        albums: None,
        music: None,
    })
}

fn build_edit_story_request(
    peer: InputPeer,
    story_id: i32,
    options: &EditStoryOptionsDto,
    peers: &mono_proto_types::collections::HashMap<i64, CachedPeer>,
) -> Result<StoriesEditStoryRequest, MtprotoError> {
    let privacy_rules = options
        .privacy
        .as_ref()
        .map(|privacy| build_privacy_rules(privacy, peers))
        .transpose()?;
    // In stories.editStory, caption and entities share flag bit 1.
    let update_caption = options.caption.is_some() || options.entities_json.is_some();
    let (caption, entities) = if update_caption {
        let text = options.caption.clone().unwrap_or_default();
        let (_, parsed) = input_entities_from_json(options.entities_json.as_deref(), peers)?;
        (Some(text), Some(parsed.unwrap_or_else(empty_entities)))
    } else {
        (None, None)
    };
    let flags = (u32::from(update_caption) * StoriesEditStoryRequest::CAPTION_FLAG)
        | (u32::from(privacy_rules.is_some()) * StoriesEditStoryRequest::PRIVACY_RULES_FLAG);
    Ok(StoriesEditStoryRequest {
        flags,
        peer: Box::new(peer),
        id: story_id,
        media: None,
        media_areas: None,
        caption,
        entities,
        privacy_rules,
        music: None,
    })
}

/// `stories.getAllStories`. First call: `state=None, next=false`.
/// Pagination: previous `state` with `next=true`. Polling: previous
/// `state` with `next=false` may answer `not_modified`.
pub fn get_all_stories(
    handle: u64,
    state: Option<&str>,
    next: bool,
    hidden: bool,
) -> Result<AllStoriesDto, MtprotoError> {
    let request = all_stories_request(state, next, hidden)?;
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            let response: StoriesAllStories = mono_proto_runtime::api_invoke::invoke_api(
                &mut client.snapshot,
                client.api_id,
                request.clone(),
            )?;
            if let StoriesAllStories::StoriesAllStories(body) = &response {
                cache_peers(client, &body.users, &body.chats);
            }
            Ok(parse_all_stories(&response))
        })
    })
}

/// `stories.getPeerStories` for one user/channel.
pub fn get_peer_stories(handle: u64, chat_id: i64) -> Result<PeerStoriesDto, MtprotoError> {
    if chat_id == 0 {
        return Err(MtprotoError::Message("a peer is required".into()));
    }
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: StoriesPeerStories = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesGetPeerStoriesRequest {
                        peer: Box::new(peer),
                    },
                )?;
                let StoriesPeerStories::StoriesPeerStories(body) = &response;
                cache_peers(client, &body.users, &body.chats);
                Ok(parse_peer_stories_page(&response))
            })
        })
    })
}

/// `stories.readStories`; returns the ids the server marked read.
pub fn read_stories(handle: u64, chat_id: i64, max_id: i32) -> Result<Vec<i32>, MtprotoError> {
    if chat_id == 0 || max_id <= 0 {
        return Err(MtprotoError::Message(
            "a peer and positive story id are required".into(),
        ));
    }
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: Vector<i32> = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesReadStoriesRequest {
                        peer: Box::new(peer),
                        max_id,
                    },
                )?;
                Ok(vector_items(&response).to_vec())
            })
        })
    })
}

/// `stories.sendReaction`. An empty `reaction` (no emoticon, document 0)
/// sends `reactionEmpty`, clearing the previous reaction.
pub fn send_story_reaction(
    handle: u64,
    chat_id: i64,
    story_id: i32,
    reaction: &ReactionChoiceDto,
    add_to_recent: bool,
) -> Result<(), MtprotoError> {
    if chat_id == 0 || story_id <= 0 {
        return Err(MtprotoError::Message(
            "a peer and positive story id are required".into(),
        ));
    }
    let reaction = reaction.clone();
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    send_reaction_request(peer, story_id, &reaction, add_to_recent),
                )?;
                crate::management::cache_response_peers(client, &response);
                crate::management::enqueue_response(client.snapshot.dc_id, &response)
            })
        })
    })
}

/// Download one story's media to `dest_path` through the media lanes.
/// The story is re-fetched by id first, so the file reference is fresh and
/// nothing is written into the message media index. `thumb` fetches the
/// poster rendition of a video story instead of the full file.
pub fn download_story_media(
    handle: u64,
    chat_id: i64,
    story_id: i32,
    dest_path: &str,
    thumb: bool,
) -> Result<String, MtprotoError> {
    if chat_id == 0 || story_id <= 0 {
        return Err(MtprotoError::Message(
            "a peer and positive story id are required".into(),
        ));
    }
    let client = crate::registry::get_client(handle)?;
    let _policy = mono_proto_runtime::transfer_policy::bind(std::sync::Arc::clone(&client.policy));
    let fetch = |handle: u64, prefer_display: bool| {
        with_client_mut(handle, |client| {
            call_with_migrate(client, |client| {
                with_peer_refresh(client, chat_id, |client| {
                    let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                    let response: StoriesStories = mono_proto_runtime::api_invoke::invoke_api(
                        &mut client.snapshot,
                        client.api_id,
                        StoriesGetStoriesByIdRequest {
                            peer: Box::new(peer),
                            id: story_ids(&[story_id])?,
                        },
                    )?;
                    let StoriesStories::StoriesStories(body) = &response;
                    cache_peers(client, &body.users, &body.chats);
                    let media = vector_boxed_items(&body.stories)
                        .find_map(|item| match item {
                            StoryItem::StoryItem(story) if story.id == story_id => {
                                mono_proto_media::index::extract_from_media(&story.media)
                                    .map(|(media, _)| media)
                            }
                            _ => None,
                        })
                        .ok_or_else(|| {
                            MtprotoError::Message("story has no downloadable media".into())
                        })?;
                    let (media, used_display) = if thumb {
                        if prefer_display {
                            if let Ok(display) = mono_proto_media::location::media_for_download(
                                &media,
                                mono_proto_media::location::MediaDownloadKind::Display,
                            ) {
                                (display, true)
                            } else {
                                (
                                    mono_proto_media::location::media_for_download(
                                        &media,
                                        mono_proto_media::location::MediaDownloadKind::Thumb,
                                    )?,
                                    false,
                                )
                            }
                        } else {
                            (
                                mono_proto_media::location::media_for_download(
                                    &media,
                                    mono_proto_media::location::MediaDownloadKind::Thumb,
                                )?,
                                false,
                            )
                        }
                    } else {
                        (
                            mono_proto_media::location::media_for_download(
                                &media,
                                mono_proto_media::location::MediaDownloadKind::Full,
                            )?,
                            false,
                        )
                    };
                    Ok((client.api_id, client.snapshot.clone(), media, used_display))
                })
            })
        })
    };
    let (api_id, home, media, used_display) = fetch(handle, true)?;
    let dest = std::path::Path::new(dest_path);
    let result = match crate::media_download::download_media_on_lane(
        handle, &client, &home, api_id, &media, dest,
    ) {
        Err(error) if mono_proto_media::location::is_file_reference_error(&error) => {
            let (api_id, home, media, _) = fetch(handle, used_display)?;
            crate::media_download::download_media_on_lane(
                handle, &client, &home, api_id, &media, dest,
            )
        }
        result => result,
    };
    if result.is_err() && thumb && used_display {
        let (api_id, home, media, _) = fetch(handle, false)?;
        return crate::media_download::download_media_on_lane(
            handle, &client, &home, api_id, &media, dest,
        );
    }
    result
}

/// Reply to a story: `messages.sendMessage` with `inputReplyToStory`.
/// Bypasses the outgoing journal, so there is no pending bubble; the
/// caller surfaces success/failure directly.
pub fn send_story_reply(
    handle: u64,
    chat_id: i64,
    story_id: i32,
    text: &str,
    random_id: i64,
) -> Result<(), MtprotoError> {
    let text = text.trim();
    if chat_id == 0 || story_id <= 0 || text.is_empty() {
        return Err(MtprotoError::Message(
            "a peer, positive story id and text are required".into(),
        ));
    }
    let text = text.to_owned();
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let request = mono_proto_messages::messages::mapping::send_message_request(
                    MessagesSendMessageRequest::REPLY_TO_FLAG,
                    Box::new(peer.clone()),
                    Some(Box::new(InputReplyTo::InputReplyToStory(
                        InputReplyToStoryConstructor {
                            peer: Box::new(peer),
                            story_id,
                        },
                    ))),
                    text.clone(),
                    random_id,
                    None,
                );
                let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    request,
                )?;
                crate::management::cache_response_peers(client, &response);
                crate::management::enqueue_response(client.snapshot.dc_id, &response)
            })
        })
    })
}

fn story_ids(ids: &[i32]) -> Result<Box<Vector<i32>>, MtprotoError> {
    if ids.is_empty() || ids.iter().any(|id| *id <= 0) {
        return Err(MtprotoError::Message(
            "positive story ids are required".into(),
        ));
    }
    if ids.len() > 200 {
        return Err(MtprotoError::Message(
            "at most 200 story ids per request".into(),
        ));
    }
    Ok(Box::new(Vector::Vector(VectorConstructor {
        field_0: ids.len() as u32,
        field_1: ids.to_vec(),
    })))
}

fn boolean(value: bool) -> Box<Bool> {
    Box::new(if value {
        Bool::BoolTrue(BoolTrueConstructor {})
    } else {
        Bool::BoolFalse(BoolFalseConstructor {})
    })
}

fn peer_stories_from_stories(chat_id: i64, response: &StoriesStories) -> PeerStoriesDto {
    let StoriesStories::StoriesStories(body) = response;
    let (title, username, avatar_cache_key) = peer_title(chat_id, &body.users, &body.chats);
    PeerStoriesDto {
        chat_id,
        title,
        username,
        avatar_cache_key,
        max_read_id: None,
        stories: vector_boxed_items(&body.stories).map(parse_story).collect(),
    }
}

/// `stories.getStoriesByID`: expand skipped stories / open a direct link.
/// At most 100 ids per call (server limit); extra ids are refused.
pub fn get_stories_by_id(
    handle: u64,
    chat_id: i64,
    ids: &[i32],
) -> Result<PeerStoriesDto, MtprotoError> {
    if ids.len() > 100 {
        return Err(MtprotoError::Message(
            "at most 100 story ids per getStoriesByID".into(),
        ));
    }
    let id = story_ids(ids)?;
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: StoriesStories = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesGetStoriesByIdRequest {
                        peer: Box::new(peer),
                        id: id.clone(),
                    },
                )?;
                let StoriesStories::StoriesStories(body) = &response;
                cache_peers(client, &body.users, &body.chats);
                Ok(peer_stories_from_stories(chat_id, &response))
            })
        })
    })
}

/// `stories.getPinnedStories` (profile pinned) / archive, paged by offset id.
pub fn get_pinned_stories(
    handle: u64,
    chat_id: i64,
    offset_id: i32,
    limit: i32,
) -> Result<PeerStoriesDto, MtprotoError> {
    stories_page(handle, chat_id, offset_id, limit, true)
}

pub fn get_stories_archive(
    handle: u64,
    chat_id: i64,
    offset_id: i32,
    limit: i32,
) -> Result<PeerStoriesDto, MtprotoError> {
    stories_page(handle, chat_id, offset_id, limit, false)
}

pub fn build_get_album_stories_request(
    peer: InputPeer,
    album_id: i32,
    offset: i32,
    limit: i32,
) -> StoriesGetAlbumStoriesRequest {
    StoriesGetAlbumStoriesRequest {
        peer: Box::new(peer),
        album_id,
        offset: offset.max(0),
        limit: limit.clamp(1, 100),
    }
}

/// `stories.getAlbumStories`: one page of a profile story album, paged by
/// offset (not by story id).
pub fn get_album_stories(
    handle: u64,
    chat_id: i64,
    album_id: i32,
    offset: i32,
    limit: i32,
) -> Result<PeerStoriesDto, MtprotoError> {
    if chat_id == 0 || album_id <= 0 {
        return Err(MtprotoError::Message(
            "a peer and positive album id are required".into(),
        ));
    }
    let limit = limit.clamp(1, 100);
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: StoriesStories = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    build_get_album_stories_request(peer, album_id, offset, limit),
                )?;
                let StoriesStories::StoriesStories(body) = &response;
                cache_peers(client, &body.users, &body.chats);
                Ok(peer_stories_from_stories(chat_id, &response))
            })
        })
    })
}

fn stories_page(
    handle: u64,
    chat_id: i64,
    offset_id: i32,
    limit: i32,
    pinned: bool,
) -> Result<PeerStoriesDto, MtprotoError> {
    let limit = limit.clamp(1, 100);
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: StoriesStories = if pinned {
                    mono_proto_runtime::api_invoke::invoke_api(
                        &mut client.snapshot,
                        client.api_id,
                        StoriesGetPinnedStoriesRequest {
                            peer: Box::new(peer),
                            offset_id,
                            limit,
                        },
                    )?
                } else {
                    mono_proto_runtime::api_invoke::invoke_api(
                        &mut client.snapshot,
                        client.api_id,
                        StoriesGetStoriesArchiveRequest {
                            peer: Box::new(peer),
                            offset_id,
                            limit,
                        },
                    )?
                };
                let StoriesStories::StoriesStories(body) = &response;
                cache_peers(client, &body.users, &body.chats);
                Ok(peer_stories_from_stories(chat_id, &response))
            })
        })
    })
}

/// `stories.incrementStoryViews`: count views (skip in stealth mode until
/// the user reacts/replies, matching tdesktop).
pub fn increment_story_views(handle: u64, chat_id: i64, ids: &[i32]) -> Result<bool, MtprotoError> {
    let id = story_ids(ids)?;
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: Bool = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesIncrementStoryViewsRequest {
                        peer: Box::new(peer),
                        id: id.clone(),
                    },
                )?;
                Ok(matches!(response, Bool::BoolTrue(_)))
            })
        })
    })
}

/// `stories.getAllReadPeerStories`: seed read markers; the answer arrives
/// as updates and is enqueued like other update batches.
pub fn get_all_read_peer_stories(handle: u64) -> Result<(), MtprotoError> {
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                &mut client.snapshot,
                client.api_id,
                StoriesGetAllReadPeerStoriesRequest {},
            )?;
            crate::management::cache_response_peers(client, &response);
            crate::management::enqueue_response(client.snapshot.dc_id, &response)
        })
    })
}

/// `stories.deleteStories`; returns the ids the server deleted.
pub fn delete_stories(handle: u64, chat_id: i64, ids: &[i32]) -> Result<Vec<i32>, MtprotoError> {
    let id = story_ids(ids)?;
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: Vector<i32> = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesDeleteStoriesRequest {
                        peer: Box::new(peer),
                        id: id.clone(),
                    },
                )?;
                Ok(vector_items(&response).to_vec())
            })
        })
    })
}

/// `stories.togglePinned`: pin/unpin own stories on the profile.
pub fn toggle_pinned_stories(
    handle: u64,
    chat_id: i64,
    ids: &[i32],
    pinned: bool,
) -> Result<Vec<i32>, MtprotoError> {
    let id = story_ids(ids)?;
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: Vector<i32> = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesTogglePinnedRequest {
                        peer: Box::new(peer),
                        id: id.clone(),
                        pinned: boolean(pinned),
                    },
                )?;
                Ok(vector_items(&response).to_vec())
            })
        })
    })
}

/// `stories.togglePeerStoriesHidden` / `toggleAllStoriesHidden`.
pub fn toggle_peer_stories_hidden(
    handle: u64,
    chat_id: i64,
    hidden: bool,
) -> Result<bool, MtprotoError> {
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: Bool = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesTogglePeerStoriesHiddenRequest {
                        peer: Box::new(peer),
                        hidden: boolean(hidden),
                    },
                )?;
                Ok(matches!(response, Bool::BoolTrue(_)))
            })
        })
    })
}

pub fn toggle_all_stories_hidden(handle: u64, hidden: bool) -> Result<bool, MtprotoError> {
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            let response: Bool = mono_proto_runtime::api_invoke::invoke_api(
                &mut client.snapshot,
                client.api_id,
                StoriesToggleAllStoriesHiddenRequest {
                    hidden: boolean(hidden),
                },
            )?;
            Ok(matches!(response, Bool::BoolTrue(_)))
        })
    })
}

/// `stories.activateStealthMode` (Premium): hide recent / upcoming views.
pub fn activate_stealth_mode(handle: u64, past: bool, future: bool) -> Result<(), MtprotoError> {
    if !past && !future {
        return Err(MtprotoError::Message(
            "stealth mode needs past and/or future".into(),
        ));
    }
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                &mut client.snapshot,
                client.api_id,
                StoriesActivateStealthModeRequest {
                    flags: (u32::from(past) * StoriesActivateStealthModeRequest::PAST_FLAG)
                        | (u32::from(future) * StoriesActivateStealthModeRequest::FUTURE_FLAG),
                    past: past.then(|| Box::new(True::True(TrueConstructor {}))),
                    future: future.then(|| Box::new(True::True(TrueConstructor {}))),
                },
            )?;
            crate::management::cache_response_peers(client, &response);
            crate::management::enqueue_response(client.snapshot.dc_id, &response)
        })
    })
}

/// `stories.exportStoryLink`.
pub fn export_story_link(handle: u64, chat_id: i64, story_id: i32) -> Result<String, MtprotoError> {
    if story_id <= 0 {
        return Err(MtprotoError::Message(
            "a positive story id is required".into(),
        ));
    }
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: ExportedStoryLink = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesExportStoryLinkRequest {
                        peer: Box::new(peer),
                        id: story_id,
                    },
                )?;
                let ExportedStoryLink::ExportedStoryLink(body) = response;
                Ok(body.link)
            })
        })
    })
}

/// `stories.getStoriesViews`: counters for own stories, in request order.
pub fn get_stories_views(
    handle: u64,
    chat_id: i64,
    ids: &[i32],
) -> Result<Vec<StoryViewsDto>, MtprotoError> {
    let id = story_ids(ids)?;
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: StoriesStoryViews = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesGetStoriesViewsRequest {
                        peer: Box::new(peer),
                        id: id.clone(),
                    },
                )?;
                let StoriesStoryViews::StoriesStoryViews(body) = &response;
                cache_peers(
                    client,
                    &body.users,
                    &Vector::Vector(VectorConstructor {
                        field_0: 0,
                        field_1: Vec::new(),
                    }),
                );
                Ok(vector_boxed_items(&body.views)
                    .map(|views| {
                        let mono_proto::latest::api::StoryViews::StoryViews(views) = views;
                        StoryViewsDto {
                            views_count: views.views_count,
                            forwards_count: views.forwards_count,
                            reactions_count: views.reactions_count,
                            has_viewers: views.has_viewers.is_some(),
                            recent_viewers: views
                                .recent_viewers
                                .as_deref()
                                .map(|v| vector_items(v).to_vec())
                                .unwrap_or_default(),
                        }
                    })
                    .collect())
            })
        })
    })
}

/// `stories.getStoryViewsList`: paged viewers of one own story.
#[allow(clippy::too_many_arguments)]
pub fn get_story_views_list(
    handle: u64,
    chat_id: i64,
    story_id: i32,
    offset: &str,
    limit: i32,
    just_contacts: bool,
    reactions_first: bool,
    forwards_first: bool,
    query: Option<&str>,
) -> Result<StoryViewsListDto, MtprotoError> {
    if story_id <= 0 {
        return Err(MtprotoError::Message(
            "a positive story id is required".into(),
        ));
    }
    let offset = offset.to_owned();
    let query = query.map(str::to_owned);
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: StoriesStoryViewsList = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesGetStoryViewsListRequest {
                        flags: (u32::from(just_contacts)
                            * StoriesGetStoryViewsListRequest::JUST_CONTACTS_FLAG)
                            | (u32::from(reactions_first)
                                * StoriesGetStoryViewsListRequest::REACTIONS_FIRST_FLAG)
                            | (u32::from(forwards_first)
                                * StoriesGetStoryViewsListRequest::FORWARDS_FIRST_FLAG)
                            | (u32::from(query.is_some())
                                * StoriesGetStoryViewsListRequest::Q_FLAG),
                        just_contacts: just_contacts
                            .then(|| Box::new(True::True(TrueConstructor {}))),
                        reactions_first: reactions_first
                            .then(|| Box::new(True::True(TrueConstructor {}))),
                        forwards_first: forwards_first
                            .then(|| Box::new(True::True(TrueConstructor {}))),
                        peer: Box::new(peer),
                        q: query.clone(),
                        id: story_id,
                        offset: offset.clone(),
                        limit: limit.clamp(1, 100),
                    },
                )?;
                let StoriesStoryViewsList::StoriesStoryViewsList(body) = &response;
                cache_peers(client, &body.users, &body.chats);
                Ok(StoryViewsListDto {
                    count: body.count,
                    views_count: body.views_count,
                    forwards_count: body.forwards_count,
                    reactions_count: body.reactions_count,
                    viewers: vector_boxed_items(&body.views)
                        .filter_map(|view| match view {
                            StoryView::StoryView(view) => {
                                let (title, username, avatar_cache_key) =
                                    peer_title(view.user_id, &body.users, &body.chats);
                                Some(StoryViewerDto {
                                    user_id: view.user_id,
                                    date: view.date,
                                    reaction: view.reaction.as_deref().and_then(parse_reaction),
                                    blocked: view.blocked.is_some(),
                                    title,
                                    username,
                                    avatar_cache_key,
                                })
                            }
                            // Public forwards/reposts render as messages in
                            // tdesktop; they are not plain viewer rows.
                            _ => None,
                        })
                        .collect(),
                    next_offset: body.next_offset.clone(),
                })
            })
        })
    })
}

fn cache_peers(
    client: &mut crate::state::ClientState,
    users: &Vector<Box<User>>,
    chats: &Vector<Box<Chat>>,
) {
    mono_proto_messages::dialogs::cache_from_users_chats(
        &mut client.peers,
        &mut client.media,
        vector_boxed_items(users).cloned(),
        vector_boxed_items(chats).cloned(),
    );
}

fn all_stories_request(
    state: Option<&str>,
    next: bool,
    hidden: bool,
) -> Result<StoriesGetAllStoriesRequest, MtprotoError> {
    if state.is_some_and(str::is_empty) {
        return Err(MtprotoError::Message(
            "story state must not be empty".into(),
        ));
    }
    if next && state.is_none() {
        return Err(MtprotoError::Message(
            "paging stories requires the previous state".into(),
        ));
    }
    Ok(StoriesGetAllStoriesRequest {
        flags: (u32::from(state.is_some()) * StoriesGetAllStoriesRequest::STATE_FLAG)
            | (u32::from(next) * StoriesGetAllStoriesRequest::NEXT_FLAG)
            | (u32::from(hidden) * StoriesGetAllStoriesRequest::HIDDEN_FLAG),
        next: next.then(|| Box::new(True::True(TrueConstructor {}))),
        hidden: hidden.then(|| Box::new(True::True(TrueConstructor {}))),
        state: state.map(str::to_owned),
    })
}

fn send_reaction_request(
    peer: InputPeer,
    story_id: i32,
    reaction: &ReactionChoiceDto,
    add_to_recent: bool,
) -> StoriesSendReactionRequest {
    let reaction = if !reaction.emoticon.is_empty() {
        Reaction::ReactionEmoji(ReactionEmojiConstructor {
            emoticon: reaction.emoticon.clone(),
        })
    } else if reaction.document_id != 0 {
        Reaction::ReactionCustomEmoji(ReactionCustomEmojiConstructor {
            document_id: reaction.document_id,
        })
    } else {
        Reaction::ReactionEmpty(ReactionEmptyConstructor {})
    };
    StoriesSendReactionRequest {
        flags: u32::from(add_to_recent) * StoriesSendReactionRequest::ADD_TO_RECENT_FLAG,
        add_to_recent: add_to_recent.then(|| Box::new(True::True(TrueConstructor {}))),
        peer: Box::new(peer),
        story_id,
        reaction: Box::new(reaction),
    }
}

fn parse_all_stories(response: &StoriesAllStories) -> AllStoriesDto {
    match response {
        StoriesAllStories::StoriesAllStoriesNotModified(body) => {
            let (active, cooldown) = stealth(&body.stealth_mode);
            AllStoriesDto {
                not_modified: true,
                has_more: false,
                count: 0,
                state: body.state.clone(),
                peers: Vec::new(),
                stealth_active_until: active,
                stealth_cooldown_until: cooldown,
            }
        }
        StoriesAllStories::StoriesAllStories(body) => {
            let (active, cooldown) = stealth(&body.stealth_mode);
            AllStoriesDto {
                not_modified: false,
                has_more: body.has_more.is_some(),
                count: body.count,
                state: body.state.clone(),
                peers: vector_boxed_items(&body.peer_stories)
                    .map(|peer| parse_peer_stories(peer, &body.users, &body.chats))
                    .collect(),
                stealth_active_until: active,
                stealth_cooldown_until: cooldown,
            }
        }
    }
}

fn parse_peer_stories_page(response: &StoriesPeerStories) -> PeerStoriesDto {
    let StoriesPeerStories::StoriesPeerStories(body) = response;
    parse_peer_stories(&body.stories, &body.users, &body.chats)
}

fn parse_peer_stories(
    peer_stories: &PeerStories,
    users: &Vector<Box<User>>,
    chats: &Vector<Box<Chat>>,
) -> PeerStoriesDto {
    let PeerStories::PeerStories(body) = peer_stories;
    let chat_id = peer_chat_id(&body.peer);
    let (title, username, avatar_cache_key) = peer_title(chat_id, users, chats);
    PeerStoriesDto {
        chat_id,
        title,
        username,
        avatar_cache_key,
        max_read_id: body.max_read_id,
        stories: vector_boxed_items(&body.stories).map(parse_story).collect(),
    }
}

fn parse_story(item: &StoryItem) -> StoryDto {
    match item {
        StoryItem::StoryItemDeleted(body) => StoryDto {
            id: body.id,
            date: None,
            expire_date: None,
            caption: None,
            pinned: false,
            public: false,
            close_friends: false,
            out: false,
            edited: false,
            noforwards: false,
            live: false,
            deleted: true,
            skipped: false,
            from_chat_id: None,
            media: StoryMediaDto::Empty,
            views_count: None,
            reactions_count: None,
            sent_reaction: None,
        },
        StoryItem::StoryItemSkipped(body) => StoryDto {
            id: body.id,
            date: Some(body.date),
            expire_date: Some(body.expire_date),
            caption: None,
            pinned: false,
            public: false,
            close_friends: body.close_friends.is_some(),
            out: false,
            edited: false,
            noforwards: false,
            live: body.live.is_some(),
            deleted: false,
            skipped: true,
            from_chat_id: None,
            media: StoryMediaDto::Empty,
            views_count: None,
            reactions_count: None,
            sent_reaction: None,
        },
        StoryItem::StoryItem(body) => {
            let views = body.views.as_deref().map(|views| {
                let mono_proto::latest::api::StoryViews::StoryViews(views) = views;
                (views.views_count, views.reactions_count)
            });
            StoryDto {
                id: body.id,
                date: Some(body.date),
                expire_date: Some(body.expire_date),
                caption: body.caption.clone(),
                pinned: body.pinned.is_some(),
                public: body.public.is_some(),
                close_friends: body.close_friends.is_some(),
                out: body.out.is_some(),
                edited: body.edited.is_some(),
                noforwards: body.noforwards.is_some(),
                live: matches!(
                    body.media.as_ref(),
                    MessageMedia::MessageMediaVideoStream(_)
                ),
                deleted: false,
                skipped: false,
                from_chat_id: body.from_id.as_deref().map(peer_chat_id),
                media: parse_media(&body.media),
                views_count: views.map(|(count, _)| count),
                reactions_count: views.and_then(|(_, count)| count),
                sent_reaction: body.sent_reaction.as_deref().and_then(parse_reaction),
            }
        }
    }
}

fn parse_media(media: &MessageMedia) -> StoryMediaDto {
    let metrics = mono_proto_media::index::extract_from_media(media).map(|(_, metrics)| metrics);
    match media {
        MessageMedia::MessageMediaEmpty(_) => StoryMediaDto::Empty,
        MessageMedia::MessageMediaVideoStream(body) => StoryMediaDto::LiveStream {
            rtmp: body.rtmp_stream.is_some(),
        },
        MessageMedia::MessageMediaPhoto(body) => StoryMediaDto::Photo {
            photo_id: body.photo.as_deref().and_then(|photo| match photo {
                Photo::Photo(photo) => Some(photo.id),
                Photo::PhotoEmpty(_) => None,
            }),
            width: metrics.as_ref().and_then(|m| m.width),
            height: metrics.as_ref().and_then(|m| m.height),
            file_size: metrics.and_then(|m| m.file_size),
        },
        MessageMedia::MessageMediaDocument(body) => match body.document.as_deref() {
            Some(Document::Document(document)) => StoryMediaDto::Document {
                document_id: Some(document.id),
                mime_type: Some(document.mime_type.clone()),
                size: Some(document.size),
                width: metrics.as_ref().and_then(|m| m.width),
                height: metrics.as_ref().and_then(|m| m.height),
                duration_secs: metrics.and_then(|m| m.duration),
            },
            _ => StoryMediaDto::Document {
                document_id: None,
                mime_type: None,
                size: None,
                width: None,
                height: None,
                duration_secs: None,
            },
        },
        _ => StoryMediaDto::Unsupported,
    }
}

fn parse_reaction(reaction: &Reaction) -> Option<ReactionChoiceDto> {
    match reaction {
        Reaction::ReactionEmoji(body) => Some(ReactionChoiceDto {
            emoticon: body.emoticon.clone(),
            document_id: 0,
        }),
        Reaction::ReactionCustomEmoji(body) => Some(ReactionChoiceDto {
            emoticon: String::new(),
            document_id: body.document_id,
        }),
        Reaction::ReactionEmpty(_) | Reaction::ReactionPaid(_) => None,
    }
}

fn stealth(mode: &StoriesStealthMode) -> (Option<i32>, Option<i32>) {
    let StoriesStealthMode::StoriesStealthMode(body) = mode;
    (body.active_until_date, body.cooldown_until_date)
}

fn peer_title(
    chat_id: i64,
    users: &Vector<Box<User>>,
    chats: &Vector<Box<Chat>>,
) -> (Option<String>, Option<String>, Option<String>) {
    if chat_id > 0 {
        for user in vector_boxed_items(users) {
            if let User::User(user) = user
                && user.id == chat_id
            {
                let title = [user.first_name.as_deref(), user.last_name.as_deref()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                let avatar = match user.photo.as_deref() {
                    Some(UserProfilePhoto::UserProfilePhoto(photo)) if photo.photo_id != 0 => {
                        Some(mono_proto_media::index::avatar_cache_key(
                            chat_id,
                            photo.photo_id,
                            photo.has_video.is_some(),
                        ))
                    }
                    _ => None,
                };
                return (
                    (!title.is_empty()).then_some(title),
                    user.username.clone(),
                    avatar,
                );
            }
        }
    } else {
        for chat in vector_boxed_items(chats) {
            let (id, title, username, photo) = match chat {
                Chat::Chat(chat) => (
                    mono_proto_types::peers::chat_id_for_chat(chat.id),
                    Some(chat.title.clone()),
                    None,
                    Some(&*chat.photo),
                ),
                Chat::ChatForbidden(chat) => (
                    mono_proto_types::peers::chat_id_for_chat(chat.id),
                    Some(chat.title.clone()),
                    None,
                    None,
                ),
                Chat::Channel(chat) => (
                    mono_proto_types::peers::chat_id_for_channel(chat.id),
                    Some(chat.title.clone()),
                    chat.username.clone(),
                    Some(&*chat.photo),
                ),
                Chat::ChannelForbidden(chat) => (
                    mono_proto_types::peers::chat_id_for_channel(chat.id),
                    Some(chat.title.clone()),
                    None,
                    None,
                ),
                _ => continue,
            };
            if id == chat_id {
                let avatar = match photo {
                    Some(ChatPhoto::ChatPhoto(photo)) if photo.photo_id != 0 => {
                        Some(mono_proto_media::index::avatar_cache_key(
                            chat_id,
                            photo.photo_id,
                            photo.has_video.is_some(),
                        ))
                    }
                    _ => None,
                };
                return (title, username, avatar);
            }
        }
    }
    (None, None, None)
}

#[cfg(test)]
#[path = "../tests/unit/stories_tests.rs"]
mod tests;
