use super::*;
use mono_proto::latest::api::InputPeerChatConstructor;

#[test]
fn shared_folder_pin_edit_preserves_metadata_and_peer_order() {
    let vector = |ids: &[i64]| {
        Box::new(Vector::Vector(VectorConstructor {
            field_0: ids.len() as u32,
            field_1: ids
                .iter()
                .map(|&chat_id| {
                    Box::new(InputPeer::InputPeerChat(InputPeerChatConstructor {
                        chat_id,
                    }))
                })
                .collect(),
        }))
    };
    let existing = DialogFilterChatlistConstructor {
        flags: DialogFilterChatlistConstructor::HAS_MY_INVITES_FLAG
            | DialogFilterChatlistConstructor::TITLE_NOANIMATE_FLAG
            | DialogFilterChatlistConstructor::COLOR_FLAG,
        has_my_invites: folder_flag(true),
        title_noanimate: folder_flag(true),
        id: 7,
        title: Box::new(TextWithEntities::TextWithEntities(
            TextWithEntitiesConstructor {
                text: "Shared".into(),
                entities: Box::new(Vector::Vector(VectorConstructor {
                    field_0: 0,
                    field_1: Vec::new(),
                })),
            },
        )),
        emoticon: None,
        color: Some(3),
        pinned_peers: vector(&[1]),
        include_peers: vector(&[2, 3]),
    };
    let updated = edit_shared_filter(
        existing,
        None,
        Some("📁".into()),
        vector(&[2, 1]),
        vector(&[3]),
    );
    assert_eq!(updated.id, 7);
    assert_eq!(folder_title(&updated.title), "Shared");
    assert_eq!(updated.color, Some(3));
    assert!(updated.title_noanimate.is_some());
    assert!(updated.has_my_invites.is_none());
    assert_eq!(
        updated.flags,
        DialogFilterChatlistConstructor::TITLE_NOANIMATE_FLAG
            | DialogFilterChatlistConstructor::COLOR_FLAG
            | DialogFilterChatlistConstructor::EMOTICON_FLAG
    );
    assert_eq!(
        collect_input_peer_ids(vector_boxed_items(&updated.pinned_peers).cloned()),
        [-2, -1]
    );
    assert_eq!(
        collect_input_peer_ids(vector_boxed_items(&updated.include_peers).cloned()),
        [-3]
    );
}

#[test]
fn live_filter_mapping_preserves_rules_and_peer_order_and_requires_self_context() {
    let vector = |ids: &[i64]| {
        Box::new(Vector::Vector(VectorConstructor {
            field_0: ids.len() as u32,
            field_1: ids
                .iter()
                .map(|&chat_id| {
                    Box::new(InputPeer::InputPeerChat(InputPeerChatConstructor {
                        chat_id,
                    }))
                })
                .collect(),
        }))
    };
    let mut filter = DialogFilterConstructor {
        flags: 0,
        contacts: folder_flag(true),
        non_contacts: folder_flag(true),
        groups: folder_flag(true),
        broadcasts: folder_flag(true),
        bots: folder_flag(true),
        exclude_muted: folder_flag(true),
        exclude_read: folder_flag(true),
        exclude_archived: folder_flag(true),
        title_noanimate: None,
        id: 4,
        title: Box::new(TextWithEntities::TextWithEntities(
            TextWithEntitiesConstructor {
                text: "Work".into(),
                entities: Box::new(Vector::Vector(VectorConstructor {
                    field_0: 0,
                    field_1: Vec::new(),
                })),
            },
        )),
        emoticon: Some("work".into()),
        color: None,
        pinned_peers: vector(&[2, 1]),
        include_peers: vector(&[1, 3]),
        exclude_peers: vector(&[5]),
    };
    let mapped = folder_from_filter(&DialogFilter::DialogFilter(filter.clone()), None).unwrap();
    assert_eq!(mapped.id, 4);
    assert_eq!(mapped.title, "Work");
    assert_eq!(mapped.chat_ids, vec![-2, -1, -3]);
    assert_eq!(mapped.pinned_chat_ids, vec![-2, -1]);
    assert_eq!(mapped.exclude_chat_ids, vec![-5]);
    assert!(mapped.include_contacts && mapped.include_non_contacts && mapped.include_groups);
    assert!(mapped.include_channels && mapped.include_bots && mapped.exclude_muted);
    assert!(mapped.exclude_read && mapped.exclude_archived && !mapped.shared);
    filter.include_peers = Box::new(Vector::Vector(VectorConstructor {
        field_0: 1,
        field_1: vec![Box::new(InputPeer::InputPeerSelf(
            InputPeerSelfConstructor {},
        ))],
    }));
    let filter = DialogFilter::DialogFilter(filter);
    assert!(folder_from_filter(&filter, None).is_none());
    assert_eq!(
        folder_from_filter(&filter, Some(42)).unwrap().chat_ids,
        vec![-2, -1, 42]
    );
}
