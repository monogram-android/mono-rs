//! Profile saved music (`users.getSavedMusic`, `account.saveMusic`) and
//! story albums (`stories.getAlbums`).

use mono_proto::latest::api::{
    AccountSaveMusicRequest, Bool, Document, DocumentAttribute, InputDocument,
    InputDocumentConstructor, InputUser, InputUserConstructor, MessageMedia,
    MessageMediaDocumentConstructor, Photo, StoriesAlbums, StoriesGetAlbumsRequest, StoryAlbum,
    True, TrueConstructor, UsersGetSavedMusicRequest, UsersSavedMusic,
};
use mono_proto_messages::peers::{self, input_peer_from_cached, vector_boxed_items};
use mono_proto_runtime::api_invoke;
use mono_proto_types::MtprotoError;

use crate::access::with_client_mut;
use crate::media_download::with_peer_refresh;
use crate::session::call_with_migrate;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileMusicTrackDto {
    pub id: i64,
    pub access_hash: i64,
    /// Fresh at fetch time; expires, so downloads refetch the track list.
    pub file_reference: Vec<u8>,
    pub dc_id: i32,
    pub title: String,
    pub performer: String,
    pub duration: i32,
    pub mime_type: String,
    pub size: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoryAlbumDto {
    pub id: i32,
    pub title: String,
    pub icon_photo_id: Option<i64>,
}

pub fn build_get_saved_music_request(
    user_id: i64,
    access_hash: i64,
    offset: i32,
    limit: i32,
) -> UsersGetSavedMusicRequest {
    UsersGetSavedMusicRequest {
        id: Box::new(InputUser::InputUser(InputUserConstructor {
            user_id,
            access_hash,
        })),
        offset: offset.max(0),
        limit: limit.clamp(1, 100),
        hash: 0,
    }
}

pub fn build_save_music_request(
    id: i64,
    access_hash: i64,
    file_reference: Vec<u8>,
    unsave: bool,
) -> AccountSaveMusicRequest {
    let flags = if unsave {
        AccountSaveMusicRequest::UNSAVE_FLAG
    } else {
        0
    };
    AccountSaveMusicRequest {
        flags,
        unsave: unsave.then(|| Box::new(True::True(TrueConstructor {}))),
        id: Box::new(InputDocument::InputDocument(InputDocumentConstructor {
            id,
            access_hash,
            file_reference,
        })),
        after_id: None,
    }
}

pub fn map_saved_music_response(response: UsersSavedMusic) -> Vec<ProfileMusicTrackDto> {
    let UsersSavedMusic::UsersSavedMusic(page) = response else {
        return Vec::new();
    };
    vector_boxed_items(&page.documents)
        .filter_map(|doc| {
            let Document::Document(d) = doc else {
                return None;
            };
            let mut title = String::new();
            let mut performer = String::new();
            let mut duration = 0;
            for attr in vector_boxed_items(&d.attributes) {
                if let DocumentAttribute::DocumentAttributeAudio(audio) = attr {
                    duration = audio.duration;
                    if let Some(t) = audio.title.as_deref() {
                        title = t.to_owned();
                    }
                    if let Some(p) = audio.performer.as_deref() {
                        performer = p.to_owned();
                    }
                }
            }
            if title.is_empty() {
                title = format!("Track {}", d.id);
            }
            Some(ProfileMusicTrackDto {
                id: d.id,
                access_hash: d.access_hash,
                file_reference: d.file_reference.clone(),
                dc_id: d.dc_id,
                title,
                performer,
                duration,
                mime_type: d.mime_type.clone(),
                size: d.size,
            })
        })
        .collect()
}

pub fn map_story_albums_response(response: StoriesAlbums) -> Vec<StoryAlbumDto> {
    let StoriesAlbums::StoriesAlbums(page) = response else {
        return Vec::new();
    };
    vector_boxed_items(&page.albums)
        .map(|raw| {
            let StoryAlbum::StoryAlbum(album) = raw;
            let icon_photo_id = album.icon_photo.as_deref().and_then(|photo| match photo {
                Photo::Photo(p) => Some(p.id),
                Photo::PhotoEmpty(_) => None,
            });
            StoryAlbumDto {
                id: album.album_id,
                title: album.title.clone(),
                icon_photo_id,
            }
        })
        .collect()
}

pub fn get_saved_music(
    handle: u64,
    peer_id: i64,
    offset: i32,
    limit: i32,
) -> Result<Vec<ProfileMusicTrackDto>, MtprotoError> {
    if peer_id <= 0 {
        return Ok(Vec::new());
    }
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, peer_id, |state| {
                let cached = peers::require_usable_peer(&state.peers, peer_id)?;
                let req =
                    build_get_saved_music_request(cached.id, cached.access_hash, offset, limit);
                let resp: UsersSavedMusic =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(map_saved_music_response(resp))
            })
        })
    })
}

pub fn save_profile_music(
    handle: u64,
    id: i64,
    access_hash: i64,
    file_reference: Vec<u8>,
    unsave: bool,
) -> Result<bool, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let req = build_save_music_request(id, access_hash, file_reference.clone(), unsave);
            let resp: Bool = api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
            Ok(matches!(resp, Bool::BoolTrue(_)))
        })
    })
}

pub fn get_story_albums(handle: u64, peer_id: i64) -> Result<Vec<StoryAlbumDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, peer_id, |state| {
                let peer = Box::new(input_peer_from_cached(peers::require_usable_peer(
                    &state.peers,
                    peer_id,
                )?));
                let req = StoriesGetAlbumsRequest { peer, hash: 0 };
                let resp: StoriesAlbums =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                Ok(map_story_albums_response(resp))
            })
        })
    })
}

/// Download one saved-music track to `dest_path` through the media lanes.
/// The track list is refetched first, so the file reference is fresh and
/// nothing is written into the message media index.
pub fn download_profile_music(
    handle: u64,
    peer_id: i64,
    document_id: i64,
    dest_path: &str,
) -> Result<String, MtprotoError> {
    if peer_id <= 0 || document_id == 0 {
        return Err(MtprotoError::Message(
            "a user and a document id are required".into(),
        ));
    }
    let client = crate::registry::get_client(handle)?;
    let _policy = mono_proto_runtime::transfer_policy::bind(std::sync::Arc::clone(&client.policy));
    let fetch = |handle: u64| {
        with_client_mut(handle, |state| {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, peer_id, |state| {
                    let cached = peers::require_usable_peer(&state.peers, peer_id)?;
                    // Bounded scan: the UI lists the first page, but a
                    // track can sit deeper in a long saved-music list.
                    let mut media = None;
                    for page in 0..10 {
                        let req = build_get_saved_music_request(
                            cached.id,
                            cached.access_hash,
                            page * 100,
                            100,
                        );
                        let resp: UsersSavedMusic =
                            api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                        let UsersSavedMusic::UsersSavedMusic(page_body) = &resp else {
                            break;
                        };
                        let count = vector_boxed_items(&page_body.documents).count();
                        media = vector_boxed_items(&page_body.documents).find_map(|doc| {
                            let Document::Document(d) = doc else {
                                return None;
                            };
                            (d.id == document_id).then(|| {
                                let wrapped = MessageMedia::MessageMediaDocument(
                                    MessageMediaDocumentConstructor {
                                        flags: 0,
                                        nopremium: None,
                                        spoiler: None,
                                        video: None,
                                        round: None,
                                        voice: None,
                                        document: Some(Box::new(doc.clone())),
                                        alt_documents: None,
                                        video_cover: None,
                                        video_timestamp: None,
                                        ttl_seconds: None,
                                    },
                                );
                                mono_proto_media::index::extract_from_media(&wrapped)
                                    .map(|(media, _)| media)
                            })?
                        });
                        if media.is_some() || count < 100 {
                            break;
                        }
                    }
                    let media = media.ok_or_else(|| {
                        MtprotoError::Message("track is not in saved music".into())
                    })?;
                    let media = mono_proto_media::location::media_for_download(
                        &media,
                        mono_proto_media::location::MediaDownloadKind::Full,
                    )?;
                    Ok((state.api_id, state.snapshot.clone(), media))
                })
            })
        })
    };
    let (api_id, home, media) = fetch(handle)?;
    let dest = std::path::Path::new(dest_path);
    match crate::media_download::download_media_on_lane(
        handle, &client, &home, api_id, &media, dest,
    ) {
        Err(error) if mono_proto_media::location::is_file_reference_error(&error) => {
            let (api_id, home, media) = fetch(handle)?;
            crate::media_download::download_media_on_lane(
                handle, &client, &home, api_id, &media, dest,
            )
        }
        result => result,
    }
}

#[cfg(test)]
#[path = "../tests/unit/profile_extras_tests.rs"]
mod tests;
