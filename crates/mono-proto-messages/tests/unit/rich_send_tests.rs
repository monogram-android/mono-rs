use super::*;
use mono_proto::codec::{Boxed, Decoder, Limits, TlDecode};

fn wire_round_trip<T: Boxed + TlDecode>(request: &T) -> T {
    let bytes = crate::rpc::encode_boxed_bytes(request).unwrap();
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    assert_eq!(decoder.read_u32().unwrap(), T::CONSTRUCTOR_ID);
    let decoded = T::decode(&mut decoder).unwrap();
    decoder.finish().unwrap();
    decoded
}

#[test]
fn rich_writes_keep_document_separate_from_text_and_scope() {
    let peer = InputPeer::InputPeerSelf(InputPeerSelfConstructor {});
    let document =
        InputRichMessage::InputRichMessageMarkdown(InputRichMessageMarkdownConstructor {
            flags: 0,
            rtl: None,
            noautolink: None,
            markdown: "# Example".into(),
            files: None,
        });
    let options = SendOptions {
        silent: true,
        schedule_date: Some(1_800_000_000),
        ..SendOptions::default()
    };
    let sent =
        wire_round_trip(&send_request(peer.clone(), 42, 99, 1234, &document, &options).unwrap());
    assert_eq!(sent.rich_message.as_deref(), Some(&document));
    assert_eq!(sent.random_id, 1234);
    assert_eq!(sent.schedule_date, options.schedule_date);
    assert!(sent.silent.is_some());
    assert!(sent.clear_draft.is_none());
    assert!(sent.message.is_empty());
    assert!(sent.entities.is_none());
    let Some(InputReplyTo::InputReplyToMessage(reply)) = sent.reply_to.as_deref() else {
        panic!("missing thread reply");
    };
    assert_eq!(reply.reply_to_msg_id, 42);
    assert_eq!(reply.top_msg_id, Some(99));

    let edited = wire_round_trip(&edit_request(peer.clone(), 13, &document).unwrap());
    assert_eq!(edited.id, 13);
    assert_eq!(edited.rich_message.as_deref(), Some(&document));
    assert!(edited.message.is_none());
    assert!(edited.entities.is_none());

    let mut draft = crate::drafts::empty_cloud_draft(7, 99);
    draft.text = "Example".into();
    draft.reply_to_message_id = 42;
    let saved = wire_round_trip(
        &crate::drafts::save_rich_request(peer.clone(), &draft, &HashMap::default(), &document)
            .unwrap(),
    );
    assert_eq!(saved.message, draft.text);
    assert_eq!(saved.rich_message.as_deref(), Some(&document));
    assert_eq!(saved.reply_to, sent.reply_to);

    assert!(send_request(peer.clone(), 42, 99, 0, &document, &options).is_err());
    assert!(edit_request(peer, 0, &document).is_err());
}
