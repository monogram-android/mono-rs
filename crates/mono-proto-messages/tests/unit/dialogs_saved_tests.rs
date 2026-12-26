use super::{
    SAVED_DIALOGS_FIRST_PAGE, SAVED_DIALOGS_PAGE, page_from_saved_dialogs, saved_dialogs_request,
    saved_history_request,
};
use crate::{HashMap, HashMapExt};
use mono_proto::latest::api::{
    InputPeer, InputPeerEmptyConstructor, InputPeerSelfConstructor, Message,
    MessageEmptyConstructor, MessagesGetSavedDialogsRequest, MessagesGetSavedHistoryRequest,
    MessagesSavedDialogs, MessagesSavedDialogsConstructor,
    MessagesSavedDialogsNotModifiedConstructor, MessagesSavedDialogsSliceConstructor,
    MonoForumDialogConstructor, Peer, PeerChannelConstructor, PeerChatConstructor,
    PeerUserConstructor, SavedDialog, SavedDialogConstructor, True, TrueConstructor, User,
    UserEmptyConstructor, Vector, VectorConstructor,
};

fn vector<T>(items: Vec<T>) -> Box<Vector<Box<T>>> {
    Box::new(Vector::Vector(VectorConstructor {
        field_0: items.len() as u32,
        field_1: items.into_iter().map(Box::new).collect(),
    }))
}

fn saved(peer: Peer, top_message: i32, pinned: bool) -> SavedDialog {
    SavedDialog::SavedDialog(SavedDialogConstructor {
        flags: if pinned {
            SavedDialogConstructor::PINNED_FLAG
        } else {
            0
        },
        pinned: pinned.then(|| Box::new(True::True(TrueConstructor {}))),
        peer: Box::new(peer),
        top_message,
    })
}

#[test]
fn page_maps_peers_titles_and_cursor() {
    let response =
        MessagesSavedDialogs::MessagesSavedDialogsSlice(MessagesSavedDialogsSliceConstructor {
            count: 57,
            dialogs: vector(vec![
                saved(
                    Peer::PeerUser(PeerUserConstructor { user_id: 42 }),
                    100,
                    true,
                ),
                saved(
                    Peer::PeerChannel(PeerChannelConstructor { channel_id: 7 }),
                    99,
                    false,
                ),
            ]),
            messages: vector(vec![Message::MessageEmpty(MessageEmptyConstructor {
                flags: 0,
                id: 100,
                peer_id: None,
            })]),
            chats: vector(vec![]),
            users: vector(vec![User::UserEmpty(UserEmptyConstructor { id: 42 })]),
        });
    let mut peers = HashMap::new();
    let page = page_from_saved_dialogs(
        response,
        &mut peers,
        &mut crate::media::MediaIndex::default(),
        2,
    )
    .unwrap();
    assert_eq!(page.count, 57);
    assert!(!page.not_modified);
    assert_eq!(page.dialogs.len(), 2);
    assert_eq!(page.dialogs[0].peer_id, 42);
    assert_eq!(page.dialogs[0].title, "User 42");
    assert!(page.dialogs[0].pinned);
    assert_eq!(page.dialogs[0].top_message, 100);
    // Channel ids use the -1_000_000_000_000 offset encoding.
    assert_eq!(page.dialogs[1].peer_id, -1_000_000_000_007);
    assert_eq!(page.dialogs[1].title, "Channel 7");
    // Full slice page: cursor continues from the last raw dialog.
    let cursor = page.next_cursor.expect("full slice page has a cursor");
    assert_eq!(cursor.offset_id, 99);
    assert_eq!(cursor.offset_peer_id, -1_000_000_000_007);
}

#[test]
fn short_slice_and_full_list_have_no_cursor() {
    let slice =
        MessagesSavedDialogs::MessagesSavedDialogsSlice(MessagesSavedDialogsSliceConstructor {
            count: 1,
            dialogs: vector(vec![saved(
                Peer::PeerChat(PeerChatConstructor { chat_id: 5 }),
                10,
                false,
            )]),
            messages: vector(vec![]),
            chats: vector(vec![]),
            users: vector(vec![]),
        });
    let page = page_from_saved_dialogs(
        slice,
        &mut HashMap::new(),
        &mut crate::media::MediaIndex::default(),
        SAVED_DIALOGS_FIRST_PAGE,
    )
    .unwrap();
    assert_eq!(page.dialogs[0].peer_id, -5);
    assert!(page.next_cursor.is_none());

    let full = MessagesSavedDialogs::MessagesSavedDialogs(MessagesSavedDialogsConstructor {
        dialogs: vector(vec![SavedDialog::MonoForumDialog(
            MonoForumDialogConstructor {
                flags: 0,
                unread_mark: None,
                nopaid_messages_exception: None,
                peer: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 9 })),
                top_message: 3,
                read_inbox_max_id: 2,
                read_outbox_max_id: 3,
                unread_count: 4,
                unread_reactions_count: 1,
                draft: None,
            },
        )]),
        messages: vector(vec![]),
        chats: vector(vec![]),
        users: vector(vec![]),
    });
    let page = page_from_saved_dialogs(
        full,
        &mut HashMap::new(),
        &mut crate::media::MediaIndex::default(),
        SAVED_DIALOGS_FIRST_PAGE,
    )
    .unwrap();
    assert_eq!(page.count, 1);
    assert_eq!(page.dialogs[0].unread_count, 4);
    assert!(page.next_cursor.is_none());
}

#[test]
fn not_modified_page_is_empty() {
    let response = MessagesSavedDialogs::MessagesSavedDialogsNotModified(
        MessagesSavedDialogsNotModifiedConstructor { count: 12 },
    );
    let page = page_from_saved_dialogs(
        response,
        &mut HashMap::new(),
        &mut crate::media::MediaIndex::default(),
        SAVED_DIALOGS_FIRST_PAGE,
    )
    .unwrap();
    assert!(page.not_modified);
    assert_eq!(page.count, 12);
    assert!(page.dialogs.is_empty());
    assert!(page.next_cursor.is_none());
}

#[test]
fn requests_clamp_limit_and_set_parent_flag() {
    assert_eq!(SAVED_DIALOGS_FIRST_PAGE, 20);
    assert_eq!(SAVED_DIALOGS_PAGE, 100);

    let request = saved_dialogs_request(
        None,
        0,
        0,
        InputPeer::InputPeerEmpty(InputPeerEmptyConstructor {}),
        500,
    );
    assert_eq!(request.flags, 0);
    assert!(request.exclude_pinned.is_none());
    assert_eq!(request.limit, 100);
    assert_eq!(request.hash, 0);

    let request = saved_dialogs_request(
        Some(InputPeer::InputPeerSelf(InputPeerSelfConstructor {})),
        10,
        20,
        InputPeer::InputPeerEmpty(InputPeerEmptyConstructor {}),
        0,
    );
    assert_eq!(
        request.flags,
        MessagesGetSavedDialogsRequest::PARENT_PEER_FLAG
    );
    assert!(request.parent_peer.is_some());
    assert_eq!(request.limit, 1);
    assert_eq!((request.offset_date, request.offset_id), (10, 20));

    let history = saved_history_request(
        None,
        InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
        1000,
        55,
        0,
        -100,
    );
    assert_eq!(history.flags, 0);
    assert_eq!(history.limit, 100);
    assert_eq!(history.offset_id, 55);
    assert_eq!(history.add_offset, -100);

    let history = saved_history_request(
        Some(InputPeer::InputPeerSelf(InputPeerSelfConstructor {})),
        InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
        30,
        0,
        0,
        0,
    );
    assert_eq!(
        history.flags,
        MessagesGetSavedHistoryRequest::PARENT_PEER_FLAG
    );
}
