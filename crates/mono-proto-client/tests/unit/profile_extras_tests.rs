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

    let albums =
        map_story_albums_response(StoriesAlbums::StoriesAlbums(StoriesAlbumsConstructor {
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
        }));
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].id, 7);
    assert_eq!(albums[0].title, "Trips");
    assert!(
        map_saved_music_response(UsersSavedMusic::UsersSavedMusicNotModified(
            UsersSavedMusicNotModifiedConstructor { count: 0 },
        ))
        .is_empty()
    );
}
