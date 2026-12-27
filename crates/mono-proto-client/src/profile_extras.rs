//! Profile saved music (`users.getSavedMusic`, `account.saveMusic`) and
//! story albums (`stories.getAlbums`).

use mono_proto::latest::api::{
    AccountSaveMusicRequest, Bool, Document, DocumentAttribute, InputDocument,
    InputDocumentConstructor, InputUser, InputUserConstructor, Photo, StoriesAlbums,
    StoriesGetAlbumsRequest, StoryAlbum, True, TrueConstructor, UsersGetSavedMusicRequest,
    UsersSavedMusic,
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
                let req = build_get_saved_music_request(
                    cached.id,
                    cached.access_hash,
                    offset,
                    limit,
                );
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

#[cfg(test)]
mod tests {
    use super::*;
    use mono_proto::latest::api::{
        StoriesAlbumsConstructor, StoriesAlbumsNotModifiedConstructor, StoryAlbumConstructor,
        UsersSavedMusicNotModifiedConstructor, Vector, VectorConstructor,
    };

    #[test]
    fn save_music_request_flags_match_unsave() {
        let save = build_save_music_request(1, 2, vec![9], false);
        assert_eq!(save.flags, 0);
        assert!(save.unsave.is_none());

        let unsave = build_save_music_request(1, 2, vec![9], true);
        assert_eq!(unsave.flags, AccountSaveMusicRequest::UNSAVE_FLAG);
        assert!(unsave.unsave.is_some());
    }

    #[test]
    fn maps_story_albums_and_not_modified() {
        let empty = map_story_albums_response(StoriesAlbums::StoriesAlbumsNotModified(
            StoriesAlbumsNotModifiedConstructor {},
        ));
        assert!(empty.is_empty());

        let albums = map_story_albums_response(StoriesAlbums::StoriesAlbums(
            StoriesAlbumsConstructor {
                hash: 1,
                albums: Box::new(Vector::Vector(VectorConstructor {
                    field_0: 1,
                    field_1: vec![Box::new(StoryAlbum::StoryAlbum(StoryAlbumConstructor {
                        flags: 0,
                        album_id: 7,
                        title: "Trips".into(),
                        icon_photo: None,
                        icon_video: None,
                    }))],
                })),
            },
        ));
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].id, 7);
        assert_eq!(albums[0].title, "Trips");
        assert!(map_saved_music_response(UsersSavedMusic::UsersSavedMusicNotModified(
            UsersSavedMusicNotModifiedConstructor { count: 0 },
        ))
        .is_empty());
    }
}
